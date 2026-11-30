//! The search index's background rebuild through the sync service (#250):
//! it runs on a thread of its own, never the caller's, and waits while a
//! sync writes, while the user is active and on battery power.

use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use zmail_core::{
    AccountSyncSnapshot, MailboxSnapshot, MessageSnapshot, ProtocolKind, ThreadSnapshot,
    preferences::IndexingPreferences,
};
use zmail_security::{InMemorySecretStore, SecretStore};
use zmail_store::{
    LocalStore,
    search_rebuild::{Gate, SearchIndexRebuild},
};

use crate::{
    SyncService,
    power::{PowerConditions, PowerMonitor},
    search_index::USER_IDLE_BEFORE_REBUILD,
};

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("the runtime starts")
}

struct Power(PowerConditions);

impl PowerMonitor for Power {
    fn conditions(&self) -> PowerConditions {
        self.0
    }
}

fn power(on_battery: bool) -> Arc<Power> {
    Arc::new(Power(PowerConditions {
        on_battery: Some(on_battery),
        metered: Some(false),
    }))
}

/// `count` one-message conversations in the Inbox.
fn snapshot(count: usize) -> AccountSyncSnapshot {
    let threads = (0..count)
        .map(|index| {
            let subject = format!("Rebuild report {index}");
            let at = format!("2026-03-{:02}T{:02}:00:00Z", 1 + index % 28, index % 24);
            ThreadSnapshot {
                remote_thread_id: format!("thread-{index}"),
                subject: subject.clone(),
                participants: "Alice <alice@example.com>".to_owned(),
                preview: format!("Notes {index}"),
                is_flagged: false,
                has_attachments: false,
                unread_count: 0,
                latest_message_at: at.clone(),
                messages: vec![MessageSnapshot {
                    remote_id: format!("message-{index}"),
                    identity_email: "ops@zmail.dev".to_owned(),
                    sender: "Alice <alice@example.com>".to_owned(),
                    reply_to: None,
                    recipients: "ops@zmail.dev".to_owned(),
                    subject,
                    body_preview: format!("Notes {index}"),
                    body_text: Some(format!("Kittiwake notes {index} for the review")),
                    sanitized_html: None,
                    raw_html: None,
                    has_remote_content: false,
                    is_read: true,
                    is_flagged: false,
                    received_at: at,
                    attachments: Vec::new(),
                    headers: Default::default(),
                }],
            }
        })
        .collect();
    AccountSyncSnapshot {
        checkpoint: "rebuild".to_owned(),
        detail: "rebuild".to_owned(),
        identities: None,
        mailboxes: vec![MailboxSnapshot {
            name: "Inbox".to_owned(),
            role: Some("inbox".to_owned()),
            threads,
            ..Default::default()
        }],
    }
}

/// A store with mail and a pending rebuild, and its account.
fn store_with_pending_rebuild(count: usize) -> (Arc<LocalStore>, i64) {
    let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account should be created");
    store
        .replace_account_snapshot(account_id, &snapshot(count))
        .expect("snapshot should apply");
    store
        .begin_search_index_rebuild()
        .expect("the rebuild is queued");
    (store, account_id)
}

fn service(runtime: &tokio::runtime::Runtime, store: &Arc<LocalStore>) -> SyncService {
    let secrets: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::default());
    let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    service.set_power_monitor(power(false));
    service
}

fn mark_syncing(service: &SyncService, account_id: i64, syncing: bool) {
    let mut active = service
        .inner
        .active_accounts
        .lock()
        .expect("active accounts");
    if syncing {
        active.insert(account_id);
    } else {
        active.remove(&account_id);
    }
}

/// The rebuild's scratch database beside the store.
fn scratch(store: &LocalStore) -> std::path::PathBuf {
    let mut path = store.path().as_os_str().to_owned();
    path.push(".search-rebuild");
    path.into()
}

fn rebuild(store: &LocalStore) -> SearchIndexRebuild {
    store.search_index_rebuild().expect("the state reads")
}

