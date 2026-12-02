//! The window's changes to conversations are written off the UI thread
//! (#629): mark read or unread, flag, archive, delete, Spam and a batch
//! over a selection show in the frame they are made in, and a background
//! writer writes them after, in order.
//!
//! As in `refresh.rs`, the test dispatcher runs background tasks on the
//! test's thread, so the changes' tasks are run one at a time and what
//! each side ran is counted: SQLite VM steps and the transactions it
//! committed (`count_commits_on_this_thread`), which must be none on the
//! UI thread.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use gpui::{Action as _, AppContext as _, TestAppContext, TestDispatcher, VisualTestContext};
use zmail_core::{AccountSyncSnapshot, MailboxSnapshot};
use zmail_test_support::SyntheticMailboxSpec;

use super::{Setup, open_workspace_with, selected_thread, thread_snapshot, toasts};
use crate::actions::{Archive, Delete, MoveToMailbox, ToggleFlag, ToggleRead, Undo};
use crate::message_list::MessageListEvent;
use crate::pane::Pane;
use crate::{InitialView, WorkspaceView};

/// What one side ran.
#[derive(Debug, Default, Clone, Copy)]
struct Work {
    time: Duration,
    steps: u64,
    commits: u64,
}

/// What a change ran on the UI thread (its handler and every foreground
/// task after it) and in the background.
#[derive(Debug, Default, Clone, Copy)]
struct Split {
    ui: Work,
    background: Work,
}

/// Counts the store's VM steps and commits on this thread until dropped.
struct Counters {
    steps: Arc<AtomicU64>,
    commits: Arc<AtomicU64>,
}

impl Counters {
    fn start() -> Self {
        let counters = Self {
            steps: Arc::new(AtomicU64::new(0)),
            commits: Arc::new(AtomicU64::new(0)),
        };
        zmail_store::count_vm_steps_on_this_thread(Some(counters.steps.clone()));
        zmail_store::count_commits_on_this_thread(Some(counters.commits.clone()));
        counters
    }

    fn now(&self) -> (u64, u64) {
        (
            self.steps.load(Ordering::Relaxed),
            self.commits.load(Ordering::Relaxed),
        )
    }

    /// Runs `run` and adds what it did to `work`.
    fn add<T>(&self, work: &mut Work, run: impl FnOnce() -> T) -> T {
        let ((steps, commits), started) = (self.now(), Instant::now());
        let result = run();
        work.time += started.elapsed();
        let (steps_now, commits_now) = self.now();
        work.steps += steps_now - steps;
        work.commits += commits_now - commits;
        result
    }
}

impl Drop for Counters {
    fn drop(&mut self) {
        zmail_store::count_vm_steps_on_this_thread(None);
        zmail_store::count_commits_on_this_thread(None);
    }
}

/// Runs the window's tasks until none is ready, one at a time, every
/// ready background task before the next foreground one, adding what
/// each side ran to `split`.
fn run_tasks(cx: &VisualTestContext, counters: &Counters, split: &mut Split) {
    loop {
        if counters.add(&mut split.background, || cx.dispatcher.tick(true)) {
            continue;
        }
        if !counters.add(&mut split.ui, || cx.dispatcher.tick(false)) {
            break;
        }
    }
}

/// A change the window makes, as the user makes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Read,
    Flag,
    Archive,
    Delete,
    Spam,
    /// The first this many conversations selected, then moved to Spam.
    SpamBatch(usize),
}

/// What a change did.
struct Outcome {
    split: Split,
    /// The list (and, for one conversation, the reader) showed the change
    /// before any task ran: in the frame it was made in.
    shown_at_once: bool,
    /// The store has the change once the tasks have run.
    written: bool,
}

