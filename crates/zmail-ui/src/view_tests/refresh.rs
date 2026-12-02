//! The workspace's periodic store refresh (every 5 s), which is how mail a
//! sync writes shows up. It reads the sidebar's counts, the open
//! conversation and the list's rows again; at a million conversations
//! that took about 110 ms, mostly counting Flagged, and held up a frame
//! every 5 s (#625). The reads now run on a background thread, and the
//! window applies what they found.
//!
//! The test dispatcher runs background tasks on the test's thread too, so
//! [`advance_clock_split`] runs the window's tasks one at a time and
//! counts, for each side, the SQLite virtual machine steps they ran: a
//! measure of the work on the UI thread that does not depend on the
//! machine.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use gpui::{Action as _, AppContext as _, TestAppContext, TestDispatcher, VisualTestContext};
use zmail_core::{AccountSyncSnapshot, MailboxSelection, MailboxSnapshot, VirtualMailbox};
use zmail_test_support::SyntheticMailboxSpec;

use super::{Setup, open_workspace_with, thread_snapshot};
use crate::actions::{ToggleFlag, ToggleRead};
use crate::pane::Pane;
use crate::{InitialView, ListMode, WorkspaceView};

/// What [`advance_clock_split`] ran on each side.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Split {
    /// Foreground tasks: the UI thread, in the app.
    pub(super) foreground: Side,
    /// Background tasks: the background executor's threads, in the app.
    pub(super) background: Side,
}

/// The work one side of [`Split`] ran.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Side {
    pub(super) time: Duration,
    /// SQLite VM steps, when the caller counts them.
    pub(super) steps: u64,
}

impl Side {
    fn add(&mut self, started: Instant, steps_before: u64, steps: Option<&AtomicU64>) {
        self.time += started.elapsed();
        self.steps += steps.map_or(0, |steps| steps.load(Ordering::Relaxed)) - steps_before;
    }
}

/// Moves the test clock on by `by` and runs the window's tasks until none
/// is ready, as `advance_clock` and `run_until_parked` do, but one at a
/// time, every ready background task before the next foreground one, and
/// says what each side ran: its time, and the store's VM steps if `steps`
/// counts them (`count_vm_steps_on_this_thread`).
pub(super) fn advance_clock_split(
    by: Duration,
    cx: &VisualTestContext,
    steps: Option<&AtomicU64>,
) -> Split {
    // Only the clock: `advance_clock` would run the timers' tasks itself.
    cx.dispatcher.scheduler().clock().advance(by);
    let count = || steps.map_or(0, |steps| steps.load(Ordering::Relaxed));
    let mut split = Split::default();
    loop {
        let (started, before) = (Instant::now(), count());
        if cx.dispatcher.tick(true) {
            split.background.add(started, before, steps);
            continue;
        }
        let (started, before) = (Instant::now(), count());
        if !cx.dispatcher.tick(false) {
            break;
        }
        split.foreground.add(started, before, steps);
    }
    split
}

/// Opens the window on an Inbox of `conversations` one-message
/// conversations (one in twenty flagged), lets the periodic refresh run
/// once, and returns what it ran on each side.
fn periodic_refresh_in(conversations: usize) -> Split {
    let mut cx = TestAppContext::build(TestDispatcher::new(0), None);
    let spec = SyntheticMailboxSpec {
        mailbox_count: 1,
        threads_per_mailbox: conversations,
        messages_per_thread: 1,
        average_body_bytes: 200,
    };
    let mut snapshot = spec.snapshot(7, 0);
    snapshot.mailboxes[0].name = "INBOX".to_owned();
    snapshot.mailboxes[0].role = Some("inbox".to_owned());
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
    let account_id = harness.store.list_accounts().expect("the accounts load")[0].id;
    let inbox = harness
        .store
        .mailbox_id_by_role(account_id, "inbox")
        .expect("the mailbox lookup works")
        .expect("the Inbox exists");
    view.update(cx, |view, cx| view.select_mailbox(inbox, cx));
    cx.run_until_parked();

    let steps = Arc::new(AtomicU64::new(0));
    zmail_store::count_vm_steps_on_this_thread(Some(steps.clone()));
    let split = advance_clock_split(Duration::from_secs(5), cx, Some(&steps));
    zmail_store::count_vm_steps_on_this_thread(None);
    split
}

