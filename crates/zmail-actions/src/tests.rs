//! The service's changes and their undo, over an ephemeral store, with a
//! plain callback logging every event. The GUI's wrapper has its own tests
//! (`zmail-ui`'s `mail_actions.rs`).

use std::sync::Arc;

use zmail_core::{
    AccountSyncSnapshot, DraftUpdate, HydratedBody, MailboxSnapshot, MessageAttachment,
    MessageSnapshot, NewDraft, PendingOpKind, ProtocolKind, ThreadSnapshot,
};
use zmail_store::LocalStore;

use super::{InverseOp, MailActions, MailEvent, UNDO_LIMIT, reply};

/// A temporary store with one account holding Inbox, Archive and,
/// optionally, Trash. The Inbox has two threads: an unread, unflagged
/// one with one message, and a partly read one with two (the first
/// read).
struct Fixture {
    store: Arc<LocalStore>,
    account_id: i64,
    inbox_id: i64,
    archive_id: i64,
    trash_id: Option<i64>,
    /// The single-message thread.
    thread_id: i64,
    /// The partly read thread.
    other_id: i64,
}

fn message(remote_id: &str, is_read: bool, at: &str) -> MessageSnapshot {
    MessageSnapshot {
        remote_id: remote_id.to_owned(),
        identity_email: "ops1@zmail.dev".to_owned(),
        sender: "Kai Santos <kai@example.com>".to_owned(),
        reply_to: None,
        recipients: "ops1@zmail.dev".to_owned(),
        subject: "Quarterly report".to_owned(),
        body_preview: "Numbers attached".to_owned(),
        body_text: Some("Numbers attached".to_owned()),
        sanitized_html: None,
        raw_html: None,
        has_remote_content: false,
        is_read,
        is_flagged: false,
        received_at: at.to_owned(),
        attachments: Vec::new(),
        headers: zmail_core::MessageHeaders {
            captured: true,
            ..Default::default()
        },
    }
}

fn fixture(with_trash: bool) -> Fixture {
    let store = Arc::new(LocalStore::open_ephemeral().expect("store opens"));
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account is created");
    let thread =
        |remote_thread_id: &str, subject: &str, messages: Vec<MessageSnapshot>| ThreadSnapshot {
            remote_thread_id: remote_thread_id.to_owned(),
            subject: subject.to_owned(),
            participants: "Kai Santos".to_owned(),
            preview: "Numbers attached".to_owned(),
            is_flagged: false,
            has_attachments: false,
            unread_count: messages.iter().filter(|message| !message.is_read).count(),
            latest_message_at: messages
                .last()
                .map(|message| message.received_at.clone())
                .unwrap_or_default(),
            messages,
        };
    let mut mailboxes = vec![
        MailboxSnapshot {
            name: "Inbox".to_owned(),
            role: Some("inbox".to_owned()),
            threads: vec![
                thread(
                    "thread-1",
                    "Quarterly report",
                    vec![message("1", false, "2026-03-21T09:15:00Z")],
                ),
                thread(
                    "thread-2",
                    "Offsite plans",
                    vec![
                        message("2", true, "2026-03-20T09:15:00Z"),
                        message("3", false, "2026-03-20T10:15:00Z"),
                    ],
                ),
            ],
            ..Default::default()
        },
        MailboxSnapshot {
            name: "Archive".to_owned(),
            role: Some("archive".to_owned()),
            threads: Vec::new(),
            ..Default::default()
        },
    ];
    if with_trash {
        mailboxes.push(MailboxSnapshot {
            name: "Trash".to_owned(),
            role: Some("trash".to_owned()),
            threads: Vec::new(),
            ..Default::default()
        });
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
        .expect("snapshot applies");
    let role = |role: &str| store.mailbox_id_by_role(account_id, role).expect("lookup");
    let inbox_id = role("inbox").expect("inbox exists");
    let archive_id = role("archive").expect("archive exists");
    let trash_id = role("trash");
    let threads = store.list_threads(inbox_id, 0..2).expect("threads load");
    Fixture {
        store,
        account_id,
        inbox_id,
        archive_id,
        trash_id,
        thread_id: threads[0].id,
        other_id: threads[1].id,
    }
}

impl Fixture {
    fn mailbox_of(&self, thread_id: i64) -> Option<i64> {
        self.store
            .thread_state(thread_id)
            .expect("thread state loads")
            .map(|thread| thread.mailbox_id)
    }

    /// Each message's (read, flagged) state.
    fn flags_of(&self, thread_id: i64) -> Vec<(bool, bool)> {
        self.store
            .thread_state(thread_id)
            .expect("thread state loads")
            .expect("thread exists")
            .messages
            .iter()
            .map(|message| (message.is_read, message.is_flagged))
            .collect()
    }

    fn queued(&self) -> Vec<PendingOpKind> {
        self.store
            .list_pending_ops(self.account_id)
            .expect("ops load")
            .into_iter()
            .map(|op| op.kind)
            .collect()
    }
}

/// A callback that logs every event into `events`.
fn log(events: &mut Vec<MailEvent>) -> impl FnMut(MailEvent) + '_ {
    move |event| events.push(event)
}

/// A callback for changes whose events a test doesn't look at.
fn ignore(_: MailEvent) {}

fn undo(actions: &mut MailActions) -> Option<String> {
    actions
        .undo(&mut ignore)
        .expect("undo works")
        .map(|entry| entry.label)
}

/// The labels of the recorded entries in `events`.
fn recorded(events: &[MailEvent]) -> Vec<(String, bool)> {
    events
        .iter()
        .filter_map(|event| match event {
            MailEvent::UndoRecorded {
                label, can_undo, ..
            } => Some((label.clone(), *can_undo)),
            _ => None,
        })
        .collect()
}

