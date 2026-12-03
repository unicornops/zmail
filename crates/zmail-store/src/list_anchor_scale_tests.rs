//! What reading a deep page of the thread list again costs after a change
//! (#660). The list keeps the page on screen and reads it again after
//! every change: the open conversation marked read, a flag, an archive,
//! and every commit a sync makes. Each connection keeps anchors into the
//! list's order (`list_anchors`, #242) so that a page deep in a large
//! mailbox is found without walking the order index from the top; any
//! change used to drop them all, so the read after it walked from the top
//! again: 91 ms for the page at row 500,000 of a million conversations.
//!
//! These tests count SQLite VM steps, which do not depend on the machine
//! or on what else it is doing. Reading the page again after a change must
//! cost the same near the top of the list and near its end.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};

use zmail_core::{
    MailboxRole, MailboxSelection, MailboxSnapshot, ProtocolKind, ThreadFilter, VirtualMailbox,
};
use zmail_test_support::SyntheticMailboxSpec;

use crate::{LocalStore, selection_filter, thread_filter_clause};

/// The Inbox's size: the deep page is near its end.
const CONVERSATIONS: usize = 20_000;
/// Rows the list reads around what it shows (about 20 rows on screen and
/// 50 either side).
const PAGE: usize = 120;
/// A page near the top, but past the first anchor.
const NEAR_THE_TOP: usize = 100;
/// A page near the end.
const NEAR_THE_END: usize = 19_000;

/// A store whose Inbox holds [`CONVERSATIONS`] one-message conversations,
/// beside an empty Archive, and the account's, the Inbox's and the
/// Archive's ids.
fn inbox() -> (LocalStore, i64, i64, i64) {
    let store = LocalStore::open_ephemeral().expect("store should open");
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account should be created");
    let spec = SyntheticMailboxSpec {
        mailbox_count: 1,
        threads_per_mailbox: CONVERSATIONS,
        messages_per_thread: 1,
        average_body_bytes: 200,
    };
    let mut snapshot = spec.snapshot(7, 0);
    snapshot.mailboxes[0].name = "INBOX".to_owned();
    snapshot.mailboxes[0].role = Some("inbox".to_owned());
    snapshot.mailboxes.push(MailboxSnapshot {
        name: "Archive".to_owned(),
        role: Some("archive".to_owned()),
        ..Default::default()
    });
    store
        .replace_account_snapshot(account_id, &snapshot)
        .expect("the Inbox is written");
    let mailbox = |role| {
        store
            .mailbox_id_by_role(account_id, role)
            .expect("role lookup")
            .expect("the mailbox exists")
    };
    let (inbox, archive) = (mailbox("inbox"), mailbox("archive"));
    (store, account_id, inbox, archive)
}

/// Runs `read` and returns the SQLite virtual machine steps the store's
/// connections on this thread ran for it.
fn steps<T>(store: &LocalStore, read: impl FnOnce() -> T) -> (u64, T) {
    let counter = Arc::new(AtomicU64::new(0));
    let install = |counter: Option<Arc<AtomicU64>>| {
        // A thread keeps up to two connections to a store; both count.
        // They go back in the order they came, so the list's next read
        // takes the one it read on last, with its anchors.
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
        drop(second);
        drop(first);
    };
    install(Some(counter.clone()));
    let value = read();
    install(None);
    (counter.load(Ordering::Relaxed), value)
}

/// The ids of rows `start..start + PAGE` as the plain `LIMIT … OFFSET`
/// query lists them: what the page must be.
fn offset_page(
    store: &LocalStore,
    selection: &MailboxSelection,
    filter: ThreadFilter,
    start: usize,
) -> Vec<i64> {
    let (clause, mut values) = selection_filter(selection);
    let clause = format!("{clause}{}", thread_filter_clause(filter));
    let next = values.len() + 1;
    values.push((PAGE as i64).into());
    values.push((start as i64).into());
    // From another thread, so this thread's connections and their anchors
    // are left as they are.
    thread::scope(|scope| {
        scope
            .spawn(|| {
                let conn = store.connection().expect("connection");
                let mut statement = conn
                    .prepare(&format!(
                        r#"
                        SELECT threads.id
                        FROM threads
                        WHERE {clause}
                        ORDER BY threads.latest_message_at DESC, threads.id DESC
                        LIMIT ?{next} OFFSET ?{}
                        "#,
                        next + 1
                    ))
                    .expect("the reference query prepares");
                statement
                    .query_map(rusqlite::params_from_iter(values), |row| row.get(0))
                    .expect("the reference query runs")
                    .collect::<rusqlite::Result<Vec<i64>>>()
                    .expect("the reference rows read")
            })
            .join()
            .expect("the reference read finishes")
    })
}