/// The periodic refresh reads the store on a background thread: what it
/// runs on the UI thread is the same in an Inbox of 1,000 conversations
/// and one of 20,000, while its reads, which grow with the mailbox (the
/// Flagged count walks every flagged conversation), run in the
/// background.
#[test]
fn the_periodic_refresh_reads_the_store_off_the_ui_thread() {
    let small = periodic_refresh_in(1_000);
    let large = periodic_refresh_in(20_000);
    println!("1,000 conversations: {small:?}\n20,000 conversations: {large:?}");

    assert!(
        large.foreground.steps <= small.foreground.steps * 3 / 2,
        "the UI thread's part does not grow with the mailbox: {} VM steps at 1,000 \
         conversations, {} at 20,000",
        small.foreground.steps,
        large.foreground.steps
    );
    assert!(
        large.foreground.steps < 2_000,
        "the UI thread reads next to nothing: {} VM steps",
        large.foreground.steps
    );
    // The measure sees the reads: they moved, they did not go.
    assert!(
        large.background.steps > small.background.steps * 5,
        "the background reads grow with the mailbox: {} VM steps at 1,000 \
         conversations, {} at 20,000",
        small.background.steps,
        large.background.steps
    );
}

/// What a change ran on each side, and the sidebar's Flagged count before
/// and after it, with the store's.
struct Change {
    split: Split,
    /// The flagged conversation shows flagged in the list and the reader
    /// before any task ran: in the frame the change was made in.
    shown_at_once: bool,
    sidebar_before: usize,
    sidebar_after: usize,
    store_after: usize,
}

/// Opens the window on an Inbox of `conversations` one-message
/// conversations (one in twenty flagged), opens an unread conversation
/// that is not flagged, flags it with Toggle Flag, as the key binding
/// does, and runs what that set off.
fn flagging_in(conversations: usize) -> Change {
    let mut cx = TestAppContext::build(TestDispatcher::new(0), None);
    let spec = SyntheticMailboxSpec {
        mailbox_count: 1,
        threads_per_mailbox: conversations,
        messages_per_thread: 1,
        average_body_bytes: 200,
    };
    // Every body stored, so opening the conversation never asks the
    // server for it. A body download runs on the sync service's own
    // thread, outside the test dispatcher, and its failure refreshes the
    // window when it arrives: inside the measured change or after it, as
    // the thread's timing fell, which doubled or halved what the change
    // seemed to run on each side (CI, 2026-12-01).
    let mut snapshot = spec.snapshot(7, 1);
    snapshot.mailboxes[0].name = "INBOX".to_owned();
    snapshot.mailboxes[0].role = Some("inbox".to_owned());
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
    let inbox = store
        .mailbox_id_by_role(account_id, "inbox")
        .expect("the mailbox lookup works")
        .expect("the Inbox exists");
    view.update(cx, |view, cx| view.select_mailbox(inbox, cx));
    cx.run_until_parked();
    let thread = store
        .list_threads(inbox, 0..60)
        .expect("the Inbox lists")
        .into_iter()
        .find(|thread| thread.unread_count > 0 && !thread.is_flagged)
        .expect("an unread conversation that is not flagged")
        .id;
    assert_eq!(
        store
            .messages_missing_bodies(thread)
            .expect("the bodies read"),
        Some(Vec::new()),
        "opening the conversation downloads nothing"
    );
    view.update(cx, |view, cx| view.select_thread(thread, inbox, cx));
    view.update_in(cx, |view, window, cx| {
        view.focus_pane(Pane::MessageList, window, cx)
    });
    cx.run_until_parked();
    let sidebar_flagged = |cx: &mut VisualTestContext| {
        cx.read_entity(&view, |view, cx| {
            view.sidebar.read(cx).state().flagged_unread
        })
    };
    let sidebar_before = sidebar_flagged(cx);

    let steps = Arc::new(AtomicU64::new(0));
    zmail_store::count_vm_steps_on_this_thread(Some(steps.clone()));
    // The action's handler, the store write and the refresh after it run
    // here, on the UI thread, before any task. (`dispatch_action` would
    // run every task, background ones included, on this thread.)
    let started = Instant::now();
    cx.update(|window, cx| window.dispatch_action(ToggleFlag.boxed_clone(), cx));
    let mut split = Split::default();
    split.foreground.add(started, 0, Some(&steps));
    // Reading the open conversation here is the read the reader makes
    // when it next draws (it is cached), so it counts as the frame's.
    let shown_at_once = view.update(cx, |view, cx| {
        let listed = view
            .message_list
            .read(cx)
            .cached_row(thread)
            .is_some_and(|row| row.is_flagged);
        let read = view
            .selected_thread_view()
            .is_some_and(|open| open.id == thread && open.is_flagged);
        listed && read
    });
    let rest = advance_clock_split(Duration::ZERO, cx, Some(&steps));
    zmail_store::count_vm_steps_on_this_thread(None);
    split.foreground.time += rest.foreground.time;
    split.foreground.steps += rest.foreground.steps;
    split.background = rest.background;

    Change {
        split,
        shown_at_once,
        sidebar_before,
        sidebar_after: sidebar_flagged(cx),
        store_after: store
            .selection_counts(&MailboxSelection::Virtual(VirtualMailbox::Flagged))
            .expect("Flagged counts")
            .unread_threads,
    }
}