#[test]
fn archive_moves_the_thread_emits_and_undoes() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());
    let mut events = Vec::new();

    actions
        .archive_threads(&[fixture.thread_id], &mut log(&mut events))
        .expect("archive works");
    assert_eq!(
        fixture.mailbox_of(fixture.thread_id),
        Some(fixture.archive_id)
    );
    assert_eq!(
        fixture.queued(),
        [PendingOpKind::Move],
        "the write-back is queued"
    );
    let entry = actions.last_undo().expect("an entry is recorded");
    assert_eq!(
        entry.inverses,
        [InverseOp::MoveThread {
            thread_id: fixture.thread_id,
            to_mailbox_id: fixture.inbox_id,
        }]
    );
    let id = entry.id;
    assert_eq!(
        events,
        [
            MailEvent::ThreadMoved {
                thread_id: fixture.thread_id,
                from_mailbox_id: fixture.inbox_id,
                to_mailbox_id: fixture.archive_id,
            },
            MailEvent::UndoRecorded {
                id,
                label: "Conversation archived".to_owned(),
                can_undo: true,
            },
        ]
    );

    events.clear();
    let undone = actions
        .undo(&mut log(&mut events))
        .expect("undo works")
        .map(|entry| entry.label);
    assert_eq!(undone.as_deref(), Some("Conversation archived"));
    assert_eq!(
        fixture.mailbox_of(fixture.thread_id),
        Some(fixture.inbox_id)
    );
    assert_eq!(
        fixture.queued(),
        [],
        "undone before it synced: nothing to write back"
    );
    assert_eq!(
        events,
        [
            MailEvent::ThreadMoved {
                thread_id: fixture.thread_id,
                from_mailbox_id: fixture.archive_id,
                to_mailbox_id: fixture.inbox_id,
            },
            MailEvent::Undone {
                id,
                label: "Conversation archived".to_owned()
            },
        ]
    );
    assert_eq!(actions.undo_entries().len(), 0);
    assert_eq!(undo(&mut actions), None, "an empty stack is not an error");
}

#[test]
fn a_batch_is_one_entry_and_one_undo() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());
    let mut events = Vec::new();
    let both = [fixture.thread_id, fixture.other_id];

    actions
        .archive_threads(&both, &mut log(&mut events))
        .expect("archive works");
    actions
        .set_threads_flagged(&both, true, &mut log(&mut events))
        .expect("flag works");
    actions
        .set_threads_read(&both, true, &mut log(&mut events))
        .expect("mark read works");
    assert_eq!(
        recorded(&events),
        [
            ("2 conversations archived".to_owned(), true),
            ("2 conversations flagged".to_owned(), true),
            ("2 conversations marked as read".to_owned(), true),
        ]
    );

    assert_eq!(
        undo(&mut actions).as_deref(),
        Some("2 conversations marked as read")
    );
    // The partly read thread is partly read again.
    assert_eq!(
        fixture.flags_of(fixture.other_id),
        [(true, true), (false, true)]
    );
    undo(&mut actions);
    undo(&mut actions);
    for thread_id in both {
        assert_eq!(fixture.mailbox_of(thread_id), Some(fixture.inbox_id));
    }
    assert_eq!(fixture.flags_of(fixture.thread_id), [(false, false)]);
    assert_eq!(
        fixture.flags_of(fixture.other_id),
        [(true, false), (false, false)]
    );
    // Each message keeps a harmless last-wins read and flag write-back,
    // but no move: the server never sees the archive.
    assert!(
        !fixture.queued().contains(&PendingOpKind::Move),
        "{:?}",
        fixture.queued()
    );
}

#[test]
fn move_records_the_source_mailbox() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());
    let mut events = Vec::new();
    let archive_id = fixture.archive_id;

    actions
        .move_threads(&[fixture.thread_id], archive_id, &mut log(&mut events))
        .expect("move works");
    assert_eq!(fixture.mailbox_of(fixture.thread_id), Some(archive_id));
    assert_eq!(
        recorded(&events),
        [("Conversation moved to Archive".to_owned(), true)]
    );

    // Moving to the mailbox it is already in changes nothing.
    events.clear();
    actions
        .move_threads(&[fixture.thread_id], archive_id, &mut log(&mut events))
        .expect("a no-op move works");
    assert!(events.is_empty());

    undo(&mut actions);
    assert_eq!(
        fixture.mailbox_of(fixture.thread_id),
        Some(fixture.inbox_id)
    );
}

#[test]
fn move_leaves_threads_of_other_accounts_where_they_are() {
    let fixture = fixture(true);
    // A second account with a mailbox of its own.
    let second_account = fixture
        .store
        .create_demo_account(ProtocolKind::Imap)
        .expect("a second account");
    fixture
        .store
        .replace_account_snapshot(
            second_account,
            &AccountSyncSnapshot {
                checkpoint: "test".to_owned(),
                detail: "test".to_owned(),
                identities: None,
                mailboxes: vec![MailboxSnapshot {
                    name: "Elsewhere".to_owned(),
                    ..Default::default()
                }],
            },
        )
        .expect("snapshot applies");
    let elsewhere = fixture
        .store
        .list_mailboxes(second_account)
        .expect("mailboxes load")[0]
        .id;
    let mut actions = MailActions::new(fixture.store.clone());
    let mut events = Vec::new();

    actions
        .move_threads(&[fixture.thread_id], elsewhere, &mut log(&mut events))
        .expect("the move runs");
    assert_eq!(
        fixture.mailbox_of(fixture.thread_id),
        Some(fixture.inbox_id)
    );
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(actions.undo_entries().len(), 0);
}

#[test]
fn undoing_a_delete_before_it_syncs_leaves_no_server_delete() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());
    let mut events = Vec::new();
    let trash_id = fixture.trash_id.expect("trash exists");

    actions
        .delete_threads(
            &[fixture.thread_id, fixture.other_id],
            &mut log(&mut events),
        )
        .expect("delete works");
    assert_eq!(fixture.mailbox_of(fixture.thread_id), Some(trash_id));
    assert_eq!(fixture.queued().len(), 3, "one move per message");
    assert_eq!(
        recorded(&events),
        [("2 conversations moved to Trash".to_owned(), true)]
    );

    undo(&mut actions);
    assert_eq!(
        fixture.mailbox_of(fixture.thread_id),
        Some(fixture.inbox_id)
    );
    assert_eq!(fixture.mailbox_of(fixture.other_id), Some(fixture.inbox_id));
    assert_eq!(fixture.queued(), []);
}

#[test]
fn undoing_after_the_write_back_queues_the_reverse() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());
    let account_id = fixture.account_id;

    actions
        .set_threads_flagged(&[fixture.thread_id], true, &mut ignore)
        .expect("flag works");
    // The sync service writes it back.
    for op in fixture
        .store
        .list_pending_ops(account_id)
        .expect("ops load")
    {
        fixture
            .store
            .complete_pending_op(op.id)
            .expect("op completes");
    }
    undo(&mut actions);
    assert_eq!(fixture.flags_of(fixture.thread_id), [(false, false)]);
    assert_eq!(fixture.queued(), [PendingOpKind::ClearFlagged]);
}

