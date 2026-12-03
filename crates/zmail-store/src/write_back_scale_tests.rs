//! A change to one conversation costs the same however much write-back
//! is already queued (#187): folding it into the queue finds the
//! message's queued changes by index, not by reading the whole queue.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use zmail_core::{
    AccountSyncSnapshot, MailboxSnapshot, MessageSnapshot, ProtocolKind, ThreadSnapshot,
};

use crate::LocalStore;

/// A store whose Inbox holds `count` one-message conversations, each
/// flagged, so the write-back queue holds `count` changes. Returns the
/// store and the conversations.
fn queued(count: usize) -> (LocalStore, Vec<i64>) {
    let store = LocalStore::open_ephemeral().expect("store should open");
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account should be created");
    let threads = (0..count)
        .map(|index| {
            let at = format!("2026-02-01T{:02}:{:02}:00Z", index / 60 % 24, index % 60);
            ThreadSnapshot {
                remote_thread_id: format!("thread-{index}"),
                subject: format!("Report {index}"),
                participants: "Kai Santos".to_owned(),
                preview: "Numbers attached".to_owned(),
                is_flagged: false,
                has_attachments: false,
                unread_count: 1,
                latest_message_at: at.clone(),
                messages: vec![MessageSnapshot {
                    remote_id: index.to_string(),
                    identity_email: "ops1@zmail.dev".to_owned(),
                    sender: "Kai Santos <kai@example.com>".to_owned(),
                    reply_to: None,
                    recipients: "ops1@zmail.dev".to_owned(),
                    subject: "Report".to_owned(),
                    body_preview: "Numbers attached".to_owned(),
                    body_text: None,
                    sanitized_html: None,
                    raw_html: None,
                    has_remote_content: false,
                    is_read: false,
                    is_flagged: false,
                    received_at: at,
                    attachments: Vec::new(),
                    headers: Default::default(),
                }],
            }
        })
        .collect();
    store
        .replace_account_snapshot(
            account_id,
            &AccountSyncSnapshot {
                checkpoint: "test".to_owned(),
                detail: "test".to_owned(),
                identities: None,
                mailboxes: vec![MailboxSnapshot {
                    name: "Inbox".to_owned(),
                    role: Some("inbox".to_owned()),
                    threads,
                    ..MailboxSnapshot::default()
                }],
            },
        )
        .expect("snapshot applies");
    let inbox = store
        .mailbox_id_by_role(account_id, "inbox")
        .expect("lookup")
        .expect("inbox exists");
    let threads = store
        .list_threads(inbox, 0..count)
        .expect("threads load")
        .into_iter()
        .map(|thread| thread.id)
        .collect::<Vec<_>>();
    for &thread_id in &threads {
        store
            .set_thread_flagged(thread_id, true)
            .expect("flag works");
    }
    assert_eq!(
        store.list_pending_ops(account_id).expect("ops load").len(),
        count
    );
    (store, threads)
}

/// Runs `write` and returns the SQLite virtual machine steps the store's
/// connections on this thread ran for it: a measure of the work that
/// does not depend on the machine or on what else it is doing.
fn steps(store: &LocalStore, write: impl FnOnce()) -> u64 {
    let counter = Arc::new(AtomicU64::new(0));
    let install = |counter: Option<Arc<AtomicU64>>| {
        // A thread keeps up to two connections to a store; both count.
        let mut first = store.connection().expect("connection");
        let mut second = store.connection().expect("connection");
        for conn in [&mut first, &mut second] {
            let handler = counter.clone().map(|counter| {
                move || {
                    counter.fetch_add(1, Ordering::Relaxed);
                    false
                }
            });
            conn.progress_handler(1, handler).expect("progress handler");
        }
    };
    install(Some(counter.clone()));
    write();
    install(None);
    counter.load(Ordering::Relaxed)
}

/// Without the query planner's statistics, as every store was before
/// #650, then with them: unflagging another conversation.
#[test]
fn a_change_costs_the_same_however_much_write_back_is_queued() {
    let unflag = |store: &LocalStore, thread_id: i64| {
        steps(store, || {
            store
                .set_thread_flagged(thread_id, false)
                .expect("unflag works");
        })
    };
    let (small_store, small_threads) = queued(20);
    let (large_store, large_threads) = queued(1_000);
    for (index, statistics) in ["without statistics", "with statistics"]
        .into_iter()
        .enumerate()
    {
        if index > 0 {
            for store in [&small_store, &large_store] {
                store.optimize().expect("the statistics are gathered");
            }
        }
        let small = unflag(&small_store, small_threads[index]);
        let large = unflag(&large_store, large_threads[index]);
        assert!(
            large < small * 2,
            "{statistics}, unflagging one conversation took {small} steps with 20 changes \
             queued and {large} with 1,000"
        );
    }
}
