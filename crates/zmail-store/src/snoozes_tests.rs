//! Snoozing, waking and unsnoozing conversations (#138).

use zmail_core::{
    AccountSyncSnapshot, MailboxSnapshot, MessageSnapshot, ProtocolKind, ThreadSnapshot,
};

use crate::{LocalStore, WokenSnooze};

const TOMORROW: &str = "2026-12-03T08:00:00Z";
const BEFORE: &str = "2026-12-03T07:59:59Z";
const NEXT_WEEK: &str = "2026-12-07T08:00:00Z";

/// One account's mail as a snapshot: `inbox` and `snoozed` hold the
/// conversations named, each of two messages `<name>-1` (read) and
/// `<name>-2` (unread unless `read`).
fn snapshot(
    inbox: &[&str],
    snoozed: &[&str],
    with_snoozed: bool,
    read: bool,
) -> AccountSyncSnapshot {
    let message = |remote_id: String, is_read: bool, at: &str| MessageSnapshot {
        remote_id,
        identity_email: "ops1@zmail.dev".to_owned(),
        sender: "Kai Santos <kai@example.com>".to_owned(),
        recipients: "ops1@zmail.dev".to_owned(),
        subject: "Report".to_owned(),
        body_preview: "Numbers attached".to_owned(),
        reply_to: None,
        body_text: None,
        sanitized_html: None,
        raw_html: None,
        has_remote_content: false,
        is_read,
        is_flagged: false,
        received_at: at.to_owned(),
        attachments: Vec::new(),
        headers: Default::default(),
    };
    let thread = |name: &&str| ThreadSnapshot {
        remote_thread_id: format!("thread-{name}"),
        subject: format!("Report {name}"),
        participants: "Kai Santos".to_owned(),
        preview: "Numbers attached".to_owned(),
        unread_count: usize::from(!read),
        latest_message_at: "2026-02-01T10:00:00Z".to_owned(),
        messages: vec![
            message(format!("{name}-1"), true, "2026-02-01T09:00:00Z"),
            message(format!("{name}-2"), read, "2026-02-01T10:00:00Z"),
        ],
        is_flagged: false,
        has_attachments: false,
    };
    let mailbox = |name: &str, threads: &[&str]| MailboxSnapshot {
        name: name.to_owned(),
        role: Some(name.to_lowercase()),
        threads: threads.iter().map(thread).collect(),
        ..MailboxSnapshot::default()
    };
    let mut mailboxes = vec![mailbox("Inbox", inbox), mailbox("Archive", &[])];
    if with_snoozed {
        mailboxes.push(mailbox("Snoozed", snoozed));
    }
    AccountSyncSnapshot {
        checkpoint: "test".to_owned(),
        detail: "test".to_owned(),
        identities: None,
        mailboxes,
    }
}

struct Fixture {
    store: LocalStore,
    account_id: i64,
}

impl Fixture {
    fn new(with_snoozed: bool) -> Self {
        let store = LocalStore::open_ephemeral().expect("store should open");
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        store
            .replace_account_snapshot(account_id, &snapshot(&["a", "b"], &[], with_snoozed, true))
            .expect("snapshot applies");
        Self { store, account_id }
    }

    fn mailbox(&self, role: &str) -> i64 {
        self.store
            .mailbox_id_by_role(self.account_id, role)
            .expect("lookup")
            .unwrap_or_else(|| panic!("{role} exists"))
    }

    /// The conversation named `name` (`thread-<name>`), wherever it is.
    fn thread(&self, name: &str) -> i64 {
        ["inbox", "snoozed", "archive"]
            .into_iter()
            .filter_map(|role| {
                self.store
                    .mailbox_id_by_role(self.account_id, role)
                    .expect("lookup")
            })
            .flat_map(|mailbox| self.store.list_threads(mailbox, 0..100).expect("threads"))
            .find(|thread| thread.subject == format!("Report {name}"))
            .unwrap_or_else(|| panic!("{name} is stored"))
            .id
    }

    fn place(&self, thread_id: i64) -> String {
        let state = self
            .store
            .thread_state(thread_id)
            .expect("state loads")
            .expect("thread exists");
        let unread = state
            .messages
            .iter()
            .map(|message| if message.is_read { 'r' } else { 'u' })
            .collect::<String>();
        format!("{} {unread}", state.mailbox_name)
    }

    fn ops(&self) -> Vec<String> {
        self.store
            .list_pending_ops(self.account_id)
            .expect("ops load")
            .into_iter()
            .map(|op| {
                format!(
                    "{:?} {} {}{}",
                    op.kind,
                    op.remote_id,
                    op.source_mailbox,
                    op.target_mailbox
                        .map(|target| format!(" -> {target}"))
                        .unwrap_or_default()
                )
            })
            .collect()
    }