#[test]
fn unflag_and_mark_unread_undo_to_the_state_before() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());
    let mut events = Vec::new();
    fixture
        .store
        .set_thread_flagged(fixture.other_id, true)
        .expect("flagged");

    actions
        .set_threads_flagged(&[fixture.other_id], false, &mut log(&mut events))
        .expect("unflag works");
    actions
        .set_threads_read(&[fixture.other_id], false, &mut log(&mut events))
        .expect("mark unread works");
    assert_eq!(
        recorded(&events),
        [
            ("Flag removed".to_owned(), true),
            ("Marked as unread".to_owned(), true),
        ]
    );
    assert_eq!(
        fixture.flags_of(fixture.other_id),
        [(false, false), (false, false)]
    );

    events.clear();
    actions
        .undo(&mut log(&mut events))
        .expect("undo works")
        .expect("there is an entry");
    assert!(events.contains(&MailEvent::ThreadReadChanged {
        thread_id: fixture.other_id,
        read: false,
    }));
    assert_eq!(
        fixture.flags_of(fixture.other_id),
        [(true, false), (false, false)],
        "the first message is read again, the second still unread"
    );
    undo(&mut actions);
    assert_eq!(
        fixture.flags_of(fixture.other_id),
        [(true, true), (false, true)]
    );
}

#[test]
fn permanent_delete_records_an_entry_that_cannot_be_undone() {
    let fixture = fixture(false);
    let mut actions = MailActions::new(fixture.store.clone());
    let mut events = Vec::new();

    // Flag first, so there is an older reversible entry underneath.
    actions
        .set_threads_flagged(&[fixture.thread_id], true, &mut log(&mut events))
        .expect("flag works");
    actions
        .delete_threads(&[fixture.thread_id], &mut log(&mut events))
        .expect("delete works");
    assert_eq!(
        fixture.mailbox_of(fixture.thread_id),
        None,
        "the thread is gone locally"
    );
    assert!(events.contains(&MailEvent::ThreadDestroyed {
        thread_id: fixture.thread_id,
        mailbox_id: fixture.inbox_id,
    }));
    assert_eq!(
        recorded(&events).last(),
        Some(&("Conversation deleted".to_owned(), false))
    );

    let error = actions
        .undo(&mut ignore)
        .expect_err("a permanent delete cannot be undone");
    assert!(error.to_string().contains("can't be undone"), "{error}");
    // The older flag entry was not reversed in its place.
    assert_eq!(actions.undo_entries().len(), 1);
}

#[test]
fn permanent_deletes_counts_what_a_delete_would_destroy() {
    // No trash: every delete is for good.
    let no_trash = fixture(false);
    let actions = MailActions::new(no_trash.store.clone());
    let both = [no_trash.thread_id, no_trash.other_id];
    assert_eq!(actions.permanent_deletes(&both).expect("counts"), 2);
    assert_eq!(
        no_trash.mailbox_of(no_trash.thread_id),
        Some(no_trash.inbox_id),
        "nothing is changed"
    );

    // With a trash, a delete from the Inbox moves; from the trash, it
    // destroys.
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());
    let both = [fixture.thread_id, fixture.other_id];
    assert_eq!(actions.permanent_deletes(&both).expect("counts"), 0);
    actions
        .delete_threads(&[fixture.thread_id], &mut ignore)
        .expect("delete works");
    assert_eq!(fixture.mailbox_of(fixture.thread_id), fixture.trash_id);
    assert_eq!(actions.permanent_deletes(&both).expect("counts"), 1);
    // Gone threads are not counted.
    assert_eq!(actions.permanent_deletes(&[-1]).expect("counts"), 0);
}

#[test]
fn undo_entry_undoes_only_its_own_change() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());

    actions
        .archive_threads(&[fixture.thread_id], &mut ignore)
        .expect("archive works");
    let archived = actions.last_undo().expect("the archive is recorded").id;
    actions
        .set_threads_flagged(&[fixture.other_id], true, &mut ignore)
        .expect("flag works");

    // The archive's offer is stale once the flag is the latest change.
    let undone = actions
        .undo_entry(archived, &mut ignore)
        .expect("undo works");
    assert_eq!(undone, None);
    assert_eq!(
        fixture.mailbox_of(fixture.thread_id),
        Some(fixture.archive_id)
    );
    assert_eq!(
        fixture.flags_of(fixture.other_id),
        [(true, true), (false, true)]
    );
}

#[test]
fn undo_skips_threads_that_have_gone_and_fails_when_all_have() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());

    actions
        .archive_threads(&[fixture.thread_id], &mut ignore)
        .expect("archive works");
    // Trashed, then deleted from the trash for good, before the undo.
    actions
        .delete_threads(&[fixture.thread_id], &mut ignore)
        .expect("trash works");
    actions
        .delete_threads(&[fixture.thread_id], &mut ignore)
        .expect("delete from the trash works");
    assert_eq!(fixture.mailbox_of(fixture.thread_id), None);
    // The permanent delete can't be undone, nor the move to the trash of
    // a thread that has gone; the archive's entry is next.
    let _ = actions.undo(&mut ignore);
    let _ = actions.undo(&mut ignore);
    let error = actions
        .undo(&mut ignore)
        .expect_err("nothing is left to undo");
    assert!(error.to_string().contains("no longer here"), "{error}");
}

#[test]
fn opening_a_thread_marks_it_read_without_an_undo_entry() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());
    let mut events = Vec::new();

    actions
        .mark_opened_thread_read(fixture.thread_id, &mut log(&mut events))
        .expect("mark read works");
    assert_eq!(
        events,
        [MailEvent::ThreadReadChanged {
            thread_id: fixture.thread_id,
            read: true,
        }]
    );
    assert_eq!(actions.undo_entries().len(), 0);
}

#[test]
fn the_undo_stack_is_capped() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());

    for index in 0..UNDO_LIMIT + 5 {
        actions
            .set_threads_flagged(&[fixture.thread_id], index % 2 == 0, &mut ignore)
            .expect("flag works");
    }
    assert_eq!(actions.undo_entries().len(), UNDO_LIMIT);
}