#[test]
fn starting_the_rebuild_leaves_the_work_to_a_thread_of_its_own() {
    let runtime = runtime();
    let (store, account_id) = store_with_pending_rebuild(150);
    let service = service(&runtime, &store);
    let pending = SearchIndexRebuild::Copying;

    // While a sync of the account runs, the rebuild waits, so nothing can
    // have been done by the time starting it returns: the caller (the UI
    // thread, in the app) never takes a step.
    mark_syncing(&service, account_id, true);
    service.start_search_index_rebuild();
    service.start_search_index_rebuild();
    assert_eq!(rebuild(&store), pending);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(rebuild(&store), pending, "the rebuild waits for the sync");
    assert!(
        !scratch(&store).exists(),
        "no step was taken: the new index's scratch database does not exist yet"
    );

    // Once the sync is over, the worker thread finishes it.
    mark_syncing(&service, account_id, false);
    let started = Instant::now();
    while rebuild(&store) != SearchIndexRebuild::Done {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the rebuild never finished: {:?}",
            rebuild(&store)
        );
        thread::sleep(Duration::from_millis(20));
    }
    let hits = store
        .search_threads(account_id, "rebuild r 149", 10)
        .expect("searches");
    assert_eq!(
        hits.iter()
            .map(|hit| hit.subject.as_str())
            .collect::<Vec<_>>(),
        ["Rebuild report 149"]
    );
}

#[test]
fn the_rebuild_waits_for_syncs_the_user_and_battery_power() {
    let runtime = runtime();
    let (store, account_id) = store_with_pending_rebuild(1);
    let service = service(&runtime, &store);
    assert_eq!(service.search_rebuild_gate(), Gate::Go);

    mark_syncing(&service, account_id, true);
    assert!(matches!(service.search_rebuild_gate(), Gate::Wait(_)));
    mark_syncing(&service, account_id, false);
    assert_eq!(service.search_rebuild_gate(), Gate::Go);

    // Nor while body indexing writes.
    service
        .inner
        .indexing_accounts
        .lock()
        .expect("indexing accounts")
        .insert(account_id);
    assert!(matches!(service.search_rebuild_gate(), Gate::Wait(_)));
    service
        .inner
        .indexing_accounts
        .lock()
        .expect("indexing accounts")
        .remove(&account_id);
    assert_eq!(service.search_rebuild_gate(), Gate::Go);

    service.note_user_activity();
    match service.search_rebuild_gate() {
        Gate::Wait(wait) => assert!(
            wait <= USER_IDLE_BEFORE_REBUILD && wait > Duration::ZERO,
            "{wait:?}"
        ),
        other => panic!("the rebuild should wait for the user, not {other:?}"),
    }

    let quiet = SyncService::new(
        runtime.handle().clone(),
        store.clone(),
        Arc::new(InMemorySecretStore::default()),
    );
    quiet.set_power_monitor(power(true));
    assert!(
        matches!(quiet.search_rebuild_gate(), Gate::Wait(_)),
        "on battery power the rebuild waits"
    );
    let mut preferences = store.ui_preferences().expect("preferences");
    preferences.indexing = IndexingPreferences {
        on_battery: true,
        ..preferences.indexing
    };
    store
        .save_ui_preferences(&preferences)
        .expect("preferences save");
    assert_eq!(
        quiet.search_rebuild_gate(),
        Gate::Go,
        "unless indexing on battery power is allowed"
    );

    // Background indexing turned off: the user said no background work.
    preferences.indexing.enabled = false;
    store
        .save_ui_preferences(&preferences)
        .expect("preferences save");
    assert!(matches!(service.search_rebuild_gate(), Gate::Wait(_)));
    assert!(matches!(quiet.search_rebuild_gate(), Gate::Wait(_)));
}

/// Compact Store pauses sync (`pause.rs`): taking the pause waits for a
/// running sync to end, nothing starts while it is held, and dropping it
/// lets everything run again.
#[test]
fn a_pause_holds_sync_and_background_work_until_dropped() {
    let runtime = runtime();
    let (store, account_id) = store_with_pending_rebuild(1);
    let service = service(&runtime, &store);
    mark_syncing(&service, account_id, true);
    let (paused_tx, paused_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let pausing = {
        let service = service.clone();
        thread::spawn(move || {
            let pause = service.pause_sync();
            paused_tx.send(()).expect("the test waits");
            let _ = release_rx.recv();
            drop(pause);
        })
    };
    assert!(
        paused_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the pause waits for the running sync"
    );
    mark_syncing(&service, account_id, false);
    paused_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the pause is taken once the sync ends");

    assert!(service.is_paused());
    assert!(!service.sync_account(account_id).expect("asks"));
    assert!(matches!(service.search_rebuild_gate(), Gate::Wait(_)));

    release_tx.send(()).expect("the pause is held");
    pausing.join().expect("the pause ends");
    // Resuming syncs every account again (the demo account's fails at
    // once, having no server), and new syncs may start.
    assert!(!service.is_paused());
}
