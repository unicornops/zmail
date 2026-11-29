//! Linux: logind and NetworkManager on the system bus.

use std::{
    future::Future,
    time::{Duration, Instant},
};

use futures_util::Stream;

/// NetworkManager's `NM_STATE_CONNECTED_GLOBAL`: connected, with access
/// to the internet.
pub(super) const NM_STATE_CONNECTED_GLOBAL: u32 = 70;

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

/// Picks the signals that call for a wake.
#[derive(Debug, Default)]
pub(super) struct WakeFilter {}

impl WakeFilter {
    /// Whether `signal` calls for a wake.
    pub(super) fn wakes(&mut self, _signal: OsSignal) -> bool {
        false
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
pub(super) struct Debounce {}

impl Debounce {
    pub(super) fn new(_timing: Timing) -> Self {
        Self {}
    }

    /// Notes a signal that calls for a wake.
    pub(super) fn record(&mut self, _now: Instant) {}

    /// When the pending wake is due, if one is pending.
    pub(super) fn deadline(&self) -> Option<Instant> {
        None
    }

    /// Whether a pending wake is due at `now`, clearing it if so.
    pub(super) fn take_due(&mut self, _now: Instant) -> bool {
        false
    }

    /// Whether a wake is pending at all, clearing it.
    pub(super) fn take_pending(&mut self) -> bool {
        false
    }
}

/// Calls `on_wake` once per burst of the `signals` that call for one,
/// until the stream ends.
pub(super) async fn forward<S>(_signals: S, _timing: Timing, _on_wake: &(impl Fn() + ?Sized))
where
    S: Stream<Item = OsSignal> + Unpin,
{
}

/// Subscribes to logind's `PrepareForSleep` and NetworkManager's
/// `StateChanged` on `connection`.
pub(super) async fn subscribe(
    _connection: &zbus::Connection,
) -> zbus::Result<impl Stream<Item = OsSignal> + Send + Unpin + use<>> {
    Ok(futures_util::stream::empty())
}

/// Connects, subscribes and forwards wakes until the bus goes away.
pub(super) async fn run(
    connect: impl Future<Output = zbus::Result<zbus::Connection>>,
    _on_wake: impl Fn(),
) {
    let _ = connect.await;
}

#[cfg(test)]
mod tests;
