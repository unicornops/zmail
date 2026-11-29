//! Send Later through the sync service: a scheduled message is never sent
//! before its time, whatever runs an outbox pass, and goes at the first
//! pass after it, including the first one after a restart.

use std::{sync::Arc, thread, time::Duration};

use zmail_core::{DraftState, NewDraft, OutboxJobState, ProtocolKind, time::Stamp};
use zmail_security::{InMemorySecretStore, SecretStore};
use zmail_store::LocalStore;

use crate::SyncService;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("the runtime starts")
}

/// A demo account with one draft, and the draft's id.
fn store_with_draft() -> (Arc<LocalStore>, i64, i64) {
    let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account should be created");
    let identity_id = store.list_identities(account_id).expect("identities load")[0].id;
    let draft_id = store
        .create_draft(&NewDraft {
            account_id,
            identity_id,
            to: vec!["dest@example.com".to_owned()],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Send later".to_owned(),
            body: "Held until Monday".to_owned(),
            threading: Default::default(),
        })
        .expect("draft should be created");
    (store, account_id, draft_id)
}

fn in_seconds(seconds: i64) -> Stamp {
    Stamp::from_seconds(Stamp::now().seconds() + seconds).expect("a time")
}

/// The job's attempts so far and its state.
fn job(store: &LocalStore, job_id: i64) -> (usize, OutboxJobState) {
    let job = store
        .list_outbox_jobs(None)
        .expect("jobs load")
        .into_iter()
        .find(|job| job.id == job_id)
        .expect("the job exists");
    (job.attempt_count, job.state)
}

#[test]
fn a_scheduled_message_waits_for_its_time_and_goes_after_a_restart() {
    let runtime = runtime();
    let (store, account_id, draft_id) = store_with_draft();
    let secrets: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::default());
    let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets.clone());
    let job_id = service
        .schedule_draft(draft_id, in_seconds(3_600))
        .expect("scheduled");

    // Send's pass, a finished sync's, a wake from sleep: none sends it.
    assert_eq!(
        service
            .process_outbox_and_wait(None)
            .expect("the pass runs"),
        0
    );
    service.signal_wake();
    assert_eq!(
        service
            .process_outbox_and_wait(Some(account_id))
            .expect("the pass runs"),
        0
    );
    assert_eq!(job(&store, job_id), (0, OutboxJobState::Queued));
    assert_eq!(
        store
            .draft_detail(draft_id)
            .expect("loads")
            .expect("draft")
            .state,
        DraftState::Queued
    );

    // Zmail closes; the time comes while it is closed.
    drop(service);
    assert!(
        store
            .reschedule_outbox_job(job_id, in_seconds(1))
            .expect("moves")
    );
    thread::sleep(Duration::from_millis(2_100));

    // The next start's outbox poll takes it at once (and, with no
    // credentials here, records a failed attempt).
    let restarted = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    restarted
        .process_outbox_and_wait(None)
        .expect("the pass runs");
    let (attempts, state) = job(&store, job_id);
    assert_eq!(attempts, 1, "it went once its time had come");
    assert_ne!(state, OutboxJobState::Queued);
    assert_eq!(store.scheduled_send_count().expect("count"), 0);
}

#[test]
fn send_now_sends_a_scheduled_message_at_once() {
    let runtime = runtime();
    let (store, _, draft_id) = store_with_draft();
    let secrets: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::default());
    let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    let job_id = service
        .schedule_draft(draft_id, in_seconds(3_600))
        .expect("scheduled");
    assert!(
        service
            .send_scheduled_now(job_id, Duration::ZERO)
            .expect("sends now")
    );
    service
        .process_outbox_and_wait(None)
        .expect("the pass runs");
    assert_eq!(job(&store, job_id).0, 1, "it was attempted");
    assert!(
        !service
            .send_scheduled_now(job_id, Duration::ZERO)
            .expect("runs"),
        "nothing waits any more"
    );
}

#[test]
fn a_scheduled_message_is_refused_for_a_time_that_has_passed() {
    let runtime = runtime();
    let (store, _, draft_id) = store_with_draft();
    let secrets: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::default());
    let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    let error = service
        .schedule_draft(draft_id, in_seconds(-5))
        .expect_err("refused");
    assert_eq!(
        error.downcast_ref::<zmail_store::Refusal>().copied(),
        Some(zmail_store::Refusal::SendTimePassed { draft_id })
    );
    assert!(store.list_outbox_jobs(None).expect("jobs").is_empty());
}