/// Opens the window on an Inbox of `conversations` one-message
/// conversations (every body stored) beside an empty Archive, Trash and
/// Spam, opens the third conversation (or selects the first `n` for a
/// batch), makes `change` with the action the key binding or menu
/// dispatches, and runs what that set off.
fn making(conversations: usize, change: Change) -> Outcome {
    let mut cx = TestAppContext::build(TestDispatcher::new(0), None);
    let spec = SyntheticMailboxSpec {
        mailbox_count: 1,
        threads_per_mailbox: conversations,
        messages_per_thread: 1,
        average_body_bytes: 200,
    };
    let mut snapshot = spec.snapshot(7, 1);
    snapshot.mailboxes[0].name = "INBOX".to_owned();
    snapshot.mailboxes[0].role = Some("inbox".to_owned());
    for (name, role) in [("Archive", "archive"), ("Trash", "trash"), ("Spam", "junk")] {
        snapshot.mailboxes.push(MailboxSnapshot {
            name: name.to_owned(),
            role: Some(role.to_owned()),
            ..Default::default()
        });
    }
    let (view, cx, harness) = open_workspace_with(
        &mut cx,
        Setup::Account,
        |_| InitialView::Inbox,
        |store| {
            let account_id = store.list_accounts().expect("the accounts load")[0].id;
            store
                .replace_account_snapshot(account_id, &snapshot)
                .expect("the mail is stored");
        },
    );
    let store = harness.store.clone();
    let account_id = store.list_accounts().expect("the accounts load")[0].id;
    let role = |role: &str| {
        store
            .mailbox_id_by_role(account_id, role)
            .expect("the mailbox lookup works")
            .expect("the mailbox exists")
    };
    let (inbox, archive, trash, spam) =
        (role("inbox"), role("archive"), role("trash"), role("junk"));
    cx.simulate_resize(gpui::size(
        gpui::px(crate::styles::WINDOW_WIDTH),
        gpui::px(crate::styles::WINDOW_HEIGHT),
    ));
    view.update(cx, |view, cx| view.select_mailbox(inbox, cx));
    cx.run_until_parked();
    let list = cx.read_entity(&view, |view, _| view.message_list.clone());

    let selected: Vec<i64> = match change {
        Change::SpamBatch(n) => store
            .list_threads(inbox, 0..n)
            .expect("the Inbox lists")
            .into_iter()
            .map(|thread| thread.id)
            .collect(),
        _ => vec![store.list_threads(inbox, 2..3).expect("the Inbox lists")[0].id],
    };
    let thread = selected[0];
    view.update(cx, |view, cx| view.select_thread(thread, inbox, cx));
    view.update_in(cx, |view, window, cx| {
        view.focus_pane(Pane::MessageList, window, cx)
    });
    cx.run_until_parked();
    if selected.len() > 1 {
        let thread_ids = selected.clone();
        list.update(cx, |_, cx| {
            cx.emit(MessageListEvent::SelectThreads {
                thread_ids,
                thread_id: thread,
                mailbox_id: inbox,
            })
        });
        cx.run_until_parked();
    }
    let row = |cx: &mut VisualTestContext| {
        cx.read_entity(&list, |list, _| {
            list.cached_row(thread)
                .map(|row| (row.unread_count > 0, row.is_flagged))
        })
    };
    let (unread, flagged) = row(cx).expect("the list shows the conversation");
    let listed_before = cx.read_entity(&list, |list, _| {
        list.state()
            .mailbox
            .as_ref()
            .map(|mailbox| mailbox.total_threads)
    });

    let counters = Counters::start();
    let mut split = Split::default();
    let action: Box<dyn gpui::Action> = match change {
        Change::Read => ToggleRead.boxed_clone(),
        Change::Flag => ToggleFlag.boxed_clone(),
        Change::Archive => Archive.boxed_clone(),
        Change::Delete => Delete.boxed_clone(),
        Change::Spam | Change::SpamBatch(_) => MoveToMailbox { mailbox_id: spam }.boxed_clone(),
    };
    // The action's handler runs here, on the UI thread, before any task.
    counters.add(&mut split.ui, || {
        cx.update(|window, cx| window.dispatch_action(action, cx))
    });
    let shown_at_once = match change {
        Change::Read => {
            row(cx) == Some((!unread, flagged))
                && view.update(cx, |view, _| {
                    view.selected_thread_view()
                        .is_some_and(|open| (open.unread_count > 0) == !unread)
                })
        }
        Change::Flag => {
            row(cx) == Some((unread, !flagged))
                && view.update(cx, |view, _| {
                    view.selected_thread_view()
                        .is_some_and(|open| open.is_flagged == !flagged)
                })
        }
        Change::Archive | Change::Delete | Change::Spam | Change::SpamBatch(_) => {
            let (page, total) = cx.read_entity(&list, |list, _| {
                (
                    list.cached_page().1,
                    list.state()
                        .mailbox
                        .as_ref()
                        .map(|mailbox| mailbox.total_threads),
                )
            });
            selected.iter().all(|id| !page.contains(id))
                && selected_thread(&view, cx).is_some_and(|open| !selected.contains(&open))
                && total == listed_before.map(|total| total - selected.len())
        }
    };
    run_tasks(cx, &counters, &mut split);
    drop(counters);

    let state = |thread_id: i64| {
        store
            .thread_state(thread_id)
            .expect("the state reads")
            .expect("the conversation exists")
    };
    let written = match change {
        Change::Read => state(thread).is_read() == unread,
        Change::Flag => state(thread).is_flagged() == !flagged,
        Change::Archive => state(thread).mailbox_id == archive,
        Change::Delete => state(thread).mailbox_id == trash,
        Change::Spam | Change::SpamBatch(_) => selected
            .iter()
            .all(|thread_id| state(*thread_id).mailbox_id == spam),
    };
    Outcome {
        split,
        shown_at_once,
        written,
    }
}

