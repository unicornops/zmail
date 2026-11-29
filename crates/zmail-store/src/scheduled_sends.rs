//! Send Later (#138): outbox jobs held until a time the user chose.
//!
//! A scheduled message is an ordinary queued outbox job whose
//! `next_attempt_at` is the chosen time, which [`LocalStore::claim_due_outbox_job`]
//! never hands out before, and whose `send_at` remembers that time so the
//! frontends can show it and move it. Claiming the job clears `send_at`:
//! from then on it is a send like any other, with the outbox's retries.
//!
//! Until it is claimed, a scheduled message can be taken back as Undo Send
//! takes one back ([`LocalStore::cancel_queued_outbox_job`]), moved to
//! another time ([`LocalStore::reschedule_outbox_job`]), or sent now
//! ([`LocalStore::send_scheduled_now`]). Each of these and the claim take
//! the write lock first, so a message is never both sent and changed.
//!
//! The message waits on this device: only a running Zmail sends it, at
//! the first outbox pass after its time (or at the next start).

use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use zmail_core::{OutboxJobState, time::Stamp};

use crate::{LocalStore, Refusal, utc_now_timestamp, utc_timestamp_at_least};

/// When a scheduled job is to go (see the module docs). `NULL` for a
/// message sent now, and once a job's first attempt has begun.
pub(crate) const OUTBOX_SEND_AT_SCHEMA: &str = r#"
ALTER TABLE outbox_jobs ADD COLUMN send_at TEXT;
"#;

/// When a queued draft goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueueDue {
    /// Once this long (the undo-send delay) has passed.
    After(Duration),
    /// At this time (Send Later).
    At(Stamp),
}

impl LocalStore {
    /// Queues a draft to send at `at` (Send Later) and returns its outbox
    /// job id. The draft is checked as [`Self::queue_draft`] checks it,
    /// and a time that has already passed is refused
    /// ([`Refusal::SendTimePassed`]), so a message never leaves at once
    /// that was meant to wait.
    pub fn schedule_draft(&self, draft_id: i64, at: Stamp) -> Result<i64> {
        self.queue_draft_due(draft_id, QueueDue::At(at))
    }

    /// Moves a scheduled message that has not started sending to `at`.
    ///
    /// Returns `false`, changing nothing, when there is nothing waiting to
    /// move: the job has been claimed for delivery, has gone, or is not a
    /// scheduled one. A time that has already passed is refused.
    pub fn reschedule_outbox_job(&self, job_id: i64, at: Stamp) -> Result<bool> {
        let mut conn = self.connection()?;
        let transaction = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("failed to begin the outbox reschedule transaction")?;
        let Some(draft_id) = waiting_scheduled_job(&transaction, job_id)? else {
            return Ok(false);
        };
        if at <= Stamp::now() {
            bail!(Refusal::SendTimePassed { draft_id });
        }
        let at = at.format_utc();
        transaction.execute(
            r#"
            UPDATE outbox_jobs
            SET next_attempt_at = ?2, send_at = ?2, updated_at = ?3
            WHERE id = ?1
            "#,
            params![job_id, at, utc_now_timestamp()],
        )?;
        transaction
            .commit()
            .context("failed to commit the outbox reschedule transaction")?;
        Ok(true)
    }

    /// Sends a scheduled message that has not started sending once
    /// `delay` (the undo-send delay) has passed, instead of at its time.
    /// It is then a message sent now, which Undo Send can take back.
    ///
    /// Returns `false`, changing nothing, when there is nothing waiting:
    /// the job has been claimed, has gone, or is not a scheduled one.
    pub fn send_scheduled_now(&self, job_id: i64, delay: Duration) -> Result<bool> {
        let mut conn = self.connection()?;
        let transaction = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("failed to begin the outbox send-now transaction")?;
        if waiting_scheduled_job(&transaction, job_id)?.is_none() {
            return Ok(false);
        }
        let now = utc_now_timestamp();
        let due = if delay.is_zero() {
            now.clone()
        } else {
            utc_timestamp_at_least(delay)
        };
        transaction.execute(
            r#"
            UPDATE outbox_jobs
            SET next_attempt_at = ?2, send_at = NULL, updated_at = ?3
            WHERE id = ?1
            "#,
            params![job_id, due, now],
        )?;
        transaction
            .commit()
            .context("failed to commit the outbox send-now transaction")?;
        Ok(true)
    }

    /// How many messages wait for a time chosen with Send Later, across
    /// every account: what quitting leaves unsent until Zmail runs again.
    pub fn scheduled_send_count(&self) -> Result<usize> {
        let conn = self.connection()?;
        conn.query_row(
            "SELECT COUNT(*) FROM outbox_jobs WHERE state = ?1 AND send_at IS NOT NULL",
            params![OutboxJobState::Queued.as_str()],
            |row| row.get::<_, usize>(0),
        )
        .context("failed to count the scheduled messages")
    }
}

/// The draft of job `job_id` when it is a scheduled message still waiting
/// for its time: queued, with a `send_at`.
fn waiting_scheduled_job(
    transaction: &rusqlite::Transaction<'_>,
    job_id: i64,
) -> Result<Option<i64>> {
    let job = transaction
        .query_row(
            "SELECT draft_id, state, send_at FROM outbox_jobs WHERE id = ?1",
            params![job_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()
        .context("failed to load the scheduled outbox job")?;
    Ok(job.and_then(|(draft_id, state, send_at)| {
        (state == OutboxJobState::Queued.as_str() && send_at.is_some()).then_some(draft_id)
    }))
}
