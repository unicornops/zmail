//! What the Flagged view costs (#633). The sidebar shows Flagged's unread
//! conversations, so the workspace counts the view after every change
//! (mark read, flag, archive) and every periodic refresh. The count lists
//! each flagged conversation once, preferring its Inbox copy, and it used
//! to number every flagged conversation's copies (`ROW_NUMBER()`) to do
//! so: about 97 SQLite VM steps for each flagged conversation in the
//! store, which at a million conversations (51,000 of them flagged) was
//! 106 ms of the 110 ms refresh after a change.
//!
//! These tests count VM steps, which do not depend on the machine or on
//! what else it is doing.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use zmail_core::{
    AccountSyncSnapshot, MailboxSelection, MailboxSnapshot, MessageSnapshot, ProtocolKind,
    ThreadCounts, ThreadFilter, ThreadSnapshot, VirtualMailbox,
};
use zmail_test_support::SyntheticMailboxSpec;

use crate::LocalStore;

const FLAGGED: MailboxSelection = MailboxSelection::Virtual(VirtualMailbox::Flagged);

/// What the Flagged view lists, as it was defined before #633: each
/// flagged conversation outside Trash and Junk, once per account,
/// numbering its copies and keeping the first (the Inbox copy, then the
/// oldest). The tests compare the store's answers with it.
const REFERENCE_FLAGGED: &str = r#"
    SELECT thread_id FROM (
        SELECT
            flagged.id AS thread_id,
            ROW_NUMBER() OVER (
                PARTITION BY
                    flagged_mailbox.account_id,
                    COALESCE(NULLIF(flagged.remote_thread_id, ''), 'local:' || flagged.id)
                ORDER BY
                    CASE lower(flagged_mailbox.role) WHEN 'inbox' THEN 0 ELSE 1 END,
                    flagged.id
            ) AS copy
        FROM threads AS flagged
        JOIN mailboxes AS flagged_mailbox ON flagged_mailbox.id = flagged.mailbox_id
        WHERE flagged.is_flagged = 1
          AND COALESCE(lower(flagged_mailbox.role), '') NOT IN ('trash', 'junk')
    )
    WHERE copy = 1
"#;

/// A store whose Inbox holds `conversations` one-message conversations.
/// With `flagged`, exactly that many of them are flagged, spread evenly
/// through the Inbox; without, the synthetic mailbox's one in twenty.
fn inbox(conversations: usize, flagged: Option<usize>) -> LocalStore {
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
    if let Some(flagged) = flagged {
        let every = conversations / flagged.max(1);
        for (index, thread) in inbox.threads.iter_mut().enumerate() {
            let flag = flagged > 0 && index % every == 0 && index / every < flagged;
            thread.is_flagged = flag;
            for message in &mut thread.messages {
                message.is_flagged = flag;
            }
        }
    }
    store
        .replace_account_snapshot(account_id, &snapshot)
        .expect("the Inbox is written");
    store
}

/// Runs `read` and returns the SQLite virtual machine steps the store's
/// connections on this thread ran for it.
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

/// The steps of counting Flagged, as every refresh does, and the counts.
fn flagged_count(store: &LocalStore) -> (u64, ThreadCounts) {
    steps(store, || {
        store
            .selection_counts(&FLAGGED)
            .expect("the Flagged view counts")
    })
}

/// The conversations [`REFERENCE_FLAGGED`] lists, in id order, and how
/// many of them are unread.
fn reference(store: &LocalStore) -> (Vec<i64>, usize) {
    let conn = store.connection().expect("connection");
    let mut statement = conn
        .prepare(&format!(
            "SELECT threads.id, threads.unread_count > 0 FROM threads \
             WHERE threads.id IN ({REFERENCE_FLAGGED}) ORDER BY threads.id"
        ))
        .expect("the reference query prepares");
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?))
        })
        .expect("the reference query runs")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("the reference rows read");
    let unread = rows.iter().filter(|(_, unread)| *unread).count();
    (rows.into_iter().map(|(id, _)| id).collect(), unread)
}

/// Each test measures its stores without the query planner's statistics,
/// as every store was before #650, then with them.
const STATISTICS: [&str; 2] = ["without statistics", "with statistics"];

/// Gathers the planner's statistics on `stores` when `statistics` says
/// so.
fn gather(statistics: &str, stores: &[&LocalStore]) {
    if statistics == STATISTICS[1] {
        for store in stores {
            store.optimize().expect("the statistics are gathered");
        }
    }
}

