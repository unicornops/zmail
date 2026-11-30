//! Follow-up reminders: setting, cancelling, a reply that cancels one,
//! and what happens when one comes due (#138).

use zmail_core::{
    AccountSyncSnapshot, MailboxSelection, MailboxSnapshot, MessageSnapshot, ProtocolKind,
    ThreadSnapshot, VirtualMailbox, follow_up::FollowUpState,
};

use crate::{FiredReminder, LocalStore};

/// When the user sets the reminder.
const SET_AT: &str = "2025-12-01T09:00:00Z";
/// When it comes due.
const DUE: &str = "2025-12-03T08:00:00Z";
const BEFORE_DUE: &str = "2025-12-03T07:59:59Z";

const ME: &str = "Operations Desk <ops1@zmail.dev>";
const MY_ALIAS: &str = "alerts1@zmail.dev";
const KAI: &str = "Kai Santos <kai@example.com>";

/// One message of a conversation: who sent it, when, and whether it is
/// read.
#[derive(Clone, Copy)]
struct Message {
    from: &'static str,
    at: &'static str,
    read: bool,
}

const fn message(from: &'static str, at: &'static str) -> Message {
    Message {
        from,
        at,
        read: true,
    }
}

/// A conversation `thread-<name>` in a folder.
#[derive(Clone)]
struct Conversation {
    name: &'static str,
    folder: &'static str,
    messages: Vec<Message>,
}

fn conversation(name: &'static str, folder: &'static str, messages: &[Message]) -> Conversation {
    Conversation {
        name,
        folder,
        messages: messages.to_vec(),
    }
}

/// Kai wrote on 30 November; the user answered on 1 December, and the
/// Sent copy of the answer is a conversation of its own in Sent.
fn answered(folder: &'static str) -> Vec<Conversation> {
    vec![
        conversation("a", folder, &[message(KAI, "2025-11-30T10:00:00Z")]),
        conversation("a", "Sent", &[message(ME, "2025-12-01T08:55:00Z")]),
    ]
}

fn snapshot(conversations: &[Conversation]) -> AccountSyncSnapshot {
    let mailboxes = ["Inbox", "Archive", "Sent", "Trash"]
        .into_iter()
        .map(|folder| MailboxSnapshot {
            name: folder.to_owned(),
            role: Some(folder.to_lowercase()),
            threads: conversations
                .iter()
                .filter(|conversation| conversation.folder == folder)
                .map(|conversation| thread(folder, conversation))
                .collect(),
            ..MailboxSnapshot::default()
        })
        .collect();
    AccountSyncSnapshot {
        checkpoint: "test".to_owned(),
        detail: "test".to_owned(),
        identities: None,
        mailboxes,
    }
}

fn thread(folder: &str, conversation: &Conversation) -> ThreadSnapshot {
    let messages = conversation
        .messages
        .iter()
        .enumerate()
        .map(|(index, message)| MessageSnapshot {
            remote_id: format!("{folder}-{}-{}", conversation.name, index + 1),
            identity_email: "ops1@zmail.dev".to_owned(),
            sender: message.from.to_owned(),
            recipients: "ops1@zmail.dev".to_owned(),
            subject: "Report".to_owned(),
            body_preview: "Numbers attached".to_owned(),
            reply_to: None,
            body_text: None,
            sanitized_html: None,
            raw_html: None,
            has_remote_content: false,
            is_read: message.read,
            is_flagged: false,
            received_at: message.at.to_owned(),
            attachments: Vec::new(),
            headers: Default::default(),
        })
        .collect::<Vec<_>>();
    ThreadSnapshot {
        remote_thread_id: format!("thread-{}", conversation.name),
        subject: format!("Report {}", conversation.name),
        participants: "Kai Santos".to_owned(),
        preview: "Numbers attached".to_owned(),
        unread_count: conversation
            .messages
            .iter()
            .filter(|message| !message.read)
            .count(),
        latest_message_at: conversation
            .messages
            .last()
            .map(|message| message.at.to_owned())
            .unwrap_or_default(),
        messages,
        is_flagged: false,
        has_attachments: false,
    }
}

struct Fixture {
    store: LocalStore,
    account_id: i64,
}

impl Fixture {
    fn new(conversations: &[Conversation]) -> Self {
        let store = LocalStore::open_ephemeral().expect("store should open");
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        store
            .replace_account_snapshot(account_id, &snapshot(conversations))
            .expect("snapshot applies");
        Self { store, account_id }
    }

