//! Send Later in the store (`scheduled_sends.rs`): a scheduled message
//! waits in the outbox for its time, can be moved, sent now or taken back
//! until it is claimed, and never leaves early.

use std::time::Duration;

use rusqlite::params;
use zmail_core::{DraftState, NewDraft, OutboxJobState, ProtocolKind, time::Stamp};

use crate::{LocalStore, Refusal};

/// A store with one account and a draft to `kai@example.test`.
fn store_with_draft() -> (LocalStore, i64, i64) {
    let store = LocalStore::open_ephemeral().expect("store opens");
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account");
    let identity = store
        .list_identities(account_id)
        .expect("identities")
        .into_iter()
        .next()
        .expect("an identity");
    let draft_id = store
        .create_draft(&NewDraft {
            account_id,
            identity_id: identity.id,
            to: vec!["Kai <kai@example.test>".to_owned()],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Later".to_owned(),
            body: "Body".to_owned(),
            threading: Default::default(),
        })
        .expect("draft");
    (store, account_id, draft_id)
}

/// `seconds` from now.
fn in_seconds(seconds: i64) -> Stamp {
    Stamp::from_seconds(Stamp::now().seconds() + seconds).expect("a time")
}

/// Makes job `job_id`'s time come now, as the clock reaching it would.
fn make_due(store: &LocalStore, job_id: i64) {
    let past = Stamp::from_seconds(Stamp::now().seconds() - 1)
        .expect("a time")
        .format_utc();
    store
        .connection()
        .expect("connection")
        .execute(
            "UPDATE outbox_jobs SET next_attempt_at = ?2, send_at = ?2 WHERE id = ?1",
            params![job_id, past],
        )
        .expect("updated");
}

fn refusal(error: &anyhow::Error) -> Option<Refusal> {
    error.downcast_ref::<Refusal>().copied()
}

#[test]
fn a_scheduled_message_waits_in_the_outbox_until_its_time() {
    let (store, account_id, draft_id) = store_with_draft();
    let at = in_seconds(3_600);
    let job_id = store.schedule_draft(draft_id, at).expect("scheduled");

    let jobs = store.list_unsent_outbox_jobs(None).expect("jobs");
    assert_eq!(jobs.len(), 1);
    let job = &jobs[0];
    assert_eq!(job.id, job_id);
    assert_eq!(job.state, OutboxJobState::Queued);
    assert_eq!(job.send_at.as_deref(), Some(at.format_utc().as_str()));
    assert_eq!(
        job.next_attempt_at.as_deref(),
        Some(at.format_utc().as_str())
    );
    assert_eq!(job.scheduled_for(), Some(at));
    assert_eq!(store.scheduled_send_count().expect("count"), 1);
    assert_eq!(
        store
            .draft_detail(draft_id)
            .expect("loads")
            .expect("draft")
            .state,
        DraftState::Queued,
        "it is in the Outbox, not Drafts"
    );

    assert!(
        store
            .claim_due_outbox_job(Some(account_id))
            .expect("claim runs")
            .is_none(),
        "nothing hands it out before its time"
    );

    make_due(&store, job_id);
    let claimed = store
        .claim_due_outbox_job(Some(account_id))
        .expect("claim runs")
        .expect("due now");
    assert_eq!(claimed.job_id, job_id);
    let job = &store.list_unsent_outbox_jobs(None).expect("jobs")[0];
    assert_eq!(job.state, OutboxJobState::Sending);
    assert_eq!(
        job.send_at, None,
        "once claimed it is a send like any other"
    );
    assert_eq!(job.scheduled_for(), None);
    assert_eq!(store.scheduled_send_count().expect("count"), 0);
}

#[test]
fn a_time_that_has_passed_is_refused_and_the_draft_stays() {
    let (store, _, draft_id) = store_with_draft();
    let error = store
        .schedule_draft(draft_id, in_seconds(-60))
        .expect_err("refused");
    assert_eq!(
        refusal(&error),
        Some(Refusal::SendTimePassed { draft_id }),
        "{error}"
    );
    assert!(store.list_outbox_jobs(None).expect("jobs").is_empty());
    assert_eq!(
        store
            .draft_detail(draft_id)
            .expect("loads")
            .expect("draft")
            .state,
        DraftState::Editing
    );
}

#[test]
fn a_scheduled_draft_is_checked_as_send_checks_it() {
    let (store, _, draft_id) = store_with_draft();
    store
        .schedule_draft(draft_id, in_seconds(3_600))
        .expect("scheduled");
    let error = store
        .schedule_draft(draft_id, in_seconds(7_200))
        .expect_err("not twice");
    assert_eq!(
        refusal(&error),
        Some(Refusal::DraftAlreadyQueued { draft_id })
    );
    let error = store
        .queue_draft(draft_id)
        .expect_err("nor sent now as well");
    assert_eq!(
        refusal(&error),
        Some(Refusal::DraftAlreadyQueued { draft_id }),
        "a scheduled message never also takes the immediate path"
    );
    assert_eq!(store.list_outbox_jobs(None).expect("jobs").len(), 1);
}