/// With the same number of flagged conversations, counting Flagged costs
/// the same in an Inbox of 1,000 conversations and one of 20,000: the
/// count reads the flagged conversations, not the mailbox.
#[test]
fn counting_flagged_costs_the_same_in_a_small_and_a_large_mailbox() {
    for flagged in [0, 100] {
        let small_store = inbox(1_000, Some(flagged));
        let large_store = inbox(20_000, Some(flagged));
        for statistics in STATISTICS {
            gather(statistics, &[&small_store, &large_store]);
            let (small, small_counts) = flagged_count(&small_store);
            let (large, large_counts) = flagged_count(&large_store);
            assert_eq!(small_counts.total_threads, flagged);
            assert_eq!(large_counts.total_threads, flagged);
            eprintln!(
                "the Flagged count with {flagged} flagged, {statistics}: {small} steps at \
                 1,000 conversations, {large} at 20,000"
            );
            assert!(
                large * 2 < small * 3 + 100,
                "with {flagged} flagged, {statistics}, counting Flagged took {small} steps \
                 at 1,000 conversations and {large} at 20,000"
            );
        }
    }
}

/// Counting Flagged takes a few VM steps per flagged conversation, not a
/// hundred: in the synthetic mailboxes, where one conversation in twenty
/// is flagged, at most 40 a flagged conversation, at 1,000 and at 20,000
/// conversations. Numbering the copies took 97.
#[test]
fn counting_flagged_takes_a_few_steps_per_flagged_conversation() {
    for conversations in [1_000, 20_000] {
        let store = inbox(conversations, None);
        let (ids, unread) = reference(&store);
        for statistics in STATISTICS {
            gather(statistics, &[&store]);
            let (steps, counts) = flagged_count(&store);
            assert_eq!(
                counts,
                ThreadCounts {
                    total_threads: ids.len(),
                    unread_threads: unread,
                },
                "the count is the reference's"
            );
            let per_flagged = steps / ids.len() as u64;
            eprintln!(
                "the Flagged count at {conversations} conversations ({} flagged), \
                 {statistics}: {steps} steps, {per_flagged} a flagged conversation",
                ids.len()
            );
            assert!(
                steps < 200 + 40 * ids.len() as u64,
                "at {conversations} conversations, {statistics}, counting Flagged's {} \
                 conversations took {steps} steps ({per_flagged} each)",
                ids.len()
            );
        }
    }
}

/// Whether Flagged lists the open conversation, which every refresh asks
/// while the Flagged view is shown, costs the same however many flagged
/// conversations there are: it looks at that conversation's own copies.
#[test]
fn whether_flagged_lists_a_conversation_costs_the_same_in_a_small_and_a_large_mailbox() {
    let stores = [inbox(1_000, None), inbox(20_000, None)];
    for statistics in STATISTICS {
        gather(statistics, &[&stores[0], &stores[1]]);
        let mut costs = Vec::new();
        for store in &stores {
            let (ids, _) = reference(store);
            let listed = ids[ids.len() / 2];
            let (cost, contains) = steps(store, || {
                store
                    .selection_contains(&FLAGGED, listed)
                    .expect("the lookup works")
            });
            assert!(contains, "Flagged lists a flagged conversation");
            costs.push(cost);
        }
        let [small, large] = costs[..] else {
            unreachable!("two sizes")
        };
        eprintln!(
            "whether Flagged lists a conversation, {statistics}: {small} steps at 1,000, \
             {large} at 20,000"
        );
        assert!(
            large * 2 < small * 3 && large < 1_000,
            "whether Flagged lists a conversation, {statistics}, took {small} steps at 1,000 \
             conversations and {large} at 20,000"
        );
    }
}

/// A small pseudo-random sequence, so the mailbox below is the same on
/// every run.
struct Sequence(u64);

impl Sequence {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound
    }
}

/// A conversation's copy in one mailbox.
fn copy(
    remote_thread_id: &str,
    mailbox: &str,
    minute: usize,
    flagged: bool,
    unread: bool,
) -> ThreadSnapshot {
    let at = format!(
        "2026-03-{:02}T{:02}:{:02}:00Z",
        1 + minute / 1_440,
        minute / 60 % 24,
        minute % 60
    );
    ThreadSnapshot {
        remote_thread_id: remote_thread_id.to_owned(),
        subject: remote_thread_id.to_owned(),
        participants: "Kai Santos".to_owned(),
        preview: remote_thread_id.to_owned(),
        is_flagged: flagged,
        has_attachments: false,
        unread_count: usize::from(unread),
        latest_message_at: at.clone(),
        messages: vec![MessageSnapshot {
            remote_id: format!("{remote_thread_id}-{mailbox}"),
            identity_email: "phase2@localhost".to_owned(),
            sender: "Kai Santos".to_owned(),
            reply_to: None,
            recipients: "phase2@localhost".to_owned(),
            subject: remote_thread_id.to_owned(),
            body_preview: remote_thread_id.to_owned(),
            body_text: None,
            sanitized_html: None,
            raw_html: None,
            has_remote_content: false,
            is_read: !unread,
            is_flagged: flagged,
            received_at: at,
            attachments: Vec::new(),
            headers: Default::default(),
        }],
    }
}

