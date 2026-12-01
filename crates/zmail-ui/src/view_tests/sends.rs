//! The view tests' outbox: a sync service that never sends (#647).
//!
//! The harness builds its sync service with [`NeverSends`] in place of the
//! accounts' servers ([`SyncService::with_outbox_sender`]). Send, Retry
//! Now, Send Now and the outbox poll still start their passes, but a pass
//! only notes the messages it would have sent and leaves the outbox as it
//! is. Nothing writes to the store behind a test's back, so a test that
//! wants a send to fail or go through records that itself
//! (`record_outbox_failure`, `record_outbox_sent`).
//!
//! [`SyncService::with_outbox_sender`]: zmail_sync::SyncService::with_outbox_sender

use std::{
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

use anyhow::Result;
use zmail_core::{OutboxJobState, time::Stamp, time::parse_timestamp};
use zmail_store::LocalStore;
use zmail_sync::OutboxSender;

/// How long [`NeverSends::wait_for_send`] waits for the pass that the
/// sync service runs on its own runtime thread.
const PASS_WAIT_LIMIT: Duration = Duration::from_secs(60);

/// An outbox sender that sends nothing and notes what each pass would have
/// sent (see the module docs).
#[derive(Default)]
pub(super) struct NeverSends {
    /// The jobs each pass found due, pass by pass.
    passes: Mutex<Vec<Vec<i64>>>,
    /// Woken after every pass.
    passed: Condvar,
}

impl OutboxSender for NeverSends {
    fn send_due(&self, store: &LocalStore, account_id: Option<i64>) -> Result<usize> {
        // What the store's claim hands out: queued or retrying jobs whose
        // time has come.
        let now = Stamp::now();
        let due = store
            .list_unsent_outbox_jobs(account_id)?
            .into_iter()
            .filter(|job| matches!(job.state, OutboxJobState::Queued | OutboxJobState::Retrying))
            .filter(|job| {
                job.next_attempt_at
                    .as_deref()
                    .and_then(parse_timestamp)
                    .is_none_or(|at| at <= now)
            })
            .map(|job| job.id)
            .collect::<Vec<_>>();
        let tried = due.len();
        self.passes
            .lock()
            .expect("the passes lock should not be poisoned")
            .push(due);
        self.passed.notify_all();
        Ok(tried)
    }
}

impl NeverSends {
    /// Every job a pass would have sent so far, in the order first found.
    pub(super) fn would_have_sent(&self) -> Vec<i64> {
        let passes = self
            .passes
            .lock()
            .expect("the passes lock should not be poisoned");
        let mut jobs = Vec::new();
        for job in passes.iter().flatten() {
            if !jobs.contains(job) {
                jobs.push(*job);
            }
        }
        jobs
    }

    /// Waits until a pass would have sent outbox job `job_id`. Send and
    /// Retry Now start their pass on the sync service's runtime thread, so
    /// it may not have run when the click returns.
    pub(super) fn wait_for_send(&self, job_id: i64) {
        let deadline = Instant::now() + PASS_WAIT_LIMIT;
        let mut passes = self
            .passes
            .lock()
            .expect("the passes lock should not be poisoned");
        while !passes.iter().flatten().any(|job| *job == job_id) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "no outbox pass would have sent job {job_id}"
            );
            passes = self
                .passed
                .wait_timeout(passes, left)
                .expect("the passes lock should not be poisoned")
                .0;
        }
    }
}
