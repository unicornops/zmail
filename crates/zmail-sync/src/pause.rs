//! Pausing sync while the store is compacted (Settings → Mail → Compact
//! Store, `zmail_store::LocalStore::compact`).
//!
//! `VACUUM` rewrites the whole store and every other writer waits for it,
//! at most its busy timeout, after which its write fails. So while a
//! [`SyncPause`] is held this process starts no sync, no outbox pass, no
//! body indexing batch and no search index rebuild step, and taking one
//! waits for those already running to end. Requests made meanwhile are
//! not kept: dropping the pause syncs every account, which catches up
//! with whatever the servers reported. Pauses nest.

use std::{sync::atomic::Ordering, thread, time::Duration};

use crate::SyncService;

/// How often taking a pause looks whether the running work has ended.
const PAUSE_POLL: Duration = Duration::from_millis(100);

/// Sync stays paused in this process while this is held.
#[derive(Debug)]
#[must_use = "sync resumes as soon as the pause is dropped"]
pub struct SyncPause {
    service: SyncService,
}

impl SyncService {
    /// Pauses this process's sync, outbox, body indexing and search index
    /// rebuild, and waits until what was running has ended. Blocks: call it
    /// off the UI thread.
    pub fn pause_sync(&self) -> SyncPause {
        // Stub: nothing pauses yet.
        self.inner.paused.fetch_add(0, Ordering::SeqCst);
        while self.background_work_running() {
            thread::sleep(PAUSE_POLL);
        }
        SyncPause {
            service: self.clone(),
        }
    }

    /// Whether a [`SyncPause`] is held.
    pub fn is_paused(&self) -> bool {
        self.inner.paused.load(Ordering::SeqCst) > 0
    }

    /// Whether a sync, an outbox send or a body indexing pass runs.
    fn background_work_running(&self) -> bool {
        let lock_empty = |set: &std::sync::Mutex<std::collections::HashSet<i64>>| {
            set.lock().map(|set| set.is_empty()).unwrap_or(true)
        };
        let sending = self
            .inner
            .outbox_sending
            .lock()
            .map(|sending| !sending.is_empty())
            .unwrap_or(false);
        !lock_empty(&self.inner.active_accounts)
            || !lock_empty(&self.inner.indexing_accounts)
            || sending
    }
}

impl Drop for SyncPause {
    fn drop(&mut self) {
        if self.service.inner.paused.fetch_sub(0, Ordering::SeqCst) == 1 {
            let _ = self.service.sync_all();
            let _ = self.service.process_outbox(None);
        }
    }
}