/// A change shows in its own frame, and the sidebar's counts, which read
/// every flagged conversation (and every reminder), follow from a
/// background read (#633): what Toggle Flag runs on the UI thread is the
/// same in an Inbox of 1,000 conversations and one of 20,000, and the
/// sidebar's Flagged count still moves.
#[test]
fn a_change_reads_the_sidebar_counts_off_the_ui_thread() {
    let small = flagging_in(1_000);
    let large = flagging_in(20_000);
    println!(
        "1,000 conversations: {:?}\n20,000 conversations: {:?}",
        small.split, large.split
    );
    for (size, change) in [("1,000", &small), ("20,000", &large)] {
        assert!(
            change.shown_at_once,
            "at {size} conversations, the list and the reader show the flag at once"
        );
        assert_eq!(
            (change.sidebar_after, change.store_after),
            (change.sidebar_before + 1, change.sidebar_before + 1),
            "at {size} conversations, the sidebar counts the newly flagged unread conversation"
        );
    }
    assert!(
        large.split.foreground.steps <= small.split.foreground.steps * 3 / 2,
        "the UI thread's part of a change does not grow with the mailbox: {} VM steps at \
         1,000 conversations, {} at 20,000",
        small.split.foreground.steps,
        large.split.foreground.steps
    );
    // The measure sees the count: it moved, it did not go.
    assert!(
        large.split.background.steps > small.split.background.steps * 5,
        "the sidebar's counts grow with the mailbox: {} VM steps at 1,000 conversations, \
         {} at 20,000",
        small.split.background.steps,
        large.split.background.steps
    );
}

/// What marking a conversation read deep in the list ran on each side,
/// and whether the list showed it at once and kept its page.
struct DeepChange {
    split: Split,
    /// The row shows read in the list before any task ran.
    shown_at_once: bool,
    /// The list's cached page after the change: where it starts, its rows,
    /// and the rows the store has there.
    page: (usize, Vec<i64>),
    store_page: Vec<i64>,
}