/// Every change the window makes to one conversation shows in its frame
/// and is written by the background writer: the UI thread commits
/// nothing.
#[test]
fn every_change_is_written_off_the_ui_thread() {
    for change in [
        Change::Read,
        Change::Flag,
        Change::Archive,
        Change::Delete,
        Change::Spam,
    ] {
        let outcome = making(1_000, change);
        println!("{change:?}: {:?}", outcome.split);
        assert!(
            outcome.shown_at_once,
            "{change:?} shows in the list and the reader before any task runs"
        );
        assert!(outcome.written, "{change:?} is written");
        assert_eq!(
            outcome.split.ui.commits, 0,
            "{change:?} writes nothing on the UI thread"
        );
        assert!(
            outcome.split.background.commits > 0,
            "{change:?} is written in the background"
        );
    }
}

/// A select-all of 500 conversations moved to Spam: the rows leave the
/// list in the change's frame, nothing is written on the UI thread, and
/// what the UI thread runs does not grow with the mailbox. The writer
/// writes it in several transactions. (A Spam move does about 2 ms of
/// address-history work per conversation at a million conversations: a
/// second of work that used to hold up the window.)
#[test]
fn a_batch_of_500_into_spam_is_written_off_the_ui_thread() {
    let small = making(1_000, Change::SpamBatch(500));
    let large = making(10_000, Change::SpamBatch(500));
    println!(
        "1,000 conversations: {:?}\n10,000 conversations: {:?}",
        small.split, large.split
    );
    for (size, outcome) in [("1,000", &small), ("10,000", &large)] {
        assert!(
            outcome.shown_at_once,
            "at {size} conversations, the 500 leave the list before any task runs"
        );
        assert!(
            outcome.written,
            "at {size} conversations, the 500 are in Spam"
        );
        assert_eq!(
            outcome.split.ui.commits, 0,
            "at {size} conversations, the UI thread writes nothing"
        );
        assert!(
            outcome.split.background.commits >= 3,
            "at {size} conversations, the writer commits in several transactions: {}",
            outcome.split.background.commits
        );
    }
    assert!(
        large.split.ui.steps <= small.split.ui.steps * 3 / 2,
        "the UI thread's part of the batch does not grow with the mailbox: {} VM steps at \
         1,000 conversations, {} at 10,000",
        small.split.ui.steps,
        large.split.ui.steps
    );
    // The measure sees the writes: they moved, they did not go.
    assert!(
        large.split.background.steps > large.split.ui.steps,
        "the writer's work is in the background: {:?}",
        large.split
    );
}

/// Dispatches `action` to the focused window, as a key binding does,
/// without running any task.
fn dispatch(action: &dyn gpui::Action, cx: &mut VisualTestContext) {
    let action = action.boxed_clone();
    cx.update(|window, cx| window.dispatch_action(action, cx));
}

/// Opens [`Setup::Mail`] on the Inbox with its first conversation open
/// and the list focused.
fn open_mail(
    cx: &mut TestAppContext,
) -> (
    gpui::Entity<WorkspaceView>,
    &mut VisualTestContext,
    super::Harness,
) {
    let (view, cx, harness) = open_workspace_with(cx, Setup::Mail, |_| InitialView::Inbox, |_| {});
    let inbox = harness.inbox_id.expect("an Inbox");
    view.update(cx, |view, cx| {
        view.select_mailbox(inbox, cx);
        view.select_thread(harness.threads[0], inbox, cx);
    });
    view.update_in(cx, |view, window, cx| {
        view.focus_pane(Pane::MessageList, window, cx)
    });
    cx.run_until_parked();
    (view, cx, harness)
}