    /// What a sync does after the write-back: the queue is drained and
    /// the server's mail, as given, replaces the mirror.
    fn synced(&self, inbox: &[&str], snoozed: &[&str], read: bool) {
        for op in self.store.list_pending_ops(self.account_id).expect("ops") {
            self.store.complete_pending_op(op.id).expect("completes");
        }
        self.store
            .replace_account_snapshot(self.account_id, &snapshot(inbox, snoozed, true, read))
            .expect("snapshot applies");
    }

    fn snooze(&self, thread_id: i64, wake_at: &str) -> anyhow::Result<()> {
        self.store
            .thread_batch(|batch| batch.snooze_thread(thread_id, wake_at))?
    }
}

#[test]
fn snoozing_moves_the_conversation_to_the_snoozed_folder_and_records_its_time() {
    let fixture = Fixture::new(true);
    let a = fixture.thread("a");

    fixture.snooze(a, TOMORROW).expect("snoozes");

    assert_eq!(fixture.place(a), "Snoozed rr");
    assert_eq!(
        fixture.ops(),
        ["Move a-1 Inbox -> Snoozed", "Move a-2 Inbox -> Snoozed"]
    );
    assert_eq!(
        fixture
            .store
            .snooze_wake_times(&[a, fixture.thread("b")])
            .expect("times"),
        [(a, TOMORROW.to_owned())].into_iter().collect()
    );
    assert_eq!(
        fixture.store.next_snooze_wake().expect("next").as_deref(),
        Some(TOMORROW)
    );

    // Snoozing it again only changes the time.
    fixture.snooze(a, NEXT_WEEK).expect("snoozes again");
    assert_eq!(fixture.place(a), "Snoozed rr");
    assert_eq!(fixture.ops().len(), 2);
    assert_eq!(
        fixture.store.snooze_wake_times(&[a]).expect("times")[&a],
        NEXT_WEEK
    );
}

#[test]
fn an_account_without_a_snoozed_folder_cannot_snooze() {
    let fixture = Fixture::new(false);
    let a = fixture.thread("a");

    let error = fixture.snooze(a, TOMORROW).expect_err("no folder");

    assert_eq!(error.to_string(), "This account has no Snoozed folder.");
    assert_eq!(fixture.place(a), "Inbox rr");
    assert!(fixture.ops().is_empty());
    assert!(fixture.store.next_snooze_wake().expect("next").is_none());
}

#[test]
fn nothing_wakes_before_its_time() {
    let fixture = Fixture::new(true);
    let a = fixture.thread("a");
    fixture.snooze(a, TOMORROW).expect("snoozes");

    assert!(
        fixture
            .store
            .wake_due_snoozes(BEFORE, None)
            .expect("wakes")
            .is_empty()
    );
    assert_eq!(fixture.place(a), "Snoozed rr");
}

#[test]
fn waking_after_the_move_synced_marks_the_newest_message_unread_then_moves_it_back() {
    let fixture = Fixture::new(true);
    let a = fixture.thread("a");
    fixture.snooze(a, TOMORROW).expect("snoozes");
    // The server moved it; IMAP gave the messages new uids, which the
    // snapshot carries as the same names here.
    fixture.synced(&["b"], &["a"], true);
    let a = fixture.thread("a");
    assert_eq!(fixture.place(a), "Snoozed rr");
    assert_eq!(
        fixture.store.snooze_wake_times(&[a]).expect("times").len(),
        1,
        "the snooze survives the sync"
    );

    let woken = fixture
        .store
        .wake_due_snoozes(TOMORROW, None)
        .expect("wakes");

    assert_eq!(
        woken,
        [WokenSnooze {
            account_id: fixture.account_id,
            thread_id: a
        }]
    );
    assert_eq!(fixture.place(a), "Inbox ru");
    assert_eq!(
        fixture.ops(),
        [
            "MarkUnread a-2 Snoozed",
            "Move a-1 Snoozed -> Inbox",
            "Move a-2 Snoozed -> Inbox"
        ],
        "the read change is addressed where the server has the message, before the move"
    );
    assert!(fixture.store.next_snooze_wake().expect("next").is_none());
    assert!(
        fixture
            .store
            .wake_due_snoozes(NEXT_WEEK, None)
            .expect("wakes again")
            .is_empty()
    );
}

#[test]
fn waking_before_the_move_synced_leaves_only_the_read_change() {
    let fixture = Fixture::new(true);
    let a = fixture.thread("a");
    fixture.snooze(a, TOMORROW).expect("snoozes");

    fixture
        .store
        .wake_due_snoozes(TOMORROW, None)
        .expect("wakes");

    assert_eq!(fixture.place(a), "Inbox ru");
    assert_eq!(fixture.ops(), ["MarkUnread a-2 Inbox"]);
}