#[test]
fn draft_changes_write_the_store_and_emit() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());
    let mut events = Vec::new();
    let identity_id = fixture
        .store
        .list_identities(fixture.account_id)
        .expect("identities load")[0]
        .id;

    let draft_id = actions
        .create_draft(
            &NewDraft {
                account_id: fixture.account_id,
                identity_id,
                to: Vec::new(),
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: String::new(),
                body: String::new(),
                threading: Default::default(),
            },
            &mut log(&mut events),
        )
        .expect("draft is created");
    actions
        .save_draft(
            draft_id,
            &DraftUpdate {
                identity_id,
                to: vec!["kai@example.com".to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Hello".to_owned(),
                body: "Hi Kai".to_owned(),
            },
            &mut log(&mut events),
        )
        .expect("draft saves");
    let draft = fixture
        .store
        .draft_detail(draft_id)
        .expect("draft loads")
        .expect("draft exists");
    assert_eq!(draft.subject, "Hello");
    assert_eq!(draft.to, vec!["kai@example.com".to_owned()]);

    let path = std::env::temp_dir().join(format!(
        "zmail-actions-attachment-{}-{draft_id}.txt",
        std::process::id()
    ));
    std::fs::write(&path, b"attachment").expect("fixture file writes");
    let attachment = actions
        .add_draft_attachment(draft_id, &path, &mut log(&mut events))
        .expect("attachment is added");
    actions
        .remove_draft_attachment(draft_id, attachment.id, &mut log(&mut events))
        .expect("attachment is removed");
    let _ = std::fs::remove_file(&path);

    assert_eq!(
        events,
        [
            MailEvent::DraftCreated {
                draft_id,
                account_id: fixture.account_id,
            },
            MailEvent::DraftSaved { draft_id },
            MailEvent::DraftAttachmentsChanged { draft_id },
            MailEvent::DraftAttachmentsChanged { draft_id },
        ]
    );
    assert_eq!(
        actions.undo_entries().len(),
        0,
        "draft edits have their own undo in the text inputs"
    );
}

#[test]
fn a_scheduled_send_moves_and_comes_back_as_a_draft() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());
    let identity_id = fixture
        .store
        .list_identities(fixture.account_id)
        .expect("identities load")[0]
        .id;
    let draft_id = actions
        .create_draft(
            &NewDraft {
                account_id: fixture.account_id,
                identity_id,
                to: vec!["kai@example.com".to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Monday".to_owned(),
                body: "Later".to_owned(),
                threading: Default::default(),
            },
            &mut ignore,
        )
        .expect("draft is created");
    let in_seconds = |seconds: i64| {
        zmail_core::time::Stamp::from_seconds(zmail_core::time::Stamp::now().seconds() + seconds)
            .expect("a time")
    };
    let job_id = fixture
        .store
        .schedule_draft(draft_id, in_seconds(3_600))
        .expect("scheduled");

    let mut events = Vec::new();
    let later = in_seconds(7_200);
    assert!(
        actions
            .reschedule_send(job_id, later, &mut log(&mut events))
            .expect("moves")
    );
    assert_eq!(
        fixture.store.list_unsent_outbox_jobs(None).expect("jobs")[0].scheduled_for(),
        Some(later)
    );
    assert!(
        actions
            .reschedule_send(job_id, in_seconds(-1), &mut log(&mut events))
            .is_err(),
        "not into the past"
    );
    assert!(
        actions
            .cancel_send(job_id, draft_id, &mut log(&mut events))
            .expect("cancels")
    );
    assert!(
        !actions
            .reschedule_send(job_id, later, &mut log(&mut events))
            .expect("runs"),
        "nothing to move once it is a draft again"
    );
    assert_eq!(
        events,
        [
            MailEvent::SendRescheduled { job_id },
            MailEvent::SendCancelled { draft_id },
        ]
    );
}

#[test]
fn a_started_draft_comes_from_the_chosen_identity_with_the_forwarded_files() {
    let fixture = fixture(false);
    let mut actions = MailActions::new(fixture.store.clone());
    let mut events = Vec::new();
    let identities = fixture
        .store
        .list_identities(fixture.account_id)
        .expect("identities load");
    let view = fixture
        .store
        .thread_view(fixture.thread_id)
        .expect("thread loads")
        .expect("thread exists");
    let mut start = reply::forward(
        &view.subject,
        &view.mailbox_name,
        &view.messages[0],
        &identities,
        "today",
    );
    assert_eq!(start.identity_id, Some(identities[0].id));

    // One file the store holds, and one whose file is gone.
    let blobs = fixture
        .store
        .sync_target(fixture.account_id)
        .expect("target loads")
        .expect("account exists")
        .blobs;
    let held = blobs
        .write("held", b"forwarded bytes")
        .expect("blob writes");
    let message_id = view.messages[0].id;
    fixture
        .store
        .hydrate_message_body(
            message_id,
            &HydratedBody {
                body_text: Some("Numbers attached".to_owned()),
                sanitized_html: None,
                raw_html: None,
                has_remote_content: false,
                body_preview: "Numbers attached".to_owned(),
                attachments: vec![
                    MessageAttachment {
                        filename: "numbers.txt".to_owned(),
                        content_type: "text/plain".to_owned(),
                        size_bytes: 15,
                        storage_path: held,
                        content_id: None,
                        inline_only: false,
                    },
                    MessageAttachment {
                        filename: "gone.txt".to_owned(),
                        content_type: "text/plain".to_owned(),
                        size_bytes: 15,
                        storage_path: "gone".to_owned(),
                        content_id: None,
                        inline_only: false,
                    },
                ],
                headers: Default::default(),
            },
        )
        .expect("hydrates");
    start.attachments = fixture
        .store
        .thread_view(fixture.thread_id)
        .expect("thread loads")
        .expect("thread exists")
        .messages[0]
        .attachments
        .clone();
    assert_eq!(start.attachments.len(), 2);

    let started = actions
        .create_started_draft(fixture.account_id, &start, &mut log(&mut events))
        .expect("the draft is created");
    assert_eq!(started.missing_attachments, ["gone.txt"]);
    assert_eq!(
        started.missing_attachments_notice().as_deref(),
        Some("Couldn't attach gone.txt: it isn't stored any more.")
    );
    let draft = fixture
        .store
        .draft_detail(started.draft_id)
        .expect("draft loads")
        .expect("draft exists");
    assert_eq!(draft.identity_id, identities[0].id);
    assert_eq!(draft.subject, "Fwd: Quarterly report");
    assert_eq!(draft.threading, start.threading);
    assert_eq!(
        draft
            .attachments
            .iter()
            .map(|attachment| attachment.filename.as_str())
            .collect::<Vec<_>>(),
        ["numbers.txt"]
    );
    assert_eq!(
        events,
        [
            MailEvent::DraftCreated {
                draft_id: started.draft_id,
                account_id: fixture.account_id,
            },
            MailEvent::DraftAttachmentsChanged {
                draft_id: started.draft_id
            },
        ]
    );

    // Without an identity there is nothing to send from.
    start.identity_id = None;
    assert!(
        actions
            .create_started_draft(fixture.account_id, &start, &mut log(&mut events))
            .is_err()
    );
}