fn page(
    store: &LocalStore,
    selection: &MailboxSelection,
    filter: ThreadFilter,
    start: usize,
) -> Vec<zmail_core::ThreadSummary> {
    store
        .list_filtered_threads(selection, filter, start..start + PAGE)
        .expect("the page lists")
}

/// A change the window or a sync makes while the list shows a page.
#[derive(Debug, Clone, Copy)]
enum Change {
    /// The open conversation, on the page, marked read (or unread) through
    /// the store, on the thread that reads the list: what the window does
    /// after the mark-read delay.
    MarkRead,
    /// A conversation on the page flagged.
    Flag,
    /// A conversation above the page archived: every row below it moves
    /// up one.
    ArchiveAbove,
    /// A sync commits on its own thread: new mail at the top of the Inbox,
    /// and fifty conversations re-sorted or arriving throughout it.
    SyncCommit,
}

/// Makes `change` while the list shows the page at `start`.
fn make(store: &LocalStore, change: Change, inbox: i64, archive: i64, shown: &[i64], start: usize) {
    let on_page = shown[PAGE / 2];
    match change {
        Change::MarkRead => {
            let unread = store
                .thread_state(on_page)
                .expect("the state reads")
                .expect("the conversation exists")
                .messages
                .iter()
                .any(|message| !message.is_read);
            store
                .set_thread_read(on_page, unread)
                .expect("the conversation is marked");
        }
        Change::Flag => store
            .set_thread_flagged(on_page, true)
            .expect("the conversation is flagged"),
        Change::ArchiveAbove => {
            let above = store
                .list_threads(inbox, start / 2..start / 2 + 1)
                .expect("the Inbox lists")[0]
                .id;
            store
                .move_thread(above, archive)
                .expect("the conversation is archived");
        }
        Change::SyncCommit => thread::scope(|scope| {
            scope
                .spawn(|| {
                    let mut conn = store.connection().expect("connection");
                    let transaction = conn.transaction().expect("the commit begins");
                    let message: i64 = transaction
                        .query_row("SELECT MIN(id) FROM messages", [], |row| row.get(0))
                        .expect("a message exists");
                    for index in 0..50_i64 {
                        // New mail, then dates spread over the two years
                        // the synthetic mailbox covers.
                        let at = if index < 5 {
                            format!("2027-01-0{}T09:00:00Z", index + 1)
                        } else {
                            format!(
                                "{}-{:02}-{:02}T12:00:00Z",
                                2024 + index % 3,
                                1 + index % 12,
                                1 + index % 28
                            )
                        };
                        transaction
                            .execute(
                                r#"
                                INSERT INTO threads (
                                    mailbox_id, subject, participants, preview,
                                    message_count, unread_count, latest_message_at,
                                    latest_message_id
                                )
                                VALUES (?1, 'synced', 'Kai Santos', 'synced', 1, 1, ?2, ?3)
                                "#,
                                rusqlite::params![inbox, at, message],
                            )
                            .expect("the conversation is written");
                    }
                    transaction.commit().expect("the commit lands");
                })
                .join()
                .expect("the sync thread finishes");
        }),
    }
}

/// Shows the page at `start`, makes `change`, then reads the page again
/// as the window does after a change. Returns the steps of that read; the
/// page read must be the rows the `OFFSET` query lists.
fn read_again_after(
    store: &LocalStore,
    selection: &MailboxSelection,
    change: Change,
    (inbox, archive): (i64, i64),
    start: usize,
) -> u64 {
    let filter = ThreadFilter::All;
    // The list shows the page: this read finds the anchors it needs.
    let shown = page(store, selection, filter, start)
        .into_iter()
        .map(|row| row.id)
        .collect::<Vec<_>>();
    assert_eq!(shown, offset_page(store, selection, filter, start));
    make(store, change, inbox, archive, &shown, start);
    let (steps, rows) = steps(store, || page(store, selection, filter, start));
    let rows = rows.into_iter().map(|row| row.id).collect::<Vec<_>>();
    assert_eq!(
        rows,
        offset_page(store, selection, filter, start),
        "{change:?}: the page read again at row {start} is the rows the list has there"
    );
    steps
}