#[test]
fn a_scheduled_message_can_be_moved_until_it_is_claimed() {
    let (store, account_id, draft_id) = store_with_draft();
    let job_id = store
        .schedule_draft(draft_id, in_seconds(3_600))
        .expect("scheduled");
    let later = in_seconds(7_200);
    assert!(store.reschedule_outbox_job(job_id, later).expect("moves"));
    let job = &store.list_unsent_outbox_jobs(None).expect("jobs")[0];
    assert_eq!(job.scheduled_for(), Some(later));
    assert_eq!(
        job.next_attempt_at.as_deref(),
        Some(later.format_utc().as_str())
    );

    let error = store
        .reschedule_outbox_job(job_id, in_seconds(-1))
        .expect_err("not into the past");
    assert_eq!(refusal(&error), Some(Refusal::SendTimePassed { draft_id }));
    assert_eq!(
        store.list_unsent_outbox_jobs(None).expect("jobs")[0].scheduled_for(),
        Some(later),
        "a refused move changes nothing"
    );

    make_due(&store, job_id);
    store
        .claim_due_outbox_job(Some(account_id))
        .expect("claim runs")
        .expect("claimed");
    assert!(
        !store
            .reschedule_outbox_job(job_id, in_seconds(3_600))
            .expect("runs"),
        "too late once it has started sending"
    );
}

#[test]
fn send_now_takes_the_undo_send_delay_instead_of_the_time() {
    let (store, account_id, draft_id) = store_with_draft();
    let job_id = store
        .schedule_draft(draft_id, in_seconds(3_600))
        .expect("scheduled");
    assert!(
        store
            .send_scheduled_now(job_id, Duration::from_secs(30))
            .expect("runs")
    );
    let job = &store.list_unsent_outbox_jobs(None).expect("jobs")[0];
    assert_eq!(job.send_at, None, "it is a message sent now");
    assert_eq!(job.scheduled_for(), None);
    assert!(
        store
            .claim_due_outbox_job(Some(account_id))
            .expect("claim runs")
            .is_none(),
        "the undo-send delay still holds it"
    );
    assert!(
        store.cancel_queued_outbox_job(job_id).expect("runs"),
        "and Undo Send can take it back"
    );

    let job_id = store
        .schedule_draft(draft_id, in_seconds(3_600))
        .expect("scheduled again");
    assert!(
        store
            .send_scheduled_now(job_id, Duration::ZERO)
            .expect("runs")
    );
    assert_eq!(
        store
            .claim_due_outbox_job(Some(account_id))
            .expect("claim runs")
            .map(|job| job.job_id),
        Some(job_id),
        "with no delay it goes at the next pass"
    );
    assert!(
        !store
            .send_scheduled_now(job_id, Duration::ZERO)
            .expect("runs"),
        "nothing waits once it is sending"
    );
}

#[test]
fn only_scheduled_messages_are_moved_or_sent_now() {
    let (store, _, draft_id) = store_with_draft();
    // A message sent now, waiting out its undo-send delay.
    let job_id = store
        .queue_draft_after(draft_id, Duration::from_secs(30))
        .expect("queued");
    assert_eq!(
        store.list_unsent_outbox_jobs(None).expect("jobs")[0].scheduled_for(),
        None
    );
    assert!(
        !store
            .reschedule_outbox_job(job_id, in_seconds(3_600))
            .expect("runs")
    );
    assert!(
        !store
            .send_scheduled_now(job_id, Duration::ZERO)
            .expect("runs")
    );
    assert_eq!(store.scheduled_send_count().expect("count"), 0);
    assert!(
        !store
            .reschedule_outbox_job(job_id + 100, in_seconds(3_600))
            .expect("runs"),
        "nor a job that is not there"
    );
}

#[test]
fn cancelling_a_scheduled_message_puts_it_back_in_drafts() {
    let (store, _, draft_id) = store_with_draft();
    let job_id = store
        .schedule_draft(draft_id, in_seconds(3_600))
        .expect("scheduled");
    assert!(store.cancel_queued_outbox_job(job_id).expect("cancels"));
    assert!(store.list_outbox_jobs(None).expect("jobs").is_empty());
    let draft = store.draft_detail(draft_id).expect("loads").expect("draft");
    assert_eq!(draft.state, DraftState::Editing);
    assert_eq!(draft.subject, "Later");
}

#[test]
fn the_send_at_migration_keeps_waiting_messages_as_sends_now() {
    let (store, _, draft_id) = store_with_draft();
    let job_id = store.queue_draft(draft_id).expect("queued");
    // The store as it was before migration 0043.
    store
        .connection()
        .expect("connection")
        .execute_batch(
            "ALTER TABLE outbox_jobs DROP COLUMN send_at;
             DELETE FROM schema_migrations WHERE version = '0043_outbox_send_at';",
        )
        .expect("rolled back");
    store.apply_migrations().expect("migrates");
    let jobs = store.list_outbox_jobs(None).expect("jobs");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id, job_id);
    assert_eq!(jobs[0].send_at, None);
    assert_eq!(jobs[0].state, OutboxJobState::Queued);
}
