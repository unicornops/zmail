//! Resume and network events from the operating system, raised as the
//! sync service's wake signal (#171).
//!
//! After a sleep or a network change every IMAP IDLE, NOTIFY and JMAP
//! push connection is most likely dead. `zmail-sync`'s clock watchdog
//! notices a sleep within about 5 s and calls
//! [`SyncService::signal_wake`](zmail_sync::SyncService::signal_wake);
//! this module calls the same hook as soon as the operating system says
//! the machine resumed or the network came back, and also catches network
//! changes without a sleep, which the watchdog cannot see.
//!
//! - Linux: systemd-logind's `PrepareForSleep(false)` (resumed) and
//!   NetworkManager's `StateChanged` reaching `NM_STATE_CONNECTED_GLOBAL`,
//!   on the system bus.
//! - macOS and Windows: nothing yet; the watchdog covers them.
//!
//! Failure is harmless: without a system bus, logind or NetworkManager
//! (containers, other init systems, other network managers) the watcher
//! says so once under `ZMAIL_WAKE_DEBUG=1` and stops, and the watchdog
//! remains. It runs on the background runtime, never on the UI thread, and
//! stops when its [`OsWakeEvents`] is dropped.

use tokio::runtime::Handle;

#[cfg(target_os = "linux")]
mod linux;

/// The running watcher; dropping it stops the watcher.
#[derive(Debug)]
pub(crate) struct OsWakeEvents {
    #[cfg(target_os = "linux")]
    task: tokio::task::JoinHandle<()>,
}

impl Drop for OsWakeEvents {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        self.task.abort();
    }
}

/// Starts watching the operating system's resume and network events on
/// `handle`, calling `on_wake` (once per burst) for each.
pub(crate) fn watch(handle: &Handle, on_wake: impl Fn() + Send + 'static) -> OsWakeEvents {
    #[cfg(target_os = "linux")]
    {
        OsWakeEvents {
            task: handle.spawn(linux::run(zbus::Connection::system(), on_wake)),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (handle, on_wake);
        OsWakeEvents {}
    }
}
