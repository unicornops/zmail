//! Keeping the store's query planner statistics up to date (#650).
//!
//! SQLite plans each query from its statistics on the tables (`ANALYZE`),
//! and without them it guesses. [`LocalStore::optimize`] gathers them where
//! they are missing or out of date by tenfold, one index per write
//! transaction, never waiting for the write lock. SQLite's advice for connections open as long as the app runs is to
//! do that when it starts and every so often after (`PRAGMA optimize`); the
//! store's connections are kept per thread until the app quits, so the
//! process that holds the sync lock does it here, on a background thread,
//! and the window's and the terminal's UI threads never do.
//!
//! - **After start**: [`FIRST_RUN_AFTER`] in, past the cold start and the
//!   first sync's busiest writes. On a store that has never had statistics
//!   (every store before #650) that run analyses every table.
//! - **Every hour** after that ([`RUN_EVERY`]); most runs find nothing to
//!   do and cost a few B-tree size estimates.
//! - **Again in a minute** ([`RETRY_AFTER`]) when another connection held
//!   the write lock and tables were left, or the run failed.
//!
//! Quitting does not wait for it. A run is on a thread of its own, not
//! the runtime's blocking pool, whose shutdown would wait for it (the
//! first run takes 2.5 s at a million conversations): it ends with the
//! process, and SQLite rolls back the index it was analysing, which the
//! next start analyses again.
//!
//! [`LocalStore::optimize`]: zmail_store::LocalStore::optimize

use std::{sync::atomic::Ordering, time::Duration};

use tokio::time::sleep;

use crate::SyncService;

/// How long after the service starts (or takes the sync over) the first
/// run waits.
pub(crate) const FIRST_RUN_AFTER: Duration = Duration::from_secs(60);
/// How often it runs after a run that finished.
pub(crate) const RUN_EVERY: Duration = Duration::from_secs(60 * 60);
/// How soon it runs again after a run that left tables or failed.
pub(crate) const RETRY_AFTER: Duration = Duration::from_secs(60);

impl SyncService {
    /// Starts keeping the store's query planner statistics up to date (see
    /// the module docs), once. While another process syncs
    /// ([`SyncService::runs_sync`]) it starts only if this one takes the
    /// sync over.
    pub fn start_store_maintenance(&self) {
        self.start_store_maintenance_after(FIRST_RUN_AFTER);
    }

    /// [`Self::start_store_maintenance`] with the first run `first_run_after`
    /// the start.
    pub(crate) fn start_store_maintenance_after(&self, first_run_after: Duration) {
        if !self.syncs_or_defer(|deferred| deferred.maintenance = true) {
            return;
        }
        if self.inner.maintenance_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let store = self.inner.store.clone();
        self.inner.handle.spawn(async move {
            sleep(first_run_after).await;
            loop {
                let run = store.clone();
                let (done, ran) = tokio::sync::oneshot::channel();
                let spawned = std::thread::Builder::new()
                    .name("zmail-store-statistics".to_owned())
                    .spawn(move || {
                        let _ = done.send(run.optimize());
                    });
                // A run that failed (the disk full, say), or a thread that
                // could not start, is tried again like a run that was left
                // part done.
                let finished = spawned.is_ok()
                    && matches!(ran.await, Ok(Ok(statistics)) if !statistics.stopped_by_lock);
                sleep(if finished { RUN_EVERY } else { RETRY_AFTER }).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Instant};

    use zmail_core::ProtocolKind;
    use zmail_security::InMemorySecretStore;
    use zmail_store::LocalStore;

    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_sync_service_gathers_the_planner_statistics_in_the_background() {
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        // An account and its identities: tables with rows and indexes.
        store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        assert!(
            !store
                .planner_statistics_gathered()
                .expect("the statistics are looked up"),
            "a new store has none"
        );

        let service = SyncService::new(
            tokio::runtime::Handle::current(),
            store.clone(),
            InMemorySecretStore::shared(),
        );
        service.start_store_maintenance_after(Duration::ZERO);
        service.start_store_maintenance_after(Duration::ZERO);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !store
            .planner_statistics_gathered()
            .expect("the statistics are looked up")
        {
            assert!(
                Instant::now() < deadline,
                "the maintenance gathered the statistics"
            );
            sleep(Duration::from_millis(20)).await;
        }
    }
}