/// A temporary store with one account whose Inbox holds `count` threads
/// of two messages each (the first read, the second not), with Archive
/// and Trash. Returns the store, the account, the Inbox, Archive and
/// Trash, and the threads in list order.
fn large_fixture(count: usize) -> (Arc<LocalStore>, i64, [i64; 3], Vec<i64>) {
    let store = Arc::new(LocalStore::open_ephemeral().expect("store opens"));
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account is created");
    let threads = (0..count)
        .map(|index| {
            let day = 1 + index % 28;
            let messages = vec![
                message(
                    &format!("{index}-1"),
                    true,
                    &format!("2026-02-{day:02}T09:00:00Z"),
                ),
                message(
                    &format!("{index}-2"),
                    false,
                    &format!("2026-02-{day:02}T10:00:00Z"),
                ),
            ];
            ThreadSnapshot {
                remote_thread_id: format!("thread-{index}"),
                subject: format!("Report {index}"),
                participants: "Kai Santos".to_owned(),
                preview: "Numbers attached".to_owned(),
                is_flagged: false,
                has_attachments: false,
                unread_count: 1,
                latest_message_at: messages[1].received_at.clone(),
                messages,
            }
        })
        .collect();
    let mailbox = |name: &str, threads: Vec<ThreadSnapshot>| MailboxSnapshot {
        name: name.to_owned(),
        role: Some(name.to_lowercase()),
        threads,
        ..Default::default()
    };
    store
        .replace_account_snapshot(
            account_id,
            &AccountSyncSnapshot {
                checkpoint: "test".to_owned(),
                detail: "test".to_owned(),
                identities: None,
                mailboxes: vec![
                    mailbox("Inbox", threads),
                    mailbox("Archive", Vec::new()),
                    mailbox("Trash", Vec::new()),
                ],
            },
        )
        .expect("snapshot applies");
    let role = |role: &str| {
        store
            .mailbox_id_by_role(account_id, role)
            .expect("lookup")
            .expect("the mailbox exists")
    };
    let mailboxes = [role("inbox"), role("archive"), role("trash")];
    let thread_ids = store
        .list_threads(mailboxes[0], 0..count)
        .expect("threads load")
        .into_iter()
        .map(|thread| thread.id)
        .collect::<Vec<_>>();
    assert_eq!(thread_ids.len(), count);
    (store, account_id, mailboxes, thread_ids)
}

/// Everything a change can touch: where each thread is and each of its
/// messages' read and flag state, each mailbox's counts, and the queued
/// write-back (in no particular order).
fn store_state(store: &LocalStore, account_id: i64, thread_ids: &[i64]) -> String {
    let mut text = String::new();
    for &thread_id in thread_ids {
        let state = store.thread_state(thread_id).expect("thread state loads");
        text.push_str(&format!(
            "{thread_id}: {:?}\n",
            state.map(|state| (
                state.mailbox_id,
                state
                    .messages
                    .iter()
                    .map(|message| (message.is_read, message.is_flagged))
                    .collect::<Vec<_>>()
            ))
        ));
    }
    for mailbox in store.list_mailboxes(account_id).expect("mailboxes load") {
        text.push_str(&format!(
            "{}: {} threads, {} unread\n",
            mailbox.name, mailbox.total_threads, mailbox.unread_threads
        ));
    }
    let mut ops = store
        .list_pending_ops(account_id)
        .expect("ops load")
        .into_iter()
        .map(|op| {
            format!(
                "{:?} {} {} -> {:?}",
                op.kind, op.remote_id, op.source_mailbox, op.target_mailbox
            )
        })
        .collect::<Vec<_>>();
    ops.sort_unstable();
    text.push_str(&ops.join("\n"));
    text
}

/// The events a change made, without its undo entry's, in order.
fn thread_events(events: &[MailEvent]) -> Vec<MailEvent> {
    events
        .iter()
        .filter(|event| {
            !matches!(
                event,
                MailEvent::UndoRecorded { .. } | MailEvent::Undone { .. }
            )
        })
        .cloned()
        .collect()
}

#[test]
fn a_large_selection_changes_and_undoes_as_one_thread_at_a_time_would() {
    // More conversations than the store writes in one transaction, so the
    // change spans several (#187).
    const COUNT: usize = 450;
    let (batched, account_id, [_, archive_id, _], thread_ids) = large_fixture(COUNT);
    let (single, single_account_id, _, single_ids) = large_fixture(COUNT);
    assert_eq!(thread_ids, single_ids, "the two stores match");
    let mut actions = MailActions::new(batched.clone());
    let mut one_at_a_time = MailActions::new(single.clone());

    type Step = fn(&mut MailActions, &[i64], i64, &mut Vec<MailEvent>);
    let steps: [(&str, Step); 5] = [
        ("flag", |actions, ids, _, events| {
            actions
                .set_threads_flagged(ids, true, &mut log(events))
                .expect("flag works");
        }),
        ("mark read", |actions, ids, _, events| {
            actions
                .set_threads_read(ids, true, &mut log(events))
                .expect("mark read works");
        }),
        ("archive", |actions, ids, _, events| {
            actions
                .archive_threads(ids, &mut log(events))
                .expect("archive works");
        }),
        ("move", |actions, ids, to, events| {
            actions
                .move_threads(ids, to, &mut log(events))
                .expect("move works");
        }),
        ("delete", |actions, ids, _, events| {
            actions
                .delete_threads(ids, &mut log(events))
                .expect("delete works");
        }),
    ];
    let inbox_id = batched
        .mailbox_id_by_role(account_id, "inbox")
        .expect("lookup")
        .expect("inbox exists");
    for (name, step) in steps {
        // The move step moves the archived conversations back to the Inbox.
        let to = if name == "move" { inbox_id } else { archive_id };
        let mut events = Vec::new();
        step(&mut actions, &thread_ids, to, &mut events);
        let mut single_events = Vec::new();
        for id in &single_ids {
            step(&mut one_at_a_time, &[*id], to, &mut single_events);
        }
        assert_eq!(
            store_state(&batched, account_id, &thread_ids),
            store_state(&single, single_account_id, &single_ids),
            "{name}"
        );
        assert_eq!(
            thread_events(&events),
            thread_events(&single_events),
            "{name}"
        );
        assert_eq!(
            recorded(&events).len(),
            1,
            "{name} is one undo entry: {:?}",
            recorded(&events)
        );
    }
    assert_eq!(
        actions.last_undo().map(|entry| entry.label.as_str()),
        Some("450 conversations moved to Trash")
    );
    assert_eq!(
        actions.last_undo().map(|entry| entry.inverses.len()),
        Some(COUNT)
    );

    // Undoing each change puts everything back as undoing it one
    // conversation at a time would (the store calls an undo makes, made
    // singly on the other store), and the moves undone before they synced
    // leave nothing to write back.
    for step in ["delete", "move", "archive", "mark read", "flag"] {
        let mut events = Vec::new();
        let entry = actions
            .undo(&mut log(&mut events))
            .expect("undo works")
            .expect("there is a change to undo");
        assert_eq!(entry.inverses.len(), COUNT, "{step}");
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, MailEvent::Undone { .. }))
                .count(),
            1,
            "{step}"
        );
        for inverse in &entry.inverses {
            match inverse {
                InverseOp::MoveThread {
                    thread_id,
                    to_mailbox_id,
                } => {
                    let here = single
                        .thread_state(*thread_id)
                        .expect("thread state loads")
                        .expect("thread exists")
                        .mailbox_id;
                    if here != *to_mailbox_id {
                        single
                            .move_thread(*thread_id, *to_mailbox_id)
                            .expect("move back");
                    }
                }
                InverseOp::RestoreFlags {
                    thread_id,
                    messages,
                } => single
                    .restore_message_flag_states(*thread_id, messages)
                    .expect("restore"),
                InverseOp::RestoreSnooze { .. } => {
                    unreachable!("this test makes no snooze changes")
                }
                InverseOp::RestoreReminder { .. } => {
                    unreachable!("this test sets no reminders")
                }
            }
        }
        assert_eq!(
            store_state(&batched, account_id, &thread_ids),
            store_state(&single, single_account_id, &single_ids),
            "undoing {step}"
        );
    }
    for &thread_id in &thread_ids {
        let state = batched
            .thread_state(thread_id)
            .expect("thread state loads")
            .expect("thread exists");
        assert_eq!(state.mailbox_id, inbox_id);
        assert_eq!(
            state
                .messages
                .iter()
                .map(|message| (message.is_read, message.is_flagged))
                .collect::<Vec<_>>(),
            [(true, false), (false, false)]
        );
    }
    assert!(
        !store_state(&batched, account_id, &thread_ids).contains("Move"),
        "no move is left to write back"
    );
}

