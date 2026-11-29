use std::{
    io::{BufRead, BufReader},
    pin::Pin,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::{Stream, StreamExt, stream};

use super::*;

const TIMING: Timing = Timing {
    quiet: Duration::from_secs(1),
    max_delay: Duration::from_secs(3),
};

/// Long enough for anything a test waits on, short of a hung test.
const PATIENCE: Duration = Duration::from_secs(10);

fn resumed() -> OsSignal {
    OsSignal::PrepareForSleep { sleeping: false }
}

fn going_to_sleep() -> OsSignal {
    OsSignal::PrepareForSleep { sleeping: true }
}

/// A wake callback that counts its calls.
fn counter() -> (Arc<AtomicUsize>, impl Fn() + Send + 'static) {
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    (count, move || {
        calls.fetch_add(1, Ordering::SeqCst);
    })
}

#[test]
fn resuming_wakes_and_going_to_sleep_does_not() {
    let mut filter = WakeFilter::default();
    assert!(!filter.wakes(going_to_sleep()));
    assert!(filter.wakes(resumed()));
    // Every resume counts: logind sends one per sleep.
    assert!(filter.wakes(resumed()));
}

#[test]
fn only_reaching_connected_global_wakes() {
    let mut filter = WakeFilter::default();
    // Asleep, disconnected, disconnecting, connecting, connected to the
    // local network or a site only.
    for state in [10, 20, 30, 40, 50, 60] {
        assert!(
            !filter.wakes(OsSignal::NetworkState(state)),
            "state {state}"
        );
    }
    assert!(filter.wakes(OsSignal::NetworkState(NM_STATE_CONNECTED_GLOBAL)));
    // The same state again is no change.
    assert!(!filter.wakes(OsSignal::NetworkState(NM_STATE_CONNECTED_GLOBAL)));
    // Losing the internet and getting it back is.
    assert!(!filter.wakes(OsSignal::NetworkState(60)));
    assert!(filter.wakes(OsSignal::NetworkState(NM_STATE_CONNECTED_GLOBAL)));
    // A sleep in between does not change what the network did.
    assert!(!filter.wakes(going_to_sleep()));
    assert!(!filter.wakes(OsSignal::NetworkState(NM_STATE_CONNECTED_GLOBAL)));
}

#[test]
fn the_first_network_state_seen_can_wake() {
    // The watcher starts without knowing the state; a change to
    // connected-global is still a change.
    let mut filter = WakeFilter::default();
    assert!(filter.wakes(OsSignal::NetworkState(NM_STATE_CONNECTED_GLOBAL)));
}

#[test]
fn a_burst_settles_into_one_wake() {
    let start = Instant::now();
    let mut debounce = Debounce::new(TIMING);
    assert_eq!(debounce.deadline(), None);
    assert!(!debounce.take_due(start + Duration::from_secs(60)));

    debounce.record(start);
    assert_eq!(debounce.deadline(), Some(start + TIMING.quiet));
    // Another signal before the burst settles pushes the wake back.
    debounce.record(start + Duration::from_millis(500));
    assert_eq!(
        debounce.deadline(),
        Some(start + Duration::from_millis(500) + TIMING.quiet)
    );
    assert!(!debounce.take_due(start + Duration::from_millis(1_400)));
    assert!(debounce.take_due(start + Duration::from_millis(1_500)));
    // It wakes once.
    assert_eq!(debounce.deadline(), None);
    assert!(!debounce.take_due(start + Duration::from_secs(60)));
}

#[test]
fn a_burst_that_keeps_going_still_wakes() {
    let start = Instant::now();
    let mut debounce = Debounce::new(TIMING);
    for tenth in 0..50 {
        debounce.record(start + Duration::from_millis(100 * tenth));
    }
    // Signals every 100 ms for 5 s: the wake is due at the cap.
    assert_eq!(debounce.deadline(), Some(start + TIMING.max_delay));
    assert!(debounce.take_due(start + TIMING.max_delay));
    // A signal after that starts a new burst.
    let later = start + Duration::from_secs(5);
    debounce.record(later);
    assert_eq!(debounce.deadline(), Some(later + TIMING.quiet));
}

#[test]
fn a_pending_wake_can_be_taken_early() {
    let start = Instant::now();
    let mut debounce = Debounce::new(TIMING);
    assert!(!debounce.take_pending());
    debounce.record(start);
    assert!(debounce.take_pending());
    assert!(!debounce.take_pending());
    assert_eq!(debounce.deadline(), None);
}

#[tokio::test]
async fn a_burst_of_signals_wakes_once() {
    // A resume, then NetworkManager working its way back up.
    let signals = stream::iter([
        going_to_sleep(),
        resumed(),
        OsSignal::NetworkState(20),
        OsSignal::NetworkState(40),
        OsSignal::NetworkState(50),
        OsSignal::NetworkState(60),
        OsSignal::NetworkState(NM_STATE_CONNECTED_GLOBAL),
    ]);
    let (count, on_wake) = counter();
    tokio::time::timeout(PATIENCE, forward(signals, TIMING, &on_wake))
        .await
        .expect("forward should end with its stream");
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn signals_that_do_not_call_for_a_wake_raise_none() {
    let signals = stream::iter([
        going_to_sleep(),
        OsSignal::NetworkState(20),
        OsSignal::NetworkState(40),
        OsSignal::NetworkState(60),
    ]);
    let (count, on_wake) = counter();
    tokio::time::timeout(PATIENCE, forward(signals, TIMING, &on_wake))
        .await
        .expect("forward should end with its stream");
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_wake_does_not_wait_for_the_stream_to_end() {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let signals: Pin<Box<dyn Stream<Item = OsSignal> + Send>> =
        Box::pin(stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|signal| (signal, receiver))
        }));
    let (woken, mut wakes) = tokio::sync::mpsc::unbounded_channel();
    let on_wake = move || {
        let _ = woken.send(());
    };
    let timing = Timing {
        quiet: Duration::from_millis(10),
        max_delay: Duration::from_millis(50),
    };
    let forwarding = tokio::spawn(async move { forward(signals, timing, &on_wake).await });

    sender.send(resumed()).expect("the forwarder is listening");
    tokio::time::timeout(PATIENCE, wakes.recv())
        .await
        .expect("a resume should wake while the stream stays open")
        .expect("the forwarder is running");
    // A second burst, after the first settled, wakes again.
    sender
        .send(OsSignal::NetworkState(NM_STATE_CONNECTED_GLOBAL))
        .expect("the forwarder is listening");
    tokio::time::timeout(PATIENCE, wakes.recv())
        .await
        .expect("the network coming back should wake too")
        .expect("the forwarder is running");

    drop(sender);
    tokio::time::timeout(PATIENCE, forwarding)
        .await
        .expect("forward should end with its stream")
        .expect("forward should not panic");
    assert!(wakes.try_recv().is_err(), "no wake beyond the two bursts");
}