    /// The copy of `thread-<name>` in `folder`.
    fn thread(&self, name: &str, folder: &str) -> i64 {
        let mailbox = self
            .store
            .mailbox_id_by_role(self.account_id, &folder.to_lowercase())
            .expect("lookup")
            .unwrap_or_else(|| panic!("{folder} exists"));
        self.store
            .list_threads(mailbox, 0..100)
            .expect("threads")
            .into_iter()
            .find(|thread| thread.subject == format!("Report {name}"))
            .unwrap_or_else(|| panic!("{name} is in {folder}"))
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

    /// A sync that brought the server's mail as given.
    fn synced(&self, conversations: &[Conversation]) {
        for op in self.store.list_pending_ops(self.account_id).expect("ops") {
            self.store.complete_pending_op(op.id).expect("completes");
        }
        self.store
            .replace_account_snapshot(self.account_id, &snapshot(conversations))
            .expect("snapshot applies");
        self.store
            .record_sync_success(self.account_id, "synced", "test")
            .expect("records the sync");
    }

    fn remind(&self, thread_id: i64) -> anyhow::Result<()> {
        self.store
            .thread_batch(|batch| batch.set_follow_up_reminder(thread_id, DUE, SET_AT))?
    }

    fn state(&self, thread_id: i64) -> Option<FollowUpState> {
        self.store
            .follow_up_states(&[thread_id])
            .expect("states load")
            .remove(&thread_id)
    }
}

fn waiting() -> Option<FollowUpState> {
    Some(FollowUpState::Waiting {
        remind_at: DUE.to_owned(),
    })
}

#[test]
fn a_reminder_waits_on_every_copy_of_the_conversation_and_changes_nothing_on_the_server() {
    let fixture = Fixture::new(&answered("Inbox"));
    let inbox = fixture.thread("a", "Inbox");
    let sent = fixture.thread("a", "Sent");

    fixture.remind(sent).expect("sets");

    assert_eq!(fixture.state(inbox), waiting());
    assert_eq!(fixture.state(sent), waiting());
    assert!(fixture.ops().is_empty());
    assert_eq!(
        fixture
            .store
            .next_follow_up_reminder()
            .expect("next")
            .as_deref(),
        Some(DUE)
    );
}

#[test]
fn a_conversation_that_has_not_synced_cannot_have_a_reminder() {
    let fixture = Fixture::new(&answered("Inbox"));
    let inbox = fixture.thread("a", "Inbox");
    let conn = fixture.store.connection().expect("connection");
    conn.execute(
        "UPDATE threads SET remote_thread_id = NULL WHERE id = ?1",
        [inbox],
    )
    .expect("clears");
    drop(conn);

    let error = fixture.remind(inbox).expect_err("refused");

    assert_eq!(
        error.to_string(),
        "This conversation can't have a reminder until it has synced."
    );
}

#[test]
fn a_reply_cancels_the_reminder_without_a_word_even_before_it_is_due() {
    let fixture = Fixture::new(&answered("Inbox"));
    let inbox = fixture.thread("a", "Inbox");
    fixture.remind(inbox).expect("sets");

    let mut replied = answered("Inbox");
    replied[0]
        .messages
        .push(message(KAI, "2025-12-02T14:00:00Z"));
    fixture.synced(&replied);

    let settled = fixture
        .store
        .settle_follow_up_reminders(BEFORE_DUE, None)
        .expect("settles");
    assert_eq!(settled.cancelled, 1);
    assert!(settled.fired.is_empty());
    let inbox = fixture.thread("a", "Inbox");
    assert_eq!(fixture.state(inbox), None);
    assert!(
        fixture
            .store
            .next_follow_up_reminder()
            .expect("next")
            .is_none()
    );
}

#[test]
fn the_users_own_messages_and_mail_from_before_it_was_set_are_not_replies() {
    let fixture = Fixture::new(&answered("Inbox"));
    let inbox = fixture.thread("a", "Inbox");
    fixture.remind(inbox).expect("sets");

    // The user nudged Kai from another address of theirs.
    let mut nudged = answered("Inbox");
    nudged[1]
        .messages
        .push(message(MY_ALIAS, "2025-12-02T09:00:00Z"));
    fixture.synced(&nudged);

    let settled = fixture
        .store
        .settle_follow_up_reminders(BEFORE_DUE, None)
        .expect("settles");
    assert_eq!(settled.cancelled, 0);
    assert_eq!(fixture.state(fixture.thread("a", "Inbox")), waiting());
}

#[test]
fn a_reply_already_on_the_server_when_it_was_set_cancels_it_once_it_syncs() {
    // The user answered at 08:55 and set the reminder at 09:00; Kai's
    // reply came at 08:58 but has not synced yet.
    let fixture = Fixture::new(&answered("Inbox"));
    let inbox = fixture.thread("a", "Inbox");
    fixture.remind(inbox).expect("sets");

    let mut replied = answered("Inbox");
    replied[0]
        .messages
        .push(message(KAI, "2025-12-01T08:58:00Z"));
    fixture.synced(&replied);

    let settled = fixture
        .store
        .settle_follow_up_reminders(DUE, None)
        .expect("settles");
    assert_eq!(settled.cancelled, 1, "newer than anything known when set");
    assert!(settled.fired.is_empty());
}

#[test]
fn a_due_reminder_waits_for_a_sync_after_its_time_so_a_reply_is_seen_first() {
    let fixture = Fixture::new(&answered("Inbox"));
    let inbox = fixture.thread("a", "Inbox");
    fixture.remind(inbox).expect("sets");

    let settled = fixture
        .store
        .settle_follow_up_reminders(DUE, None)
        .expect("settles");

    assert!(settled.fired.is_empty());
    assert_eq!(settled.awaiting_sync, [fixture.account_id]);
    assert_eq!(fixture.state(inbox), waiting());
    assert!(fixture.ops().is_empty());
}

#[test]
fn nothing_fires_before_its_time() {
    let fixture = Fixture::new(&answered("Inbox"));
    let inbox = fixture.thread("a", "Inbox");
    fixture.remind(inbox).expect("sets");
    fixture.synced(&answered("Inbox"));

    let settled = fixture
        .store
        .settle_follow_up_reminders(BEFORE_DUE, None)
        .expect("settles");

    assert_eq!(settled, Default::default());
    assert_eq!(fixture.state(fixture.thread("a", "Inbox")), waiting());
}

#[test]
fn with_no_reply_the_inbox_copy_comes_back_unread_and_says_no_reply_yet() {
    let fixture = Fixture::new(&answered("Inbox"));
    let inbox = fixture.thread("a", "Inbox");
    fixture.remind(inbox).expect("sets");
    fixture.synced(&answered("Inbox"));
    let inbox = fixture.thread("a", "Inbox");

    let settled = fixture
        .store
        .settle_follow_up_reminders(DUE, None)
        .expect("settles");

    assert_eq!(
        settled.fired,
        [FiredReminder {
            account_id: fixture.account_id,
            thread_id: Some(inbox),
        }]
    );
    assert_eq!(fixture.place(inbox), "Inbox u");
    assert_eq!(fixture.ops(), ["MarkUnread Inbox-a-1 Inbox"]);
    assert_eq!(fixture.state(inbox), Some(FollowUpState::NoReplyYet));
    assert_eq!(
        fixture.state(fixture.thread("a", "Sent")),
        Some(FollowUpState::NoReplyYet)
    );
    assert!(
        fixture
            .store
            .next_follow_up_reminder()
            .expect("next")
            .is_none(),
        "a reminder fires once"
    );
    assert!(
        fixture
            .store
            .settle_follow_up_reminders(DUE, None)
            .expect("settles again")
            .fired
            .is_empty()
    );
}

#[test]
fn an_archived_conversation_moves_back_to_the_inbox_unread() {
    let fixture = Fixture::new(&answered("Archive"));
    let archived = fixture.thread("a", "Archive");
    fixture.remind(archived).expect("sets");
    fixture.synced(&answered("Archive"));
    let archived = fixture.thread("a", "Archive");

    let settled = fixture
        .store
        .settle_follow_up_reminders(DUE, None)
        .expect("settles");

    assert_eq!(settled.fired.len(), 1);
    assert_eq!(settled.fired[0].thread_id, Some(archived));
    assert_eq!(fixture.place(archived), "Inbox u");
    assert_eq!(
        fixture.ops(),
        [
            "MarkUnread Archive-a-1 Archive",
            "Move Archive-a-1 Archive -> Inbox"
        ]
    );
}

#[test]
fn a_conversation_only_in_sent_is_left_where_it_is_with_its_marker() {
    let only_sent = [conversation(
        "a",
        "Sent",
        &[message(ME, "2025-12-01T08:55:00Z")],
    )];
    let fixture = Fixture::new(&only_sent);
    let sent = fixture.thread("a", "Sent");
    fixture.remind(sent).expect("sets");
    fixture.synced(&only_sent);
    let sent = fixture.thread("a", "Sent");

    let settled = fixture
        .store
        .settle_follow_up_reminders(DUE, None)
        .expect("settles");

    assert_eq!(
        settled.fired,
        [FiredReminder {
            account_id: fixture.account_id,
            thread_id: None,
        }]
    );
    assert_eq!(fixture.place(sent), "Sent r");
    assert!(fixture.ops().is_empty());
    assert_eq!(fixture.state(sent), Some(FollowUpState::NoReplyYet));
}

#[test]
fn a_reply_after_it_fired_clears_the_marker() {
    let fixture = Fixture::new(&answered("Inbox"));
    fixture.remind(fixture.thread("a", "Inbox")).expect("sets");
    fixture.synced(&answered("Inbox"));
    fixture
        .store
        .settle_follow_up_reminders(DUE, None)
        .expect("fires");

    let mut replied = answered("Inbox");
    replied[0]
        .messages
        .push(message(KAI, "2025-12-04T10:00:00Z"));
    fixture.synced(&replied);
    let settled = fixture
        .store
        .settle_follow_up_reminders("2025-12-04T11:00:00Z", None)
        .expect("settles");

    assert_eq!(settled.cancelled, 1);
    assert_eq!(fixture.state(fixture.thread("a", "Inbox")), None);
}

#[test]
fn a_conversation_thrown_away_forgets_its_reminder_when_it_comes_due() {
    let fixture = Fixture::new(&answered("Inbox"));
    fixture.remind(fixture.thread("a", "Inbox")).expect("sets");
    // Deleted, and the Sent copy with it.
    fixture.synced(&[conversation(
        "a",
        "Trash",
        &[message(KAI, "2025-11-30T10:00:00Z")],
    )]);

    let settled = fixture
        .store
        .settle_follow_up_reminders(DUE, None)
        .expect("settles");

    assert_eq!(settled.cancelled, 1);
    assert!(settled.fired.is_empty());
    assert!(fixture.ops().is_empty());
}

#[test]
fn cancelling_and_restoring_a_reminder() {
    let fixture = Fixture::new(&answered("Inbox"));
    let inbox = fixture.thread("a", "Inbox");
    fixture.remind(inbox).expect("sets");
    let stored = fixture
        .store
        .thread_batch(|batch| batch.follow_up_reminder(inbox))
        .expect("batch")
        .expect("loads")
        .expect("has one");
    assert_eq!(stored.remind_at, DUE);
    assert_eq!(stored.set_at, SET_AT);
    assert_eq!(stored.since, "2025-12-01T08:55:00Z", "the newest message");
    assert_eq!(stored.fired_at, None);

    fixture
        .store
        .thread_batch(|batch| batch.cancel_follow_up_reminder(inbox))
        .expect("batch")
        .expect("cancels");
    assert_eq!(fixture.state(inbox), None);

    fixture
        .store
        .thread_batch(|batch| batch.restore_follow_up_reminder(inbox, Some(&stored)))
        .expect("batch")
        .expect("restores");
    assert_eq!(fixture.state(inbox), waiting());

    fixture
        .store
        .thread_batch(|batch| batch.restore_follow_up_reminder(inbox, None))
        .expect("batch")
        .expect("restores none");
    assert_eq!(fixture.state(inbox), None);
}

#[test]
fn the_reminders_view_lists_each_conversation_once_preferring_its_inbox_copy() {
    let mut conversations = answered("Inbox");
    conversations.push(conversation(
        "b",
        "Sent",
        &[message(ME, "2025-12-01T08:00:00Z")],
    ));
    conversations.push(conversation(
        "c",
        "Inbox",
        &[message(KAI, "2025-12-01T07:00:00Z")],
    ));
    let fixture = Fixture::new(&conversations);
    fixture.remind(fixture.thread("a", "Sent")).expect("sets a");
    fixture.remind(fixture.thread("b", "Sent")).expect("sets b");
    let reminders = MailboxSelection::Virtual(VirtualMailbox::Reminders);

    let listed = fixture
        .store
        .list_selection_threads(&reminders, 0..50)
        .expect("lists")
        .into_iter()
        .map(|thread| thread.id)
        .collect::<Vec<_>>();

    assert_eq!(
        listed,
        [fixture.thread("b", "Sent"), fixture.thread("a", "Inbox")]
    );
    assert_eq!(
        fixture
            .store
            .selection_counts(&reminders)
            .expect("counts")
            .total_threads,
        2
    );
}

#[test]
fn removing_the_account_removes_its_reminders() {
    let fixture = Fixture::new(&answered("Inbox"));
    fixture.remind(fixture.thread("a", "Inbox")).expect("sets");

    fixture
        .store
        .delete_account(fixture.account_id)
        .expect("removes");

    assert!(
        fixture
            .store
            .next_follow_up_reminder()
            .expect("next")
            .is_none()
    );
}