/// Opens the window on an Inbox of 20,000 one-message conversations,
/// scrolls the list to `row`, opens the conversation there, marks it read
/// (or unread) with Toggle Read, as the window does after the mark-read
/// delay and as the key binding does, and runs what that set off.
fn marking_read_at(row: usize) -> DeepChange {
    let mut cx = TestAppContext::build(TestDispatcher::new(0), None);
    let spec = SyntheticMailboxSpec {
        mailbox_count: 1,
        threads_per_mailbox: 20_000,
        messages_per_thread: 1,
        average_body_bytes: 200,
    };
    // Every body stored, as `flagging_in` does: opening the conversation
    // would otherwise ask the sync service for its body, and the refresh
    // after that download would land inside the measured change.
    let mut snapshot = spec.snapshot(7, 1);
    snapshot.mailboxes[0].name = "INBOX".to_owned();
    snapshot.mailboxes[0].role = Some("inbox".to_owned());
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
    let inbox = store
        .mailbox_id_by_role(account_id, "inbox")
        .expect("the mailbox lookup works")
        .expect("the Inbox exists");
    cx.simulate_resize(gpui::size(
        gpui::px(crate::styles::WINDOW_WIDTH),
        gpui::px(crate::styles::WINDOW_HEIGHT),
    ));
    view.update(cx, |view, cx| view.select_mailbox(inbox, cx));
    cx.run_until_parked();
    let list = cx.read_entity(&view, |view, _| view.message_list.clone());
    list.update(cx, |list, cx| {
        list.thread_scroll()
            .scroll_to_item_strict(row, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    cx.run_until_parked();
    let thread = store
        .list_threads(inbox, row + 2..row + 3)
        .expect("the Inbox lists")[0]
        .id;
    view.update(cx, |view, cx| view.select_thread(thread, inbox, cx));
    view.update_in(cx, |view, window, cx| {
        view.focus_pane(Pane::MessageList, window, cx)
    });
    cx.run_until_parked();
    let (start, rows) = cx.read_entity(&list, |list, _| list.cached_page());
    assert!(
        start <= row && rows.contains(&thread),
        "the list shows row {row} (its page starts at row {start})"
    );
    let unread_before = cx.read_entity(&list, |list, _| {
        list.cached_row(thread).map(|row| row.unread_count > 0)
    });

    let steps = Arc::new(AtomicU64::new(0));
    zmail_store::count_vm_steps_on_this_thread(Some(steps.clone()));
    let started = Instant::now();
    cx.update(|window, cx| window.dispatch_action(ToggleRead.boxed_clone(), cx));
    let mut split = Split::default();
    split.foreground.add(started, 0, Some(&steps));
    let shown_at_once = cx.read_entity(&list, |list, _| {
        list.cached_row(thread).map(|row| row.unread_count > 0)
    }) == unread_before.map(|unread| !unread);
    let rest = advance_clock_split(Duration::ZERO, cx, Some(&steps));
    zmail_store::count_vm_steps_on_this_thread(None);
    split.foreground.time += rest.foreground.time;
    split.foreground.steps += rest.foreground.steps;
    split.background = rest.background;

    let page = cx.read_entity(&list, |list, _| list.cached_page());
    let store_page = store
        .list_threads(inbox, page.0..page.0 + page.1.len())
        .expect("the Inbox lists")
        .into_iter()
        .map(|row| row.id)
        .collect();
    DeepChange {
        split,
        shown_at_once,
        page,
        store_page,
    }
}

/// The open conversation marked read deep in a large mailbox: the list
/// reads its page again on the UI thread, in the change's frame, and that
/// read finds the page from the anchors it had instead of walking the
/// order index from the top (#660). What it runs on the UI thread is the
/// same at row 2,000 as at row 19,000 of the same Inbox. (Both pages walk
/// up to 999 rows from an anchor, which are every 1,000 rows.)
#[test]
fn a_change_reads_a_deep_page_again_without_walking_to_it() {
    let near_the_top = marking_read_at(2_000);
    let near_the_end = marking_read_at(19_000);
    println!(
        "row 2,000: {:?}\nrow 19,000: {:?}",
        near_the_top.split, near_the_end.split
    );
    for (row, change) in [("2,000", &near_the_top), ("19,000", &near_the_end)] {
        assert!(
            change.shown_at_once,
            "at row {row}, the list shows the change at once"
        );
        assert_eq!(
            change.page.1, change.store_page,
            "at row {row}, the list's page is the rows the store has there"
        );
    }
    assert!(
        near_the_end.split.foreground.steps <= near_the_top.split.foreground.steps * 3 / 2,
        "the UI thread's part of a change does not grow with the row the list shows: {} VM \
         steps at row 2,000, {} at row 19,000",
        near_the_top.split.foreground.steps,
        near_the_end.split.foreground.steps
    );
}

/// What the list shows: its selection and the total it says.
fn listed(
    view: &gpui::Entity<WorkspaceView>,
    cx: &mut VisualTestContext,
) -> Option<(MailboxSelection, usize)> {
    cx.read_entity(view, |view, cx| {
        view.message_list
            .read(cx)
            .state()
            .mailbox
            .as_ref()
            .map(|mailbox| (mailbox.selection, mailbox.total_threads))
    })
}

/// The user opens another folder while the periodic refresh reads the
/// store: what it read no longer fits, so it is dropped, and the folder
/// the user opened stays open.
#[gpui::test]
fn a_periodic_refresh_does_not_undo_a_change_made_while_it_read(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace_with(cx, Setup::Mail, |_| InitialView::Inbox, |_| {});
    let account_id = harness.store.list_accounts().expect("the accounts load")[0].id;
    let (inbox, archive) = (
        harness.inbox_id.expect("an Inbox"),
        harness.archive_id.expect("an Archive"),
    );
    view.update(cx, |view, cx| view.select_mailbox(inbox, cx));
    cx.run_until_parked();

    // The refresh starts, and its read waits in the background.
    cx.dispatcher
        .scheduler()
        .clock()
        .advance(Duration::from_secs(5));
    while !cx.read_entity(&view, |view, _| view.refresh_reading()) {
        assert!(
            cx.dispatcher.tick(false),
            "the periodic refresh reads the store in a background task"
        );
    }
    view.update(cx, |view, cx| view.select_mailbox(archive, cx));
    cx.run_until_parked();

    let archive_listed = Some((
        MailboxSelection::Mailbox {
            account_id,
            mailbox_id: archive,
        },
        0,
    ));
    assert_eq!(listed(&view, cx), archive_listed, "the Archive stays open");
    assert_eq!(
        cx.read_entity(&view, |view, _| (view.selected_mailbox_id, view.list_mode)),
        (Some(archive), ListMode::Mail)
    );
}

/// Mail a sync writes on its own thread shows in the list once the
/// periodic refresh has run, with the counts and the rows read together.
#[gpui::test]
fn mail_a_sync_writes_shows_after_the_periodic_refresh(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace_with(cx, Setup::Mail, |_| InitialView::Inbox, |_| {});
    let inbox = harness.inbox_id.expect("an Inbox");
    let account_id = harness.store.list_accounts().expect("the accounts load")[0].id;
    view.update(cx, |view, cx| view.select_mailbox(inbox, cx));
    cx.run_until_parked();
    let selection = MailboxSelection::Mailbox {
        account_id,
        mailbox_id: inbox,
    };
    assert_eq!(listed(&view, cx), Some((selection, 3)));

    // Four conversations in the Inbox, the newest new, written by another
    // thread as the sync runtime does.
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
        newest.subject = "Fresh off the sync".to_owned();
        newest.latest_message_at = "2030-01-01T00:00:00Z".to_owned();
        for message in &mut newest.messages {
            message.remote_id = "message-new".to_owned();
            message.subject = newest.subject.clone();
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

    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(listed(&view, cx), Some((selection, 4)), "the count moved");
    let newest = harness
        .store
        .list_threads(inbox, 0..1)
        .expect("the Inbox lists")[0]
        .id;
    let (start, rows) = cx.read_entity(&view, |view, cx| view.message_list.read(cx).cached_page());
    assert_eq!(
        (start, rows.first().copied(), rows.len()),
        (0, Some(newest), 4),
        "the list's rows are the new ones, the new conversation first"
    );
}