#[test]
fn a_conversation_moved_out_of_the_snoozed_folder_is_left_where_it_is() {
    let fixture = Fixture::new(true);
    let a = fixture.thread("a");
    fixture.snooze(a, TOMORROW).expect("snoozes");
    fixture.synced(&["b"], &["a"], true);
    let a = fixture.thread("a");
    fixture
        .store
        .move_thread(a, fixture.mailbox("archive"))
        .expect("moves");
    assert!(
        fixture
            .store
            .snooze_wake_times(&[a])
            .expect("times")
            .is_empty(),
        "outside the Snoozed folder it shows no wake time"
    );

    let woken = fixture
        .store
        .wake_due_snoozes(TOMORROW, None)
        .expect("wakes");

    assert!(woken.is_empty());
    assert_eq!(fixture.place(a), "Archive rr");
    assert!(fixture.store.next_snooze_wake().expect("next").is_none());
}

#[test]
fn a_conversation_snoozed_elsewhere_has_no_time_here_and_never_wakes_here() {
    let fixture = Fixture::new(true);
    // Another device moved it to the Snoozed folder.
    fixture.synced(&["b"], &["a"], true);
    let a = fixture.thread("a");

    assert!(
        fixture
            .store
            .snooze_wake_times(&[a])
            .expect("times")
            .is_empty()
    );
    assert!(
        fixture
            .store
            .wake_due_snoozes("9999-01-01T00:00:00Z", None)
            .expect("wakes")
            .is_empty()
    );
    assert_eq!(fixture.place(a), "Snoozed rr");
}

#[test]
fn unsnoozing_puts_it_back_in_the_inbox_as_it_is() {
    let fixture = Fixture::new(true);
    let a = fixture.thread("a");
    fixture.snooze(a, TOMORROW).expect("snoozes");
    fixture.synced(&["b"], &["a"], true);
    let a = fixture.thread("a");

    fixture
        .store
        .thread_batch(|batch| batch.unsnooze_thread(a))
        .expect("batch")
        .expect("unsnoozes");

    assert_eq!(fixture.place(a), "Inbox rr");
    assert_eq!(
        fixture.ops(),
        ["Move a-1 Snoozed -> Inbox", "Move a-2 Snoozed -> Inbox"]
    );
    assert!(fixture.store.next_snooze_wake().expect("next").is_none());

    // One snoozed on another device is unsnoozed the same way.
    fixture.synced(&["a"], &["b"], true);
    let b = fixture.thread("b");
    fixture
        .store
        .thread_batch(|batch| batch.unsnooze_thread(b))
        .expect("batch")
        .expect("unsnoozes");
    assert_eq!(fixture.place(b), "Inbox rr");
}

#[test]
fn restoring_a_snooze_puts_back_the_place_and_the_time() {
    let fixture = Fixture::new(true);
    let a = fixture.thread("a");
    let inbox = fixture.mailbox("inbox");
    let snoozed = fixture.mailbox("snoozed");
    fixture.snooze(a, TOMORROW).expect("snoozes");

    fixture
        .store
        .thread_batch(|batch| {
            assert_eq!(
                batch.snooze_wake_time(a).expect("time").as_deref(),
                Some(TOMORROW)
            );
            batch.restore_snooze(a, inbox, None)
        })
        .expect("batch")
        .expect("restores");
    assert_eq!(fixture.place(a), "Inbox rr");
    assert!(fixture.ops().is_empty(), "the queued move is cancelled");
    assert!(fixture.store.next_snooze_wake().expect("next").is_none());

    fixture
        .store
        .thread_batch(|batch| batch.restore_snooze(a, snoozed, Some(NEXT_WEEK)))
        .expect("batch")
        .expect("restores");
    assert_eq!(fixture.place(a), "Snoozed rr");
    assert_eq!(
        fixture.store.next_snooze_wake().expect("next").as_deref(),
        Some(NEXT_WEEK)
    );
}

#[test]
fn waking_one_account_leaves_the_others() {
    let fixture = Fixture::new(true);
    let a = fixture.thread("a");
    fixture.snooze(a, TOMORROW).expect("snoozes");

    let other = fixture.account_id + 1;
    assert!(
        fixture
            .store
            .wake_due_snoozes(TOMORROW, Some(other))
            .expect("wakes")
            .is_empty()
    );
    assert_eq!(fixture.place(a), "Snoozed rr");
    assert_eq!(
        fixture
            .store
            .wake_due_snoozes(TOMORROW, Some(fixture.account_id))
            .expect("wakes")
            .len(),
        1
    );
}

#[test]
fn removing_the_account_forgets_its_snoozes() {
    let fixture = Fixture::new(true);
    let a = fixture.thread("a");
    fixture.snooze(a, TOMORROW).expect("snoozes");

    fixture
        .store
        .delete_account(fixture.account_id)
        .expect("deletes");

    assert!(fixture.store.next_snooze_wake().expect("next").is_none());
}