/// Three accounts whose conversations have copies in several folders
/// (Gmail's labels and All Mail), Trash and Junk among them, some flagged
/// in one folder and not another, some unread in one copy only, the same
/// remote thread ids in different accounts, and a few conversations with
/// no remote thread id.
fn mailbox_with_copies() -> LocalStore {
    let store = LocalStore::open_ephemeral().expect("store should open");
    let mut sequence = Sequence(633);
    let folders = [
        ("INBOX", Some("inbox")),
        ("All Mail", Some("archive")),
        ("Work", None),
        ("Receipts", None),
        ("Trash", Some("trash")),
        ("Spam", Some("junk")),
    ];
    for _ in 0..3 {
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        let mut mailboxes = folders
            .iter()
            .map(|(name, role)| MailboxSnapshot {
                name: (*name).to_owned(),
                role: role.map(str::to_owned),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        for conversation in 0..150 {
            let remote_thread_id = format!("conversation-{conversation}");
            let minute = sequence.below(40_000) as usize;
            for mailbox in &mut mailboxes {
                if sequence.below(3) == 0 {
                    let flagged = sequence.below(3) == 0;
                    let unread = sequence.below(2) == 0;
                    let name = mailbox.name.clone();
                    mailbox
                        .threads
                        .push(copy(&remote_thread_id, &name, minute, flagged, unread));
                }
            }
        }
        store
            .replace_account_snapshot(
                account_id,
                &AccountSyncSnapshot {
                    checkpoint: "test".to_owned(),
                    detail: "test".to_owned(),
                    identities: None,
                    mailboxes,
                },
            )
            .expect("the mail is written");
    }
    // Conversations with no remote thread id are each their own.
    store
        .connection()
        .expect("connection")
        .execute_batch(
            "UPDATE threads SET remote_thread_id = '' \
             WHERE remote_thread_id IN ('conversation-3', 'conversation-4')",
        )
        .expect("the remote ids are cleared");
    store
}

/// The Flagged view lists, counts and says it lists exactly what the
/// reference does, in a mailbox with copies of every kind.
#[test]
fn flagged_lists_each_conversation_once_as_numbering_its_copies_does() {
    let store = mailbox_with_copies();
    flagged_lists_what_the_reference_does(&store);
    store.optimize().expect("the statistics are gathered");
    flagged_lists_what_the_reference_does(&store);
}

/// Fails unless the Flagged view lists, counts and says it lists exactly
/// what [`REFERENCE_FLAGGED`] does in `store`.
fn flagged_lists_what_the_reference_does(store: &LocalStore) {
    let (expected, unread) = reference(store);
    assert!(
        expected.len() > 100,
        "the mailbox has flagged conversations: {}",
        expected.len()
    );

    let mut listed = store
        .list_selection_threads(&FLAGGED, 0..10_000)
        .expect("Flagged lists")
        .into_iter()
        .map(|row| row.id)
        .collect::<Vec<_>>();
    listed.sort_unstable();
    assert_eq!(
        listed, expected,
        "Flagged lists the reference's conversations"
    );
    assert_eq!(
        store.selection_counts(&FLAGGED).expect("Flagged counts"),
        ThreadCounts {
            total_threads: expected.len(),
            unread_threads: unread,
        }
    );
    assert_eq!(
        store
            .filtered_counts(&FLAGGED, ThreadFilter::Unread)
            .expect("Flagged counts its unread"),
        ThreadCounts {
            total_threads: unread,
            unread_threads: unread,
        }
    );

    let every_thread = store
        .connection()
        .expect("connection")
        .prepare("SELECT id FROM threads ORDER BY id")
        .expect("prepares")
        .query_map([], |row| row.get::<_, i64>(0))
        .expect("runs")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("reads");
    for thread_id in every_thread {
        assert_eq!(
            store
                .selection_contains(&FLAGGED, thread_id)
                .expect("the lookup works"),
            expected.binary_search(&thread_id).is_ok(),
            "whether Flagged lists thread {thread_id}"
        );
    }
}
