//! Linux: logind and NetworkManager on the system bus.
//!
//! Both are subscribed to by their well-known names, so only signals from
//! the process that owns `org.freedesktop.login1` or
//! `org.freedesktop.NetworkManager` count, and a service that starts after
//! Zmail (or restarts) is picked up when it takes its name.

use std::{
    future::Future,
    sync::OnceLock,
    time::{Duration, Instant},
};

use futures_util::{Stream, StreamExt, stream};
use zbus::{
    Connection,
    message::Message,
    proxy::{Builder, CacheProperties},
};

/// NetworkManager's `NM_STATE_CONNECTED_GLOBAL`: connected, with access
/// to the internet.
pub(super) const NM_STATE_CONNECTED_GLOBAL: u32 = 70;

const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const LOGIND_MANAGER: &str = "org.freedesktop.login1.Manager";
const NETWORK_MANAGER: &str = "org.freedesktop.NetworkManager";
const NETWORK_MANAGER_PATH: &str = "/org/freedesktop/NetworkManager";

/// The watcher's timing: a resume and the network coming back a few
/// seconds later are two wakes, NetworkManager's run of states one.
const TIMING: Timing = Timing {
    quiet: Duration::from_secs(1),
    max_delay: Duration::from_secs(3),
};

/// A signal from the system bus that may mean the connections are dead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OsSignal {
    /// logind's `PrepareForSleep`: `true` before a sleep, `false` after
    /// the machine resumed.
    PrepareForSleep {
        /// Whether the machine is about to sleep.
        sleeping: bool,
    },
    /// NetworkManager's `StateChanged`, with the new `NMState`.
    NetworkState(u32),
}

/// Picks the signals that call for a wake: a resume, and the network
/// state changing to connected-global from anything else.
#[derive(Debug, Default)]
pub(super) struct WakeFilter {
    /// The last network state seen, `None` before the first.
    network_state: Option<u32>,
}

impl WakeFilter {
    /// Whether `signal` calls for a wake.
    pub(super) fn wakes(&mut self, signal: OsSignal) -> bool {
        match signal {
            OsSignal::PrepareForSleep { sleeping } => !sleeping,
            OsSignal::NetworkState(state) => {
                let previous = self.network_state.replace(state);
                state == NM_STATE_CONNECTED_GLOBAL && previous != Some(NM_STATE_CONNECTED_GLOBAL)
            }
        }
    }
}

/// How long the watcher waits for a burst of signals to settle.
#[derive(Debug, Clone, Copy)]
pub(super) struct Timing {
    /// A burst ends after this long without another signal.
    pub(super) quiet: Duration,
    /// A burst that keeps going still wakes after this long.
    pub(super) max_delay: Duration,
}

/// Coalesces bursts of signals into one wake.
#[derive(Debug)]
pub(super) struct Debounce {
    timing: Timing,
    /// When the pending burst began and when its last signal came.
    pending: Option<(Instant, Instant)>,
}

impl Debounce {
    pub(super) fn new(timing: Timing) -> Self {
        Self {
            timing,
            pending: None,
        }
    }

    /// Notes a signal that calls for a wake.
    pub(super) fn record(&mut self, now: Instant) {
        let first = self.pending.map_or(now, |(first, _)| first);
        self.pending = Some((first, now));
    }

    /// When the pending wake is due, if one is pending.
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.pending
            .map(|(first, last)| (last + self.timing.quiet).min(first + self.timing.max_delay))
    }

    /// Whether a pending wake is due at `now`, clearing it if so.
    pub(super) fn take_due(&mut self, now: Instant) -> bool {
        if self.deadline().is_some_and(|deadline| deadline <= now) {
            self.pending = None;
            true
        } else {
            false
        }
    }

    /// Whether a wake is pending at all, clearing it.
    pub(super) fn take_pending(&mut self) -> bool {
        self.pending.take().is_some()
    }
}

/// Calls `on_wake` once per burst of the `signals` that call for one,
/// until the stream ends (a wake still pending then is raised).
pub(super) async fn forward<S>(mut signals: S, timing: Timing, on_wake: impl Fn())
where
    S: Stream<Item = OsSignal> + Unpin,
{
    let mut filter = WakeFilter::default();
    let mut debounce = Debounce::new(timing);
    loop {
        let due = debounce.deadline();
        tokio::select! {
            signal = signals.next() => match signal {
                Some(signal) => {
                    if filter.wakes(signal) {
                        debug_log(format_args!("{signal:?}"));
                        debounce.record(Instant::now());
                    }
                }
                None => {
                    if debounce.take_pending() {
                        wake(&on_wake);
                    }
                    return;
                }
            },
            () = sleep_until(due) => {
                if debounce.take_due(Instant::now()) {
                    wake(&on_wake);
                }
            }
        }
    }
}