/// The rows the list caches, and its total.
fn listed(view: &gpui::Entity<WorkspaceView>, cx: &mut VisualTestContext) -> (Vec<i64>, usize) {
    cx.read_entity(view, |view, cx| {
        let list = view.message_list.read(cx);
        (
            list.cached_page().1,
            list.state()
                .mailbox
                .as_ref()
                .map_or(0, |mailbox| mailbox.total_threads),
        )
    })
}

/// Changes made faster than they are written apply in order: a toggle
/// reads what the change before it left (the flag is off again), and an
/// Undo pressed before the change it undoes has been written undoes it.
#[gpui::test]
fn changes_land_in_the_order_they_were_made(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_mail(cx);
    let (first, second) = (harness.threads[0], harness.threads[1]);
    let flagged = |thread_id: i64| {
        harness
            .store
            .thread_state(thread_id)
            .expect("the state reads")
            .expect("the conversation exists")
            .is_flagged()
    };

    dispatch(&ToggleFlag, cx);
    dispatch(&ToggleFlag, cx);
    assert!(
        !view.update(cx, |view, _| view
            .selected_thread_view()
            .expect("open")
            .is_flagged),
        "the second toggle saw the first: the flag is off again"
    );
    dispatch(&Archive, cx);
    assert_eq!(selected_thread(&view, cx), Some(second));
    dispatch(&Undo, cx);
    assert!(!flagged(first), "nothing is written before the tasks run");
    assert_eq!(
        super::mailbox_of(&harness, first),
        harness.inbox_id,
        "nothing is written before the tasks run"
    );

    cx.run_until_parked();
    assert!(!flagged(first), "flagged, then unflagged");
    assert_eq!(
        super::mailbox_of(&harness, first),
        harness.inbox_id,
        "archived, then undone"
    );
    assert_eq!(listed(&view, cx), (harness.threads.clone(), 3));
    assert_eq!(
        selected_thread(&view, cx),
        Some(first),
        "the undo selects it"
    );
    assert!(
        toasts(&view, cx).contains(&"Undone: Conversation archived".to_owned()),
        "{:?}",
        toasts(&view, cx)
    );
    let undo_left = view.read_with(cx, |view, cx| view.mail_actions.read(cx).undo_entries());
    assert_eq!(
        undo_left
            .iter()
            .map(|entry| entry.label.as_str())
            .collect::<Vec<_>>(),
        ["Conversation flagged", "Flag removed"]
    );
}

/// A change whose write fails is taken back: the conversation is listed
/// and open again, as the store still has it, and the error shows. Here
/// a sync removed the Archive (gone on the server) after the user
/// archived and before the write.
#[gpui::test]
fn a_change_whose_write_fails_is_taken_back(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_mail(cx);
    let first = harness.threads[0];
    dispatch(&Archive, cx);
    assert_eq!(listed(&view, cx).1, 2, "the archive shows at once");
    assert_eq!(selected_thread(&view, cx), Some(harness.threads[1]));

    let account_id = harness.store.list_accounts().expect("the accounts load")[0].id;
    let store = harness.store.clone();
    thread::spawn(move || {
        let mailbox = |name: &str, role: &str, threads| MailboxSnapshot {
            name: name.to_owned(),
            role: Some(role.to_owned()),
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
                        mailbox("Inbox", "inbox", (0..3).map(thread_snapshot).collect()),
                        mailbox("Trash", "trash", Vec::new()),
                    ],
                },
            )
            .expect("the sync writes");
    })
    .join()
    .expect("the sync thread finishes");

    cx.run_until_parked();
    assert_eq!(super::mailbox_of(&harness, first), harness.inbox_id);
    assert_eq!(listed(&view, cx), (harness.threads.clone(), 3));
    assert_eq!(
        selected_thread(&view, cx),
        Some(first),
        "the selection is back"
    );
    let error = cx.read_entity(&view, |view, _| view.store_error.clone());
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains("archive")),
        "the error shows: {error:?}"
    );
}

