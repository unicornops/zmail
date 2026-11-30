//! The search index's background rebuild (#250).
//!
//! Migration 0047 gives the search index one- and two-character prefix
//! indexes, but leaves building it to the background
//! (`zmail_store::search_rebuild`). This runs it on a thread of its own,
//! `zmail-search-index`, never the UI thread or the sync runtime's, through
//! [`LocalStore::run_search_index_rebuild`]: small steps, the long work
//! outside the store's write lock, none waiting for a lock, with a sleep
//! after each so it works at most a tenth of the time. Before each step it
//! waits ([`SyncService::search_rebuild_gate`]):
//!
//! - while a sync of any account runs, or a body indexing pass, so their
//!   writes never queue behind it (rechecked every
//!   [`REBUILD_SYNC_RECHECK`]);
//! - until the user has been idle for [`USER_IDLE_BEFORE_REBUILD`]
//!   (frontends call [`SyncService::note_user_activity`] on input);
//! - while background indexing is off, and on battery power unless
//!   indexing may run on battery (the body indexer's settings,
//!   [`IndexingPreferences`]; a metered connection does not matter for
//!   local work), rechecked every [`REBUILD_SETTINGS_RECHECK`]. Like body
//!   indexing it knows battery power only where [`crate::power`] can tell.
//!
//! Like body indexing, it runs only in the process that syncs the store
//! (ADR 0007), and in another one once that takes the sync over. It stops
//! when the service is dropped; the rebuild resumes where it stopped the
//! next time the app starts.
//!
//! [`LocalStore::run_search_index_rebuild`]: zmail_store::LocalStore::run_search_index_rebuild
//! [`IndexingPreferences`]: zmail_core::preferences::IndexingPreferences

use std::{
    sync::{Arc, Weak, atomic::Ordering},
    thread,
    time::Duration,
};

use zmail_store::search_rebuild::{Gate, Pace, RebuildGate};

use crate::{SyncService, SyncServiceInner};

/// How long after the user's last key press, click or scroll the rebuild
/// waits before its next step.
pub const USER_IDLE_BEFORE_REBUILD: Duration = Duration::from_secs(2);
/// How often a rebuild waiting for a sync or body indexing checks again.
pub const REBUILD_SYNC_RECHECK: Duration = Duration::from_secs(1);
/// How often a rebuild waiting on battery power, or for background
/// indexing to be turned on, checks again.
pub const REBUILD_SETTINGS_RECHECK: Duration = Duration::from_secs(30);
/// How long the rebuild waits after a step failed before it tries again.
const REBUILD_FAILURE_BACKOFF: Duration = Duration::from_secs(60);
/// The rebuild thread's name.
pub const REBUILD_THREAD_NAME: &str = "zmail-search-index";

/// The rebuild's gate while the service is alive: stops it once the
/// service is dropped.
struct ServiceGate(Weak<SyncServiceInner>);

impl RebuildGate for ServiceGate {
    fn gate(&self) -> Gate {
        match self.0.upgrade() {
            Some(inner) => SyncService { inner }.search_rebuild_gate(),
            None => Gate::Stop,
        }
    }
}

impl SyncService {
    /// Starts the search index's background rebuild on a thread of its
    /// own, once; returns at once. Does nothing when no rebuild is pending
    /// (the thread finds that and ends). While another process syncs
    /// ([`SyncService::runs_sync`]), it starts only if this one takes the
    /// sync over.
    pub fn start_search_index_rebuild(&self) {
        if !self.syncs_or_defer(|deferred| deferred.search_rebuild = true) {
            return;
        }
        if self
            .inner
            .search_rebuild_started
            .swap(true, Ordering::SeqCst)
        {
            return;
        }
        let gate = ServiceGate(Arc::downgrade(&self.inner));
        let store = self.inner.store.clone();
        let spawned = thread::Builder::new()
            .name(REBUILD_THREAD_NAME.to_owned())
            .spawn(move || {
                loop {
                    match store.run_search_index_rebuild(&gate, Pace::DutyCycle) {
                        // Over, or the service is gone.
                        Ok(_) => return,
                        // A failed step (a full disk, say) changed nothing:
                        // try again later, unless the service is gone.
                        Err(_) => {
                            thread::sleep(REBUILD_FAILURE_BACKOFF);
                            if gate.0.strong_count() == 0 {
                                return;
                            }
                        }
                    }
                }
            });
        if spawned.is_err() {
            self.inner
                .search_rebuild_started
                .store(false, Ordering::SeqCst);
        }
    }

    /// Tells background work the user just did something (a key press, a
    /// click, a scroll), so the search index rebuild waits until they have
    /// been idle for [`USER_IDLE_BEFORE_REBUILD`]. Cheap enough for every
    /// input event.
    pub fn note_user_activity(&self) {
        let since_start = self.inner.started_at.elapsed().as_millis();
        self.inner.last_user_activity.store(
            u64::try_from(since_start)
                .unwrap_or(u64::MAX)
                .saturating_add(1),
            Ordering::Relaxed,
        );
    }

    /// How long ago the user was last active, if ever.
    fn user_idle_for(&self) -> Option<Duration> {
        let last = self.inner.last_user_activity.load(Ordering::Relaxed);
        let last = Duration::from_millis(last.checked_sub(1)?);
        Some(self.inner.started_at.elapsed().saturating_sub(last))
    }

    /// Whether the rebuild may take its next step now.
    pub(crate) fn search_rebuild_gate(&self) -> Gate {
        let syncing = !self
            .inner
            .active_accounts
            .lock()
            .expect("active account tracking mutex should not be poisoned")
            .is_empty();
        // The body indexer writes as it fetches: one background writer
        // at a time.
        let indexing = !self
            .inner
            .indexing_accounts
            .lock()
            .expect("indexing account mutex should not be poisoned")
            .is_empty();
        if syncing || indexing || self.is_paused() {
            return Gate::Wait(REBUILD_SYNC_RECHECK);
        }
        if let Some(idle) = self.user_idle_for()
            && idle < USER_IDLE_BEFORE_REBUILD
        {
            return Gate::Wait(USER_IDLE_BEFORE_REBUILD - idle);
        }
        let indexing = self
            .inner
            .store
            .ui_preferences()
            .map(|preferences| preferences.indexing)
            .unwrap_or_default();
        if !indexing.enabled {
            return Gate::Wait(REBUILD_SETTINGS_RECHECK);
        }
        let on_battery = self
            .inner
            .power_monitor
            .lock()
            .expect("power monitor mutex should not be poisoned")
            .conditions()
            .on_battery
            == Some(true);
        if on_battery && !indexing.on_battery {
            return Gate::Wait(REBUILD_SETTINGS_RECHECK);
        }
        Gate::Go
    }
}