#[tokio::test]
async fn no_system_bus_is_not_an_error() {
    let (count, on_wake) = counter();
    // A container or a machine without D-Bus: the connection fails.
    let connect = async {
        zbus::connection::Builder::address("unix:path=/nonexistent/zmail-wake-events-test")?
            .build()
            .await
    };
    tokio::time::timeout(PATIENCE, run(connect, on_wake))
        .await
        .expect("the watcher should give up at once without a bus");
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn dropping_the_watcher_stops_it() {
    let (count, on_wake) = counter();
    let events = super::super::OsWakeEvents {
        task: tokio::spawn(async move {
            forward(stream::pending(), TIMING, &on_wake).await;
        }),
    };
    let handle = events.task.abort_handle();
    drop(events);
    tokio::time::timeout(PATIENCE, async {
        while !handle.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the watcher should stop when dropped");
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

/// A private `dbus-daemon --session`, killed when dropped; `None` when
/// none can be started (no D-Bus installed), so the test skips.
struct PrivateBus {
    daemon: Child,
    address: String,
}

impl PrivateBus {
    fn start() -> Option<Self> {
        let mut daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .arg(format!(
                "--address=unix:tmpdir={}",
                std::env::temp_dir().display()
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut address = String::new();
        let read = daemon
            .stdout
            .take()
            .map(|stdout| BufReader::new(stdout).read_line(&mut address));
        let address = address.trim().to_owned();
        if !matches!(read, Some(Ok(1..))) || address.is_empty() {
            let _ = daemon.kill();
            let _ = daemon.wait();
            return None;
        }
        Some(Self { daemon, address })
    }

    async fn connect(&self) -> zbus::Connection {
        zbus::connection::Builder::address(self.address.as_str())
            .expect("dbus-daemon printed a valid address")
            .build()
            .await
            .expect("the private bus should accept connections")
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

async fn emit_prepare_for_sleep(connection: &zbus::Connection, sleeping: bool) {
    connection
        .emit_signal(
            None::<()>,
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "PrepareForSleep",
            &sleeping,
        )
        .await
        .expect("the signal should be sent");
}

async fn emit_network_state(connection: &zbus::Connection, state: u32) {
    connection
        .emit_signal(
            None::<()>,
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
            "StateChanged",
            &state,
        )
        .await
        .expect("the signal should be sent");
}

#[tokio::test]
async fn signals_arrive_from_logind_and_network_manager_on_a_bus() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("skipping: no dbus-daemon to start a private bus");
        return;
    };
    let watcher = bus.connect().await;
    // Neither service runs yet, as on a machine without them: subscribing
    // still works, and picks them up when they appear.
    let mut signals = tokio::time::timeout(PATIENCE, subscribe(&watcher))
        .await
        .expect("subscribing should not hang")
        .expect("subscribing should work without logind or NetworkManager");

    let services = bus.connect().await;
    services
        .request_name("org.freedesktop.login1")
        .await
        .expect("the fake logind takes its name");
    services
        .request_name("org.freedesktop.NetworkManager")
        .await
        .expect("the fake NetworkManager takes its name");
    // Another program sending the same signals is not logind or
    // NetworkManager, and is ignored.
    let impostor = bus.connect().await;
    emit_prepare_for_sleep(&impostor, false).await;
    emit_network_state(&impostor, 4_242).await;

    emit_prepare_for_sleep(&services, true).await;
    emit_prepare_for_sleep(&services, false).await;
    emit_network_state(&services, NM_STATE_CONNECTED_GLOBAL).await;

    // Each service's signals keep their order; the two services' signals
    // are two streams, so they may interleave either way.
    let mut sleeps = Vec::new();
    let mut network = Vec::new();
    while sleeps.len() + network.len() < 3 {
        let signal = tokio::time::timeout(PATIENCE, signals.next())
            .await
            .expect("the signals should arrive")
            .expect("the bus is still there");
        match signal {
            OsSignal::NetworkState(4_242) => panic!("a signal from another sender got through"),
            OsSignal::PrepareForSleep { .. } => sleeps.push(signal),
            OsSignal::NetworkState(_) => network.push(signal),
        }
    }
    assert_eq!(sleeps, [going_to_sleep(), resumed()]);
    assert_eq!(network, [OsSignal::NetworkState(NM_STATE_CONNECTED_GLOBAL)]);
}