/// Reading the page on screen again after a change costs the same deep in
/// the list as near its top: the read finds its place from the anchors it
/// had, instead of walking the order index from the top.
///
/// Then the same again with the query planner's statistics (#650).
#[test]
fn reading_a_page_again_after_a_change_does_not_grow_with_its_row() {
    let (store, _, inbox, archive) = inbox();
    let selections = [
        MailboxSelection::Mailbox {
            account_id: 0,
            mailbox_id: inbox,
        },
        MailboxSelection::Virtual(VirtualMailbox::Unified(MailboxRole::Inbox)),
    ];
    let mut failures = Vec::new();
    for statistics in ["without statistics", "with statistics"] {
        if statistics == "with statistics" {
            store.optimize().expect("the statistics are gathered");
        }
        for selection in selections {
            for change in [
                Change::MarkRead,
                Change::Flag,
                Change::ArchiveAbove,
                Change::SyncCommit,
            ] {
                let near_the_top =
                    read_again_after(&store, &selection, change, (inbox, archive), NEAR_THE_TOP);
                let near_the_end =
                    read_again_after(&store, &selection, change, (inbox, archive), NEAR_THE_END);
                println!(
                    "{selection:?}, {change:?}, {statistics}: {near_the_top} VM steps at row \
                     {NEAR_THE_TOP}, {near_the_end} at row {NEAR_THE_END}"
                );
                if near_the_end > near_the_top * 3 / 2 {
                    failures.push(format!(
                        "{selection:?}, {change:?}, {statistics}: {near_the_top} VM steps at \
                         row {NEAR_THE_TOP}, {near_the_end} at row {NEAR_THE_END}"
                    ));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "reading the page again grew with its row:\n{}",
        failures.join("\n")
    );
}

/// The same with a filter on: marking a conversation read takes it out of
/// the Unread filter's list, which moves every row below it up one. Then
/// the same again with the query planner's statistics (#650).
#[test]
fn reading_an_unread_page_again_after_mark_read_does_not_grow_with_its_row() {
    let (store, _, inbox, _) = inbox();
    let selection = MailboxSelection::Mailbox {
        account_id: 0,
        mailbox_id: inbox,
    };
    unread_page_again_after_mark_read(&store, &selection, "without statistics");
    store.optimize().expect("the statistics are gathered");
    unread_page_again_after_mark_read(&store, &selection, "with statistics");
}

/// Marks a conversation above the Unread page near the top, then one
/// near the end, read, and fails unless reading each page again costs
/// the same.
fn unread_page_again_after_mark_read(
    store: &LocalStore,
    selection: &MailboxSelection,
    statistics: &str,
) {
    let filter = ThreadFilter::Unread;
    let total = store
        .filtered_counts(selection, filter)
        .expect("counts")
        .total_threads;
    let deep = total - PAGE - 10;
    let mut costs = Vec::new();
    for start in [NEAR_THE_TOP, deep] {
        let shown = page(store, selection, filter, start);
        // A conversation above the page, so the page moves up one.
        let above = page(store, selection, filter, start / 2)[0].id;
        assert!(!shown.iter().any(|row| row.id == above));
        store
            .set_thread_read(above, true)
            .expect("the conversation is marked read");
        let (cost, rows) = steps(store, || page(store, selection, filter, start));
        assert_eq!(
            rows.into_iter().map(|row| row.id).collect::<Vec<_>>(),
            offset_page(store, selection, filter, start),
            "the Unread page at row {start} moved up one, {statistics}"
        );
        costs.push(cost);
    }
    println!(
        "Unread filter, {statistics}: {} VM steps at row {NEAR_THE_TOP}, {} at row {deep}",
        costs[0], costs[1]
    );
    assert!(
        costs[1] <= costs[0] * 3 / 2,
        "reading the Unread page again grew with its row, {statistics}: {} VM steps at row \
         {NEAR_THE_TOP}, {} at row {deep}",
        costs[0],
        costs[1]
    );
}