#[test]
#[ignore = "large-selection timing run; use --release"]
fn large_selection_timings() {
    let counts = std::env::var("ZMAIL_BULK_COUNTS")
        .ok()
        .map(|value| {
            value
                .split(',')
                .filter_map(|count| count.trim().parse().ok())
                .collect::<Vec<usize>>()
        })
        .unwrap_or_else(|| vec![1_000, 5_000]);
    type Step = fn(&mut MailActions, &[i64]);
    let steps: [(&str, Step); 7] = [
        ("archive", |actions, ids| {
            actions.archive_threads(ids, &mut ignore).expect("archive");
        }),
        ("undo archive", |actions, _| {
            undo(actions).expect("undo");
        }),
        ("flag", |actions, ids| {
            actions
                .set_threads_flagged(ids, true, &mut ignore)
                .expect("flag");
        }),
        ("undo flag", |actions, _| {
            undo(actions).expect("undo");
        }),
        ("mark read", |actions, ids| {
            actions
                .set_threads_read(ids, true, &mut ignore)
                .expect("mark read");
        }),
        ("delete", |actions, ids| {
            actions.delete_threads(ids, &mut ignore).expect("delete");
        }),
        ("undo delete", |actions, _| {
            undo(actions).expect("undo");
        }),
    ];
    for count in counts {
        let (store, _, _, ids) = large_fixture(count);
        let mut actions = MailActions::new(store);
        for (name, step) in steps {
            let started = std::time::Instant::now();
            step(&mut actions, &ids);
            println!("{count} conversations, {name}: {:.1?}", started.elapsed());
        }
    }
}

// ---------------------------------------------------------------------------
// Snooze (#138)
// ---------------------------------------------------------------------------

const TOMORROW: &str = "2026-12-03T08:00:00Z";
const NEXT_WEEK: &str = "2026-12-07T08:00:00Z";

impl Fixture {
    /// Adds a Snoozed folder, as the sync service does when it made one
    /// on the server, and returns it.
    fn with_snoozed_folder(&self) -> i64 {
        self.store
            .merge_account_snapshot(
                self.account_id,
                &AccountSyncSnapshot {
                    checkpoint: "test".to_owned(),
                    detail: "test".to_owned(),
                    identities: None,
                    mailboxes: vec![MailboxSnapshot {
                        name: "Snoozed".to_owned(),
                        role: Some("snoozed".to_owned()),
                        ..Default::default()
                    }],
                },
            )
            .expect("the folder is added");
        self.store
            .snoozed_mailbox_id(self.account_id)
            .expect("lookup")
            .expect("snoozed exists")
    }

    fn wake_time(&self, thread_id: i64) -> Option<String> {
        self.store
            .snooze_wake_times(&[thread_id])
            .expect("times load")
            .remove(&thread_id)
    }
}

#[test]
fn snooze_moves_the_threads_records_the_time_emits_and_undoes() {
    let fixture = fixture(true);
    let snoozed_id = fixture.with_snoozed_folder();
    let mut actions = MailActions::new(fixture.store.clone());
    let mut events = Vec::new();

    assert_eq!(
        actions
            .snooze_unavailable(&[fixture.thread_id])
            .expect("checks"),
        None
    );
    actions
        .snooze_threads(&[fixture.thread_id], TOMORROW, &mut log(&mut events))
        .expect("snooze works");

    assert_eq!(fixture.mailbox_of(fixture.thread_id), Some(snoozed_id));
    assert_eq!(
        fixture.wake_time(fixture.thread_id).as_deref(),
        Some(TOMORROW)
    );
    assert_eq!(fixture.queued(), [PendingOpKind::Move]);
    let id = actions.last_undo().expect("recorded").id;
    assert_eq!(
        events,
        [
            MailEvent::ThreadMoved {
                thread_id: fixture.thread_id,
                from_mailbox_id: fixture.inbox_id,
                to_mailbox_id: snoozed_id,
            },
            MailEvent::ThreadSnoozed {
                thread_id: fixture.thread_id,
                wake_at: Some(TOMORROW.to_owned()),
            },
            MailEvent::UndoRecorded {
                id,
                label: "Conversation snoozed".to_owned(),
                can_undo: true,
            },
        ]
    );
    assert_eq!(
        actions
            .last_undo()
            .expect("recorded")
            .restores_into(fixture.inbox_id)
            .collect::<Vec<_>>(),
        [fixture.thread_id]
    );

    events.clear();
    assert_eq!(
        actions
            .undo(&mut log(&mut events))
            .expect("undo works")
            .map(|entry| entry.label)
            .as_deref(),
        Some("Conversation snoozed")
    );
    assert_eq!(
        fixture.mailbox_of(fixture.thread_id),
        Some(fixture.inbox_id)
    );
    assert_eq!(fixture.wake_time(fixture.thread_id), None);
    assert_eq!(fixture.queued(), [], "undone before it synced");
    assert_eq!(
        events,
        [
            MailEvent::ThreadMoved {
                thread_id: fixture.thread_id,
                from_mailbox_id: snoozed_id,
                to_mailbox_id: fixture.inbox_id,
            },
            MailEvent::ThreadSnoozed {
                thread_id: fixture.thread_id,
                wake_at: None,
            },
            MailEvent::Undone {
                id,
                label: "Conversation snoozed".to_owned(),
            },
        ]
    );
}

