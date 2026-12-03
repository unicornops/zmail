//! What the follow-up reminders (#138) add to every store refresh (#628):
//! the window counts the Reminders view after each change (mark read,
//! flag, archive) to show or hide its sidebar row, and looks up each
//! listed row's reminder. Both should cost the same however large the
//! mailbox is: nothing much when there are no reminders, and a little
//! per reminder when there are some. Before #628 the count walked every
//! conversation in the store, which made those actions 2.6 times slower
//! at 100,000 conversations and 4 times slower at a million.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use zmail_core::{MailboxSelection, ProtocolKind, ThreadCounts, VirtualMailbox};
use zmail_test_support::SyntheticMailboxSpec;

use crate::LocalStore;

/// Reminders set in the "some reminders" stores.
const REMINDERS: usize = 100;
/// The rows a list page shows.
const PAGE: usize = 60;
const SET_AT: &str = "2026-11-30T09:00:00Z";
const DUE: &str = "2026-12-02T08:00:00Z";

/// A store whose Inbox holds `conversations` one-message conversations,
/// with a follow-up reminder on the newest `reminders` of them. Returns
/// the store and the ids of a page of the Inbox, the newest first.
fn inbox(conversations: usize, reminders: usize) -> (LocalStore, Vec<i64>) {
    let store = LocalStore::open_ephemeral().expect("store should open");
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account should be created");
    let spec = SyntheticMailboxSpec {
        mailbox_count: 1,
        threads_per_mailbox: conversations,
        messages_per_thread: 1,
        average_body_bytes: 200,
    };
    let mut snapshot = spec.snapshot(7, 0);
    let inbox = &mut snapshot.mailboxes[0];
    inbox.name = "INBOX".to_owned();
    inbox.role = Some("inbox".to_owned());
    store
        .replace_account_snapshot(account_id, &snapshot)
        .expect("the Inbox is written");
    let inbox = store
        .mailbox_id_by_role(account_id, "inbox")
        .expect("the mailbox lookup works")
        .expect("the Inbox exists");
    let listed = store
        .list_threads(inbox, 0..PAGE.max(reminders))
        .expect("the Inbox lists")
        .into_iter()
        .map(|thread| thread.id)
        .collect::<Vec<_>>();
    store
        .thread_batch(|batch| {
            listed[..reminders]
                .iter()
                .try_for_each(|&thread_id| batch.set_follow_up_reminder(thread_id, DUE, SET_AT))
        })
        .expect("the batch runs")
        .expect("the reminders are set");
    (store, listed[..PAGE].to_vec())
}

/// Runs `read` and returns the SQLite virtual machine steps the store's
/// connections on this thread ran for it: a measure of the work that
/// does not depend on the machine or on what else it is doing.
fn steps<T>(store: &LocalStore, read: impl FnOnce() -> T) -> (u64, T) {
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
    let value = read();
    install(None);
    (counter.load(Ordering::Relaxed), value)
}

/// The steps of the Reminders view's count, as every refresh reads it,
/// and the count.
fn reminder_count(store: &LocalStore) -> (u64, ThreadCounts) {
    steps(store, || {
        store
            .selection_counts(&MailboxSelection::Virtual(VirtualMailbox::Reminders))
            .expect("the Reminders view counts")
    })
}

/// The steps of looking up a page of rows' reminders, as the list does
/// when it draws, and how many of them have one.
fn row_lookups(store: &LocalStore, page: &[i64]) -> (u64, usize) {
    let (steps, states) = steps(store, || {
        store.follow_up_states(page).expect("the reminders load")
    });
    (steps, states.len())
}

/// Each test measures its stores without the query planner's statistics,
/// as every store was before #650, then with them.
const STATISTICS: [&str; 2] = ["without statistics", "with statistics"];

/// Gathers the planner's statistics on `stores` when `statistics` says
/// so.
fn gather(statistics: &str, stores: [&LocalStore; 2]) {
    if statistics == STATISTICS[1] {
        for store in stores {
            store.optimize().expect("the statistics are gathered");
        }
    }
}

#[test]
fn counting_the_reminders_view_costs_the_same_in_a_small_and_a_large_mailbox() {
    for reminders in [0, REMINDERS] {
        let (small_store, _) = inbox(1_000, reminders);
        let (large_store, _) = inbox(20_000, reminders);
        for statistics in STATISTICS {
            gather(statistics, [&small_store, &large_store]);
            let (small, small_counts) = reminder_count(&small_store);
            let (large, large_counts) = reminder_count(&large_store);
            assert_eq!(small_counts.total_threads, reminders);
            assert_eq!(large_counts.total_threads, reminders);
            eprintln!(
                "the Reminders count with {reminders} reminders, {statistics}: {small} steps \
                 at 1,000 conversations, {large} at 20,000"
            );
            assert!(
                large * 2 < small * 3,
                "with {reminders} reminders, {statistics}, counting the Reminders view took \
                 {small} steps at 1,000 conversations and {large} at 20,000"
            );
            // A few steps per reminder, not per conversation in the store.
            assert!(
                large < 200 + 200 * reminders as u64,
                "with {reminders} reminders, {statistics}, counting the Reminders view at \
                 20,000 conversations took {large} steps"
            );
        }
    }
}

#[test]
fn looking_up_a_pages_reminders_costs_the_same_in_a_small_and_a_large_mailbox() {
    for reminders in [0, REMINDERS] {
        let (small_store, small_page) = inbox(1_000, reminders);
        let (large_store, large_page) = inbox(20_000, reminders);
        for statistics in STATISTICS {
            gather(statistics, [&small_store, &large_store]);
            let (small, small_found) = row_lookups(&small_store, &small_page);
            let (large, large_found) = row_lookups(&large_store, &large_page);
            assert_eq!(small_found, PAGE.min(reminders));
            assert_eq!(large_found, PAGE.min(reminders));
            eprintln!(
                "a page's reminders with {reminders} reminders, {statistics}: {small} steps \
                 at 1,000 conversations, {large} at 20,000"
            );
            assert!(
                large * 2 < small * 3,
                "with {reminders} reminders, {statistics}, looking up a page's reminders \
                 took {small} steps at 1,000 conversations and {large} at 20,000"
            );
        }
    }
}

#[test]
fn opening_the_reminders_view_costs_the_same_in_a_small_and_a_large_mailbox() {
    let reminders = MailboxSelection::Virtual(VirtualMailbox::Reminders);
    let open = |store: &LocalStore| {
        steps(store, || {
            store
                .list_selection_threads(&reminders, 0..PAGE)
                .expect("the Reminders view lists")
                .len()
        })
    };
    let (small_store, _) = inbox(1_000, REMINDERS);
    let (large_store, _) = inbox(20_000, REMINDERS);
    for statistics in STATISTICS {
        gather(statistics, [&small_store, &large_store]);
        let (small, small_listed) = open(&small_store);
        let (large, large_listed) = open(&large_store);
        assert_eq!(small_listed, PAGE);
        assert_eq!(large_listed, PAGE);
        eprintln!(
            "the Reminders view's first page, {statistics}: {small} steps at 1,000 \
             conversations, {large} at 20,000"
        );
        assert!(
            large * 2 < small * 3,
            "the Reminders view's first page, {statistics}, took {small} steps at 1,000 \
             conversations and {large} at 20,000"
        );
    }
}