/// Raises one wake.
fn wake(on_wake: &impl Fn()) {
    debug_log(format_args!("waking the mail watchers"));
    on_wake();
}

/// Sleeps until `deadline`, or for ever without one.
async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
        None => std::future::pending().await,
    }
}

/// Subscribes to logind's `PrepareForSleep` and NetworkManager's
/// `StateChanged` on `connection`. Neither service has to be running.
pub(super) async fn subscribe(
    connection: &Connection,
) -> zbus::Result<impl Stream<Item = OsSignal> + Send + Unpin + use<>> {
    let logind = Builder::<zbus::Proxy<'static>>::new(connection)
        .destination(LOGIND)?
        .path(LOGIND_PATH)?
        .interface(LOGIND_MANAGER)?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let network_manager = Builder::<zbus::Proxy<'static>>::new(connection)
        .destination(NETWORK_MANAGER)?
        .path(NETWORK_MANAGER_PATH)?
        .interface(NETWORK_MANAGER)?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let sleeps = logind
        .receive_signal("PrepareForSleep")
        .await?
        .filter_map(|message| async move {
            body::<bool>(&message).map(|sleeping| OsSignal::PrepareForSleep { sleeping })
        });
    let network = network_manager
        .receive_signal("StateChanged")
        .await?
        .filter_map(|message| async move { body::<u32>(&message).map(OsSignal::NetworkState) });
    Ok(stream::select(Box::pin(sleeps), Box::pin(network)))
}

/// A signal's argument, or `None` (and the signal ignored) when it has
/// another type.
fn body<T>(message: &Message) -> Option<T>
where
    T: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    message.body().deserialize::<T>().ok()
}

/// Connects, subscribes and forwards wakes until the bus goes away. Every
/// failure ends the watcher quietly: the clock watchdog still notices a
/// sleep.
pub(super) async fn run(
    connect: impl Future<Output = zbus::Result<Connection>>,
    on_wake: impl Fn(),
) {
    let connection = match connect.await {
        Ok(connection) => connection,
        Err(error) => {
            debug_log(format_args!("no system bus ({error}); not watching"));
            return;
        }
    };
    let signals = match subscribe(&connection).await {
        Ok(signals) => signals,
        Err(error) => {
            debug_log(format_args!(
                "couldn't subscribe on the system bus: {error}"
            ));
            return;
        }
    };
    log_missing_services(&connection).await;
    forward(signals, TIMING, on_wake).await;
    debug_log(format_args!("the system bus went away; no longer watching"));
}

/// Says which of the two services are not running, under
/// `ZMAIL_WAKE_DEBUG`.
async fn log_missing_services(connection: &Connection) {
    if !debug_enabled() {
        return;
    }
    let Ok(bus) = zbus::fdo::DBusProxy::new(connection).await else {
        return;
    };
    for (name, what) in [
        (LOGIND, "logind (resume)"),
        (NETWORK_MANAGER, "NetworkManager (network up)"),
    ] {
        let running = match zbus::names::BusName::try_from(name) {
            Ok(bus_name) => bus.name_has_owner(bus_name).await.unwrap_or(false),
            Err(_) => false,
        };
        if running {
            debug_log(format_args!("watching {what}"));
        } else {
            debug_log(format_args!(
                "{what} is not running; watching for it to start"
            ));
        }
    }
}

/// Whether `ZMAIL_WAKE_DEBUG` asks for the watcher's log.
fn debug_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("ZMAIL_WAKE_DEBUG").is_some_and(|value| !value.is_empty() && value != "0")
    })
}

/// Logs a step of the watcher to stderr when `ZMAIL_WAKE_DEBUG` is set.
/// Silent otherwise: the terminal UI owns the terminal.
fn debug_log(args: std::fmt::Arguments<'_>) {
    if debug_enabled() {
        eprintln!("zmail: wake events: {args}");
    }
}

#[cfg(test)]
mod tests;