#[test]
fn snoozing_again_changes_the_time_and_undo_puts_the_old_one_back() {
    let fixture = fixture(true);
    let snoozed_id = fixture.with_snoozed_folder();
    let mut actions = MailActions::new(fixture.store.clone());
    let both = [fixture.thread_id, fixture.other_id];
    actions
        .snooze_threads(&both, TOMORROW, &mut ignore)
        .expect("snooze works");
    assert_eq!(
        actions.last_undo().map(|entry| entry.label.as_str()),
        Some("2 conversations snoozed")
    );

    let mut events = Vec::new();
    actions
        .snooze_threads(&[fixture.thread_id], NEXT_WEEK, &mut log(&mut events))
        .expect("snooze again works");
    assert_eq!(fixture.mailbox_of(fixture.thread_id), Some(snoozed_id));
    assert_eq!(
        fixture.wake_time(fixture.thread_id).as_deref(),
        Some(NEXT_WEEK)
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, MailEvent::ThreadMoved { .. })),
        "it stays where it is"
    );

    undo(&mut actions);
    assert_eq!(fixture.mailbox_of(fixture.thread_id), Some(snoozed_id));
    assert_eq!(
        fixture.wake_time(fixture.thread_id).as_deref(),
        Some(TOMORROW)
    );
}

#[test]
fn unsnooze_puts_them_back_in_the_inbox_and_undo_snoozes_them_again() {
    let fixture = fixture(true);
    let snoozed_id = fixture.with_snoozed_folder();
    let mut actions = MailActions::new(fixture.store.clone());
    actions
        .snooze_threads(&[fixture.thread_id], TOMORROW, &mut ignore)
        .expect("snooze works");

    let mut events = Vec::new();
    actions
        .unsnooze_threads(&[fixture.thread_id], &mut log(&mut events))
        .expect("unsnooze works");

    assert_eq!(
        fixture.mailbox_of(fixture.thread_id),
        Some(fixture.inbox_id)
    );
    assert_eq!(fixture.wake_time(fixture.thread_id), None);
    assert_eq!(
        fixture.flags_of(fixture.thread_id),
        [(false, false)],
        "unsnoozing leaves the read state alone"
    );
    assert_eq!(
        recorded(&events),
        [("Conversation unsnoozed".to_owned(), true)]
    );

    assert_eq!(
        undo(&mut actions).as_deref(),
        Some("Conversation unsnoozed")
    );
    assert_eq!(fixture.mailbox_of(fixture.thread_id), Some(snoozed_id));
    assert_eq!(
        fixture.wake_time(fixture.thread_id).as_deref(),
        Some(TOMORROW)
    );

    // A conversation that is not snoozed is no change at all.
    events.clear();
    actions
        .unsnooze_threads(&[fixture.other_id], &mut log(&mut events))
        .expect("unsnooze works");
    assert!(events.is_empty());
}

#[test]
fn snooze_needs_a_snoozed_folder_and_is_not_offered_for_proton() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());

    assert_eq!(
        actions
            .snooze_unavailable(&[fixture.thread_id])
            .expect("checks"),
        Some(super::SnoozeUnavailable::NoSnoozedFolder {
            account_id: fixture.account_id
        })
    );
    let mut events = Vec::new();
    let error = actions
        .snooze_threads(&[fixture.thread_id], TOMORROW, &mut log(&mut events))
        .expect_err("no folder");
    assert_eq!(error.to_string(), "This account has no Snoozed folder.");
    assert!(events.is_empty());
    assert!(actions.last_undo().is_none());

    let proton = fixture
        .store
        .create_demo_account(ProtocolKind::Proton)
        .expect("account is created");
    let proton_inbox = fixture
        .store
        .mailbox_id_by_role(proton, "inbox")
        .expect("lookup");
    let proton_threads = proton_inbox
        .map(|inbox| fixture.store.list_threads(inbox, 0..1).expect("threads"))
        .unwrap_or_default();
    if let Some(thread) = proton_threads.first() {
        let unavailable = actions
            .snooze_unavailable(&[fixture.thread_id, thread.id])
            .expect("checks")
            .expect("unavailable");
        assert_eq!(
            unavailable.message(),
            Some("Snooze isn't available for Proton Mail accounts yet.")
        );
    }
    assert_eq!(
        super::SnoozeUnavailable::Proton.message(),
        Some("Snooze isn't available for Proton Mail accounts yet.")
    );
}

// ---------------------------------------------------------------------------
// Follow-up reminders (#138)
// ---------------------------------------------------------------------------

const REMIND_AT: &str = "2026-12-03T08:00:00Z";
const LATER: &str = "2026-12-08T08:00:00Z";

impl Fixture {
    fn reminder(&self, thread_id: i64) -> Option<zmail_core::follow_up::FollowUpState> {
        self.store
            .follow_up_states(&[thread_id])
            .expect("states load")
            .remove(&thread_id)
    }
}

fn waiting_until(remind_at: &str) -> Option<zmail_core::follow_up::FollowUpState> {
    Some(zmail_core::follow_up::FollowUpState::Waiting {
        remind_at: remind_at.to_owned(),
    })
}