/// A refresh that reads the store before a change has been written does
/// not show the old state again: one on the UI thread (opening a folder
/// does this), and the periodic one, whose background read began before
/// the change was made. Checked after every task until the change lands.
#[gpui::test]
fn a_refresh_before_the_write_lands_does_not_show_the_old_state(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_mail(cx);
    let first = harness.threads[0];
    let archive = harness.archive_id.expect("an Archive");
    let archived_count = |view: &gpui::Entity<WorkspaceView>, cx: &mut VisualTestContext| {
        cx.read_entity(view, |view, _| {
            view.all_mailboxes
                .iter()
                .find(|mailbox| mailbox.id == archive)
                .map(|mailbox| mailbox.total_threads)
        })
    };

    // The periodic refresh starts, and its read waits in the background.
    cx.dispatcher
        .scheduler()
        .clock()
        .advance(Duration::from_secs(5));
    while !cx.read_entity(&view, |view, _| view.refresh_reading()) {
        assert!(cx.dispatcher.tick(false), "the periodic refresh starts");
    }
    dispatch(&Archive, cx);
    view.update(cx, |view, cx| view.refresh_from_store(cx));
    let shows_the_archive = |cx: &mut VisualTestContext| {
        let (rows, total) = listed(&view, cx);
        !rows.contains(&first) && total == 2 && archived_count(&view, cx) == Some(1)
    };
    assert!(shows_the_archive(cx), "a refresh on the UI thread");
    loop {
        let ran = cx.dispatcher.tick(true) || cx.dispatcher.tick(false);
        assert!(shows_the_archive(cx), "after every task");
        if !ran {
            break;
        }
    }
    assert_eq!(super::mailbox_of(&harness, first), Some(archive));
}

/// Quitting with changes still queued writes them before the app exits.
#[gpui::test]
fn quitting_writes_the_changes_still_queued(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_mail(cx);
    let (first, second) = (harness.threads[0], harness.threads[1]);
    dispatch(&Archive, cx);
    dispatch(&ToggleFlag, cx);
    assert_eq!(selected_thread(&view, cx), Some(second));
    assert_eq!(super::mailbox_of(&harness, first), harness.inbox_id);

    cx.quit();
    assert_eq!(super::mailbox_of(&harness, first), harness.archive_id);
    assert!(
        harness
            .store
            .thread_state(second)
            .expect("the state reads")
            .expect("the conversation exists")
            .is_flagged()
    );
}

/// A sync that writes while a batch waits to be written: both stand. The
/// window shows the batch at once and the sync's new conversation once
/// the batch has landed.
#[gpui::test]
fn a_sync_writing_while_a_batch_waits_keeps_both(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_mail(cx);
    let list = cx.read_entity(&view, |view, _| view.message_list.clone());
    let inbox = harness.inbox_id.expect("an Inbox");
    let thread_ids = harness.threads.clone();
    let first = thread_ids[0];
    list.update(cx, |_, cx| {
        cx.emit(MessageListEvent::SelectThreads {
            thread_ids,
            thread_id: first,
            mailbox_id: inbox,
        })
    });
    cx.run_until_parked();
    dispatch(&Archive, cx);
    assert_eq!(
        listed(&view, cx),
        (Vec::new(), 0),
        "the batch shows at once"
    );

    let account_id = harness.store.list_accounts().expect("the accounts load")[0].id;
    let store = harness.store.clone();
    thread::spawn(move || {
        let mailbox = |name: &str, role: &str, threads| MailboxSnapshot {
            name: name.to_owned(),
            role: Some(role.to_owned()),
            threads,
            ..Default::default()
        };
        let mut threads: Vec<_> = (0..3).map(thread_snapshot).collect();
        let mut newest = thread_snapshot(3);
        newest.remote_thread_id = "thread-new".to_owned();
        newest.latest_message_at = "2030-01-01T00:00:00Z".to_owned();
        for message in &mut newest.messages {
            message.remote_id = "message-new".to_owned();
            message.received_at = newest.latest_message_at.clone();
        }
        threads.push(newest);
        store
            .replace_account_snapshot(
                account_id,
                &AccountSyncSnapshot {
                    checkpoint: "test".to_owned(),
                    detail: "test".to_owned(),
                    identities: None,
                    mailboxes: vec![
                        mailbox("Inbox", "inbox", threads),
                        mailbox("Archive", "archive", Vec::new()),
                        mailbox("Trash", "trash", Vec::new()),
                    ],
                },
            )
            .expect("the sync writes");
    })
    .join()
    .expect("the sync thread finishes");

    cx.run_until_parked();
    for thread_id in &harness.threads {
        assert_eq!(super::mailbox_of(&harness, *thread_id), harness.archive_id);
    }
    let newest = harness
        .store
        .list_threads(inbox, 0..10)
        .expect("the Inbox lists");
    assert_eq!(newest.len(), 1, "the sync's conversation is in the Inbox");
    assert_eq!(listed(&view, cx), (vec![newest[0].id], 1));
}