#[test]
fn a_reminder_is_set_without_moving_anything_emits_and_undoes() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());
    let mut events = Vec::new();

    actions
        .remind_if_no_reply(&[fixture.thread_id], REMIND_AT, &mut log(&mut events))
        .expect("sets");

    assert_eq!(
        fixture.reminder(fixture.thread_id),
        waiting_until(REMIND_AT)
    );
    assert_eq!(
        fixture.mailbox_of(fixture.thread_id),
        Some(fixture.inbox_id)
    );
    assert_eq!(fixture.queued(), []);
    let entry = actions.last_undo().expect("recorded");
    let id = entry.id;
    assert_eq!(entry.restores_into(fixture.inbox_id).count(), 0);
    assert_eq!(
        events,
        [
            MailEvent::ReminderChanged {
                thread_id: fixture.thread_id,
                remind_at: Some(REMIND_AT.to_owned()),
            },
            MailEvent::UndoRecorded {
                id,
                label: "Reminder set".to_owned(),
                can_undo: true,
            },
        ]
    );

    events.clear();
    actions.undo(&mut log(&mut events)).expect("undoes");
    assert_eq!(fixture.reminder(fixture.thread_id), None);
    assert_eq!(
        events,
        [
            MailEvent::ReminderChanged {
                thread_id: fixture.thread_id,
                remind_at: None,
            },
            MailEvent::Undone {
                id,
                label: "Reminder set".to_owned(),
            },
        ]
    );
}

#[test]
fn setting_a_reminder_again_changes_its_time_and_undo_puts_the_old_one_back() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());
    let threads = [fixture.thread_id, fixture.other_id];
    actions
        .remind_if_no_reply(&threads, REMIND_AT, &mut |_| {})
        .expect("sets");
    assert_eq!(
        actions.last_undo().expect("recorded").label,
        "Reminders set on 2 conversations"
    );

    actions
        .remind_if_no_reply(&[fixture.thread_id], LATER, &mut |_| {})
        .expect("changes");
    assert_eq!(fixture.reminder(fixture.thread_id), waiting_until(LATER));

    actions.undo(&mut |_| {}).expect("undoes");
    assert_eq!(
        fixture.reminder(fixture.thread_id),
        waiting_until(REMIND_AT)
    );
    assert_eq!(fixture.reminder(fixture.other_id), waiting_until(REMIND_AT));
}

#[test]
fn cancelling_reminders_skips_threads_without_one_and_undoes() {
    let fixture = fixture(true);
    let mut actions = MailActions::new(fixture.store.clone());
    actions
        .remind_if_no_reply(&[fixture.thread_id], REMIND_AT, &mut |_| {})
        .expect("sets");
    let mut events = Vec::new();

    actions
        .cancel_reminders(
            &[fixture.thread_id, fixture.other_id],
            &mut log(&mut events),
        )
        .expect("cancels");

    assert_eq!(fixture.reminder(fixture.thread_id), None);
    let id = actions.last_undo().expect("recorded").id;
    assert_eq!(
        events,
        [
            MailEvent::ReminderChanged {
                thread_id: fixture.thread_id,
                remind_at: None,
            },
            MailEvent::UndoRecorded {
                id,
                label: "Reminder cancelled".to_owned(),
                can_undo: true,
            },
        ]
    );

    actions.undo(&mut |_| {}).expect("undoes");
    assert_eq!(
        fixture.reminder(fixture.thread_id),
        waiting_until(REMIND_AT)
    );

    // Nothing to cancel records nothing.
    let depth = actions.undo_entries().len();
    actions
        .cancel_reminders(&[fixture.other_id], &mut |_| {})
        .expect("nothing to cancel");
    assert_eq!(actions.undo_entries().len(), depth);
}

/// #629: a large change is written in several transactions, and a sync
/// that begins to wait for the store's write lock in the middle of one
/// has the lock at the next conversation (`ThreadBatch::spent`), not once
/// the change's transaction of up to 200 conversations is done: the
/// window's batch and the sync interleave.
#[test]
fn a_sync_waiting_in_the_middle_of_a_batch_has_the_lock_at_the_next_conversation() {
    use std::{
        sync::Mutex,
        time::{Duration, Instant},
    };

    let store = Arc::new(LocalStore::open_ephemeral().expect("store opens"));
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account is created");
    let spec = zmail_test_support::SyntheticMailboxSpec {
        mailbox_count: 1,
        threads_per_mailbox: 400,
        messages_per_thread: 1,
        average_body_bytes: 100,
    };
    let mut snapshot = spec.snapshot(3, 0);
    snapshot.mailboxes[0].role = Some("inbox".to_owned());
    store
        .replace_account_snapshot(account_id, &snapshot)
        .expect("the mail is stored");
    let inbox = store
        .mailbox_id_by_role(account_id, "inbox")
        .expect("lookup")
        .expect("an Inbox");
    let ids: Vec<i64> = store
        .list_threads(inbox, 0..400)
        .expect("the Inbox lists")
        .into_iter()
        .map(|thread| thread.id)
        .collect();
    let (batch, synced) = ids.split_at(399);
    let items: Vec<(usize, i64)> = batch.iter().copied().enumerate().collect();

    let log = Arc::new(Mutex::new(Vec::new()));
    let note = |line: String| log.lock().expect("the log").push(line);
    let mut sync = None;
    let actions = MailActions::new(store.clone());
    let mut done = super::Change::default();
    actions
        .each_thread(
            &items,
            &mut done,
            &mut ignore,
            |batch, &(index, thread_id), _| {
                note(format!("item {index}"));
                if index == 50 {
                    // The sync begins to write while the window's
                    // transaction holds the lock, and waits for it.
                    let waits = zmail_store::lock_waits_for_tests();
                    let (store, log, thread_id) = (store.clone(), log.clone(), synced[0]);
                    sync = Some(std::thread::spawn(move || {
                        store
                            .thread_batch(|sync| {
                                log.lock().expect("the log").push("sync".to_owned());
                                sync.set_thread_flagged(thread_id, true)
                            })
                            .expect("the sync writes")
                            .expect("the flag is set");
                    }));
                    let started = Instant::now();
                    while zmail_store::lock_waits_for_tests() == waits {
                        assert!(
                            started.elapsed() < Duration::from_secs(20),
                            "the sync waits for the lock"
                        );
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                batch.set_thread_flagged(thread_id, true)
            },
        )
        .expect("the batch is written");
    sync.expect("the sync started")
        .join()
        .expect("the sync finishes");

    let log = log.lock().expect("the log").clone();
    let at = |line: &str| log.iter().position(|logged| logged == line);
    assert_eq!(
        at("sync"),
        at("item 50").map(|at| at + 1),
        "the sync wrote between conversations 50 and 51: {:?}",
        &log[45..log.len().min(60)]
    );
    assert_eq!(log.len(), batch.len() + 1);
    for thread_id in ids {
        assert!(
            store
                .thread_state(thread_id)
                .expect("the state reads")
                .expect("the conversation exists")
                .is_flagged()
        );
    }
}
