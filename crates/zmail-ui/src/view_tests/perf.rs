//! Performance budget runs (UI plan Phase 8 item 5, issues #122 and #137)
//! over a seeded mailbox of 100k conversations.
//!
//! The runs are ignored by default: they seed a large store and only mean
//! something in a release build.
//!
//! ```sh
//! cargo test --release -p zmail-ui --lib performance_budgets -- --ignored --nocapture
//! ```
//!
//! `ZMAIL_PERF_THREADS` sets the Inbox's size (default 100,000; the
//! synthetic mailboxes of #137 are 10,000, 100,000 and 1,000,000).
//! `ZMAIL_PERF_REMINDERS` sets a follow-up reminder on that many Inbox
//! conversations, spread through it (default none; #628 measured 100).
//! `ZMAIL_PERF_REPORT=<dir>` also writes the tables to
//! `<dir>/performance.md` and the numbers to `<dir>/performance.json`.
//! `ZMAIL_PERF_GATE=<factor>` fails the run when a gated median, or for
//! the periodic refresh the worst frame, is over its budget times `factor`
//! (CI uses 5: a gross-regression gate, not the budget).
//! `ZMAIL_PERF_ACTION_GATE=<factor>` fails the run when the median of mark
//! read, flag or archive is over its budget times `factor` (CI's run at a
//! million conversations uses 1, #633). `ZMAIL_PERF_STATISTICS=0` leaves
//! the store without the query planner's statistics, as every store was
//! before #650 (by default they are gathered after seeding, as the app
//! does a minute after it starts). `docs/performance.md` has the budgets
//! and the recorded baseline.
//!
//! # What is measured
//!
//! The real `WorkspaceView` runs in a GPUI test window, as in the other
//! view tests, but with the platform's real text system (cosmic-text on
//! Linux, Core Text on macOS, DirectWrite on Windows) in place of the test
//! platform's no-op one, so text is shaped and glyphs are rasterised as in
//! the app. Every sample is the wall time of one step on the main thread:
//! the event or action, its handlers and store reads, then one window frame
//! (render, layout, prepaint and paint into the scene), until the executor
//! is idle. That is the CPU side of a frame. It leaves out what the test
//! platform has no part in: the GPU drawing the scene, presenting it, and
//! the platform's event delivery. A sample is therefore a lower bound on
//! the time to a visible change, not a frame rate.
//!
//! The store is seeded once, on disk in a temporary directory, with its
//! key in a keychain of files there ([`FileKeychain`]), then closed.
//!
//! - **Planner statistics** (reported, not gated, #650): the app gathers
//!   them on a background thread (`LocalStore::optimize`); the first run
//!   on the seeded store analyses every table, an index per write
//!   transaction (the longest is reported too), and five more find
//!   nothing to do. Every measurement after it runs with the statistics.
//! - **Cold start** (reported, not gated): [`cold_start_child`] in a fresh
//!   process of this test binary, five times: unlocking the store as the
//!   app does (`LocalStore::unlock`), the sync service, the keymaps, then
//!   the workspace window until its first frame shows the Inbox's rows.
//! - **Memory at idle** (reported, Linux only): the same processes'
//!   resident set once that frame is drawn and the first periodic refresh
//!   has run.
//! - **List scroll** (budget 8.3 ms, a 120 Hz frame): one scroll-wheel
//!   event of 64 px over the thread list (about 7,700 px/s at 120 Hz),
//!   flicking near the top, the middle and the end of the Inbox; and a far
//!   jump per frame, as dragging the scrollbar does (budget 16.7 ms, a
//!   60 Hz frame, #242).
//! - **Actions** (budget 100 ms): Archive, Toggle Flag, Toggle Read and
//!   Select Next (which opens the next conversation) dispatched as the key
//!   bindings do, opening a folder from the sidebar (the mailbox switch),
//!   and a keystroke in the search field. The four dispatched actions time
//!   the UI thread only (since #633): the change shows in that frame, and
//!   the sidebar's counts it sets off are read in the background, which is
//!   reported on its own row. The keystroke shows in the field
//!   in its own frame; the results follow after the deliberate
//!   `SEARCH_DEBOUNCE` pause, so the results row times only the work after
//!   the pause. A short last word waits for a longer pause (#670), so
//!   those keystrokes read nothing at the debounce. Since #629 the store
//!   write of a change runs on a background writer too, on the same row
//!   as the reads after it; and a selection of 500 conversations moved to
//!   Spam is timed the same way, three times.
//! - **Reader open** (budget 100 ms): opening a conversation of 100 unread
//!   messages (all expanded), one with a 1 MB HTML body, and one with 60
//!   attachments; then 240 scroll-wheel frames down the 1 MB body
//!   (budget 8.3 ms), which the reader lays out a chunk at a time.
//! - **Scroll during sync** (budget 8.3 ms): ten seconds of
//!   scroll-wheel frames in the middle of the Inbox, the test clock moving
//!   a frame each so the workspace's periodic store refresh runs as in the
//!   app, first with nothing else running, then while another thread
//!   writes Proton-shaped stretches of 1,024 messages into the account
//!   back to back, as a sync catching up does. These frames time the UI
//!   thread only: the test dispatcher runs background tasks on the test's
//!   thread too, so they are run and timed apart
//!   ([`advance_clock_split`]).
//!   The worst frame of the scroll with nothing else running is gated
//!   (#660): the open conversation is marked read during it, and the list
//!   then reads its page, deep in the Inbox, again. The frames while a
//!   sync writes are reported only.
//! - **Periodic refresh** (budget 8.3 ms): the frames of those scrolls
//!   that the workspace's periodic store refresh landed in, on the UI
//!   thread, and the refresh's reads on the background thread (#625). The
//!   worst frame with nothing else running is gated; the ones while a
//!   sync writes are reported, as the frame then also draws the new mail.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui::{
    AppContext as _, Entity, Modifiers, Pixels, Point, ScrollDelta, ScrollEvent, ScrollSource,
    ScrollStrategy, TestAppContext, TestDispatcher, TouchPhase, VisualTestContext, point, px, size,
};
use zmail_core::{AccountSyncSnapshot, MailboxSnapshot};
use zmail_security::{InMemorySecretStore, Keychain, SecretStore, Zeroizing};
use zmail_store::LocalStore;
use zmail_sync::SyncService;
use zmail_test_support::{
    PROTON_STRETCH_MESSAGES, STRESS_ATTACHMENTS_SUBJECT, STRESS_HTML_SUBJECT, STRESS_LONG_SUBJECT,
    SyntheticMailboxSpec, proton_mirror_stretch, reader_stress_threads,
};

use super::refresh::advance_clock_split;
use super::{
    Setup, harness_on, insert_work_account, open_harness_window, open_workspace_with,
    test_bootstrap,
};
use crate::actions::{Archive, FocusSearch, SelectNext, ToggleFlag, ToggleRead};
use crate::pane::Pane;
use crate::search::SEARCH_DEBOUNCE;
use crate::styles::{MESSAGE_LIST_WIDTH, SIDEBAR_WIDTH, WINDOW_HEIGHT, WINDOW_WIDTH};
use crate::{InitialView, WorkspaceView};

/// A 120 Hz frame.
const FRAME_BUDGET: Duration = Duration::from_micros(8_333);
/// A 60 Hz frame: dragging the scrollbar (#242, decided 2026-11-30).
/// Each drag frame lands on rows never drawn before; the wheel and the
/// keyboard keep the 120 Hz budget.
const DRAG_BUDGET: Duration = Duration::from_micros(16_667);
/// From an action to the visible change.
const ACTION_BUDGET: Duration = Duration::from_millis(100);
/// From starting to the first painted list: #137's proposal, not agreed.
const COLD_START_BUDGET: Duration = Duration::from_millis(500);

/// Cold starts measured, each in its own process.
const COLD_STARTS: usize = 5;
/// The environment variable that hands [`cold_start_child`] the seeded
/// store's directory.
const COLD_START_DIR: &str = "ZMAIL_PERF_COLD_START";
/// Starts the line [`cold_start_child`] reports its numbers on.
const COLD_START_LINE: &str = "zmail-perf-cold-start ";

/// The measurements `ZMAIL_PERF_ACTION_GATE` holds to their budget.
const CHANGE_ACTIONS: [&str; 4] = [
    "mark read / unread (Toggle Read)",
    "flag / unflag (Toggle Flag)",
    "archive (Archive)",
    SPAM_BATCH,
];

/// The batch measurement (#629): a selection of [`SPAM_BATCH_SIZE`]
/// conversations moved to Spam.
const SPAM_BATCH: &str = "move 500 selected to Spam (Move To…)";
const SPAM_BATCH_SIZE: usize = 500;

/// Timings of one measurement.
struct Samples {
    name: String,
    /// `None` for a part of a measurement, which has no budget of its own.
    budget: Option<Duration>,
    times: Vec<Duration>,
}

impl Samples {
    fn new(name: impl Into<String>, budget: Duration) -> Self {
        Self {
            name: name.into(),
            budget: Some(budget),
            times: Vec::new(),
        }
    }

    fn without_budget(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            budget: None,
            times: Vec::new(),
        }
    }

    /// Times `step` and records it.
    fn time<T>(&mut self, step: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let value = step();
        self.times.push(started.elapsed());
        value
    }

    fn sorted(&self) -> Vec<Duration> {
        let mut times = self.times.clone();
        times.sort();
        times
    }

    /// The `percent` percentile (nearest rank).
    fn percentile(&self, percent: usize) -> Duration {
        let times = self.sorted();
        let rank = (times.len() * percent).div_ceil(100).max(1);
        times[rank - 1]
    }

    fn max(&self) -> Duration {
        self.sorted().last().copied().unwrap_or_default()
    }

    fn over_budget(&self) -> Option<usize> {
        let budget = self.budget?;
        Some(self.times.iter().filter(|time| **time > budget).count())
    }

    fn row(&self) -> String {
        format!(
            "| {} | {} | {} | {} | {} | {} | {} |",
            self.name,
            self.times.len(),
            ms(self.percentile(50)),
            ms(self.percentile(95)),
            ms(self.max()),
            self.budget.map_or_else(|| "none".to_owned(), ms),
            self.over_budget()
                .map_or_else(|| "none".to_owned(), |count| count.to_string()),
        )
    }

    fn json(&self, group: &Group) -> serde_json::Value {
        let ms = |duration: Duration| duration.as_secs_f64() * 1_000.;
        serde_json::json!({
            "group": group.title,
            "gated": group.gate != Gate::No,
            "gated_on": match group.gate {
                Gate::No => None,
                Gate::Median => Some("median"),
                Gate::Worst => Some("max"),
            },
            "name": self.name,
            "n": self.times.len(),
            "median_ms": ms(self.percentile(50)),
            "p95_ms": ms(self.percentile(95)),
            "max_ms": ms(self.max()),
            "budget_ms": self.budget.map(ms),
            "over_budget": self.over_budget(),
        })
    }
}

/// A table of the report.
struct Group {
    title: &'static str,
    /// Whether `ZMAIL_PERF_GATE` applies, and to what: the measurements
    /// #122 set budgets for, by their median, and the periodic refresh
    /// (#625) and the scroll with no sync (#660), by their worst frame.
    /// The ones #137 added only report.
    gate: Gate,
    samples: Vec<Samples>,
}

/// What `ZMAIL_PERF_GATE` holds a group's measurements with a budget to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gate {
    No,
    Median,
    Worst,
}

impl Gate {
    /// The time the gate compares with the budget.
    fn value(self, samples: &Samples) -> Option<(Duration, &'static str)> {
        match self {
            Gate::No => None,
            Gate::Median => Some((samples.percentile(50), "median")),
            Gate::Worst => Some((samples.max(), "worst")),
        }
    }
}

fn ms(duration: Duration) -> String {
    format!("{:.2} ms", duration.as_secs_f64() * 1_000.)
}

/// Prints a group's table and returns it as Markdown.
fn print_table(group: &Group) -> String {
    let title = group.title;
    let gated = match group.gate {
        Gate::No => " (reported, not gated)",
        Gate::Median => "",
        Gate::Worst => " (the worst frame gated)",
    };
    let mut table = format!(
        "\n### {title}{gated}\n\n| measurement | n | median | p95 | max | budget | over budget |\n|---|---|---|---|---|---|---|\n"
    );
    for sample in &group.samples {
        table.push_str(&sample.row());
        table.push('\n');
    }
    print!("{table}");
    table
}

/// A test context whose text system is the platform's own, so text is
/// really shaped and rasterised.
fn context_with_platform_text() -> TestAppContext {
    let text_system = gpui_platform::current_platform(true).text_system();
    let cx = TestAppContext::build_with_text_system(TestDispatcher::new(0), None, text_system);
    cx.update(crate::fonts::register_ui_font);
    cx
}

/// The Inbox (`thread_count` synthetic one-message conversations plus the
/// reader conversations, newest), a 20k-thread Archive and an empty Trash.
fn perf_snapshot(thread_count: usize) -> AccountSyncSnapshot {
    let synthetic = |threads_per_mailbox, seed| {
        let spec = SyntheticMailboxSpec {
            mailbox_count: 1,
            threads_per_mailbox,
            messages_per_thread: 1,
            average_body_bytes: 600,
        };
        // Every body stored, so opening a thread never asks the server.
        spec.snapshot(seed, 1)
            .mailboxes
            .into_iter()
            .next()
            .expect("one mailbox")
    };
    let mut inbox = synthetic(thread_count, 7);
    inbox.name = "INBOX".to_owned();
    inbox.threads.extend(reader_stress_threads());
    let mut archive = synthetic(20_000, 11);
    archive.name = "Archive".to_owned();
    archive.role = Some("archive".to_owned());
    for thread in &mut archive.threads {
        thread.remote_thread_id = format!("archive-{}", thread.remote_thread_id);
        for message in &mut thread.messages {
            message.remote_id = format!("archive-{}", message.remote_id);
        }
    }
    AccountSyncSnapshot {
        checkpoint: "perf".to_owned(),
        detail: "perf".to_owned(),
        identities: None,
        mailboxes: vec![
            inbox,
            archive,
            MailboxSnapshot {
                name: "Trash".to_owned(),
                role: Some("trash".to_owned()),
                ..Default::default()
            },
            MailboxSnapshot {
                name: "Spam".to_owned(),
                role: Some("junk".to_owned()),
                ..Default::default()
            },
        ],
    }
}

/// The seeded mailboxes and conversations the runs use.
struct Seeded {
    account: i64,
    inbox: i64,
    archive: i64,
    spam: i64,
    long: i64,
    html: i64,
    attachments: i64,
}

fn seeded_ids(store: &LocalStore) -> Seeded {
    let account_id = store.list_accounts().expect("the accounts load")[0].id;
    let role = |role: &str| {
        store
            .mailbox_id_by_role(account_id, role)
            .expect("the mailbox lookup works")
            .expect("the mailbox exists")
    };
    let inbox = role("inbox");
    let newest = store.list_threads(inbox, 0..3).expect("the threads load");
    let id_of = |subject: &str| {
        newest
            .iter()
            .find(|thread| thread.subject == subject)
            .map(|thread| thread.id)
            .expect("the reader conversations are the newest")
    };
    Seeded {
        account: account_id,
        inbox,
        archive: role("archive"),
        spam: role("junk"),
        long: id_of(STRESS_LONG_SUBJECT),
        html: id_of(STRESS_HTML_SUBJECT),
        attachments: id_of(STRESS_ATTACHMENTS_SUBJECT),
    }
}

/// How far the list is scrolled, in rows.
fn list_top(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> f32 {
    cx.read_entity(view, |view, cx| {
        let list = view.message_list.read(cx);
        let rows = list
            .state()
            .mailbox
            .as_ref()
            .map_or(1, |mailbox| mailbox.total_threads.max(1));
        let scroll = list.thread_scroll().0.borrow();
        let row_height = scroll
            .last_item_size
            .map_or(px(1.), |size| size.contents.height / rows as f32);
        -scroll.base_handle.offset().y / row_height
    })
}

/// Scrolls the list so `row` is at the top, and draws.
fn jump_list_to(view: &Entity<WorkspaceView>, row: usize, cx: &mut VisualTestContext) {
    let list = cx.read_entity(view, |view, _| view.message_list.clone());
    list.update(cx, |list, cx| {
        list.thread_scroll()
            .scroll_to_item_strict(row, ScrollStrategy::Top);
        cx.notify();
    });
    cx.run_until_parked();
}

/// A point over the thread list in the three-pane layout.
fn over_list() -> Point<Pixels> {
    point(
        px(SIDEBAR_WIDTH + MESSAGE_LIST_WIDTH / 2.),
        px(WINDOW_HEIGHT / 2.),
    )
}

fn scroll_wheel(dy: f32, cx: &mut VisualTestContext) {
    cx.simulate_event(ScrollEvent {
        position: over_list(),
        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
}

/// (a) Scroll frames over the thread list.
fn measure_list_scroll(
    view: &Entity<WorkspaceView>,
    total: usize,
    cx: &mut VisualTestContext,
) -> Vec<Samples> {
    /// One second at 120 Hz.
    const FRAMES: usize = 120;
    let mut results = Vec::new();
    for (label, start) in [
        ("top", 0),
        ("middle", total / 2),
        ("end", total.saturating_sub(FRAMES * 2)),
    ] {
        jump_list_to(view, start, cx);
        // Scrolling goes to the hovered element.
        cx.simulate_mouse_move(over_list(), None, Modifiers::none());
        // Warm the glyph and line caches the way a running app has them.
        for _ in 0..20 {
            scroll_wheel(-64., cx);
        }
        let before = list_top(view, cx);
        let mut samples = Samples::new(format!("scroll frame, flick ({label})"), FRAME_BUDGET);
        for _ in 0..FRAMES {
            samples.time(|| scroll_wheel(-64., cx));
        }
        let after = list_top(view, cx);
        assert!(
            after > before,
            "the list scrolled ({label}: row {before} to {after})"
        );
        println!("flick ({label}): rows {before:.0} to {after:.0}");
        results.push(samples);
    }

    // Dragging the scrollbar: every frame lands far from the last, so the
    // cached page of rows never covers it.
    let mut samples = Samples::new("scroll frame, scrollbar jump", DRAG_BUDGET);
    for step in 0..100 {
        let row = (step * 7_919) % total.max(1);
        samples.time(|| jump_list_to(view, row, cx));
    }
    results.push(samples);
    results
}

fn select_inbox_row(
    view: &Entity<WorkspaceView>,
    seeded: &Seeded,
    row: usize,
    cx: &mut VisualTestContext,
) {
    let store = cx.read_entity(view, |view, _| view.store.clone());
    let thread = store
        .list_threads(seeded.inbox, row..row + 1)
        .expect("the threads load")[0]
        .id;
    let inbox = seeded.inbox;
    view.update(cx, |view, cx| view.select_thread(thread, inbox, cx));
    cx.run_until_parked();
}

fn focus_list(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.focus_pane(Pane::MessageList, window, cx)
    });
    cx.run_until_parked();
}

/// Dispatches `action` and waits for its frame.
fn act(action: impl gpui::Action, cx: &mut VisualTestContext) {
    cx.dispatch_action(action);
    cx.run_until_parked();
}

/// Dispatches `action` as the key binding does and runs what it set off,
/// timing the UI thread and the background tasks apart (as
/// [`advance_clock_split`] does): the handler, its store write, the
/// refresh after it and the frames on the UI thread, and the sidebar's
/// counts, which follow a change in the background (#633).
/// `dispatch_action` would run every task on this thread and time them
/// together.
fn act_split(action: impl gpui::Action, cx: &mut VisualTestContext) -> (Duration, Duration) {
    let started = Instant::now();
    cx.update(|window, cx| window.dispatch_action(action.boxed_clone(), cx));
    let handler = started.elapsed();
    let split = advance_clock_split(Duration::ZERO, cx, None);
    (handler + split.foreground.time, split.background.time)
}

/// (b) Action to visible change.
fn measure_actions(
    view: &Entity<WorkspaceView>,
    seeded: &Seeded,
    total: usize,
    cx: &mut VisualTestContext,
) -> Vec<Samples> {
    const RUNS: usize = 30;
    let mut results = Vec::new();
    view.update(cx, |view, cx| view.select_mailbox(seeded.inbox, cx));
    cx.run_until_parked();
    select_inbox_row(view, seeded, 10, cx);
    focus_list(view, cx);

    // The UI thread's time; the background tasks a change sets off (its
    // write, since #629, and the reads after it, the sidebar's counts
    // among them) are their own row.
    let mut counts = Samples::without_budget(
        "the write and the reads after a mark read, flag or archive (background thread)",
    );
    let mut next = Samples::new("open thread (Select Next)", ACTION_BUDGET);
    for _ in 0..RUNS {
        let (frame, _) = act_split(SelectNext, cx);
        next.times.push(frame);
    }
    let mut read = Samples::new("mark read / unread (Toggle Read)", ACTION_BUDGET);
    for _ in 0..RUNS {
        let (frame, background) = act_split(ToggleRead, cx);
        read.times.push(frame);
        counts.times.push(background);
    }
    let mut flag = Samples::new("flag / unflag (Toggle Flag)", ACTION_BUDGET);
    for _ in 0..RUNS {
        let (frame, background) = act_split(ToggleFlag, cx);
        flag.times.push(frame);
        counts.times.push(background);
    }
    let mut archive = Samples::new("archive (Archive)", ACTION_BUDGET);
    for _ in 0..RUNS {
        let before = cx.read_entity(view, |view, _| view.selected_thread_id);
        let (frame, background) = act_split(Archive, cx);
        archive.times.push(frame);
        counts.times.push(background);
        let after = cx.read_entity(view, |view, _| view.selected_thread_id);
        assert_ne!(before, after, "archiving moved on to the next conversation");
    }
    results.extend([next, read, flag, archive, counts]);

    // A select-all sized batch into Spam (#629): the first 500 of the
    // Inbox, three times. A Spam move adjusts the address history, about
    // 2 ms a conversation at a million conversations.
    let mut batch = Samples::new(SPAM_BATCH, ACTION_BUDGET);
    let mut batch_written = Samples::without_budget(
        "the write and the reads after moving 500 to Spam (background thread)",
    );
    let store = cx.read_entity(view, |view, _| view.store.clone());
    let list = cx.read_entity(view, |view, _| view.message_list.clone());
    for _ in 0..3 {
        let thread_ids: Vec<i64> = store
            .list_threads(seeded.inbox, 3..3 + SPAM_BATCH_SIZE)
            .expect("the threads load")
            .into_iter()
            .map(|thread| thread.id)
            .collect();
        let (thread_id, mailbox_id) = (thread_ids[0], seeded.inbox);
        view.update(cx, |view, cx| view.select_thread(thread_id, mailbox_id, cx));
        cx.run_until_parked();
        list.update(cx, |_, cx| {
            cx.emit(crate::message_list::MessageListEvent::SelectThreads {
                thread_ids: thread_ids.clone(),
                thread_id,
                mailbox_id,
            })
        });
        cx.run_until_parked();
        let (frame, background) = act_split(
            crate::actions::MoveToMailbox {
                mailbox_id: seeded.spam,
            },
            cx,
        );
        batch.times.push(frame);
        batch_written.times.push(background);
        let moved = store
            .thread_state(thread_ids[SPAM_BATCH_SIZE - 1])
            .expect("the state reads")
            .is_some_and(|thread| thread.mailbox_id == seeded.spam);
        assert!(moved, "the batch moved to Spam");
    }
    results.extend([batch, batch_written]);

    let mut open_archive = Samples::new("open folder (20k-thread Archive)", ACTION_BUDGET);
    let mut open_inbox = Samples::new(
        format!("open folder ({}-thread Inbox)", size_label(total)),
        ACTION_BUDGET,
    );
    for _ in 0..RUNS {
        let (archive_id, inbox_id) = (seeded.archive, seeded.inbox);
        open_archive.time(|| {
            view.update(cx, |view, cx| view.select_mailbox(archive_id, cx));
            cx.run_until_parked();
        });
        open_inbox.time(|| {
            view.update(cx, |view, cx| view.select_mailbox(inbox_id, cx));
            cx.run_until_parked();
        });
    }
    results.extend([open_archive, open_inbox]);

    let mut echo = Samples::new("search keystroke (shows in the field)", ACTION_BUDGET);
    let mut search = Samples::new(
        "search keystroke (results, after the debounce)",
        ACTION_BUDGET,
    );
    for query in ["budget review", "kittiwake", "from:alice"] {
        act(FocusSearch, cx);
        for character in query.chars() {
            let keystroke = if character == ' ' {
                "space".to_owned()
            } else {
                character.to_string()
            };
            echo.time(|| {
                cx.simulate_keystrokes(&keystroke);
                cx.run_until_parked();
            });
            search.time(|| {
                cx.executor().advance_clock(SEARCH_DEBOUNCE);
                cx.run_until_parked();
            });
        }
        let results = cx.read_entity(view, |view, _| view.search_results.len());
        assert!(results > 0, "{query} found conversations");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
    results.extend([echo, search]);
    results
}

/// (c) Opening the reader on heavy conversations.
fn measure_reader_open(
    view: &Entity<WorkspaceView>,
    seeded: &Seeded,
    cx: &mut VisualTestContext,
) -> Vec<Samples> {
    const RUNS: usize = 10;
    view.update(cx, |view, cx| view.select_mailbox(seeded.inbox, cx));
    cx.run_until_parked();
    let mut results = Vec::new();
    for (label, thread_id) in [
        ("100 unread messages", seeded.long),
        ("1 MB HTML body", seeded.html),
        ("60 attachments", seeded.attachments),
    ] {
        let mut samples = Samples::new(format!("open reader ({label})"), ACTION_BUDGET);
        for _ in 0..RUNS {
            // Another conversation first, so each open loads and lays out
            // this one from scratch.
            select_inbox_row(view, seeded, 10, cx);
            let inbox = seeded.inbox;
            samples.time(|| {
                view.update(cx, |view, cx| view.select_thread(thread_id, inbox, cx));
                cx.run_until_parked();
            });
            let open = cx.read_entity(view, |view, cx| {
                view.reader
                    .read(cx)
                    .state()
                    .thread
                    .as_ref()
                    .map(|thread| thread.id)
            });
            assert_eq!(open, Some(thread_id), "the reader shows {label}");
        }
        results.push(samples);
    }

    // Reading down the 1 MB body: scroll frames over the reader.
    let inbox = seeded.inbox;
    let html = seeded.html;
    view.update(cx, |view, cx| view.select_thread(html, inbox, cx));
    cx.run_until_parked();
    let over_reader = point(
        px(SIDEBAR_WIDTH + MESSAGE_LIST_WIDTH + 300.),
        px(WINDOW_HEIGHT / 2.),
    );
    cx.simulate_mouse_move(over_reader, None, Modifiers::none());
    let reader = cx.read_entity(view, |view, _| view.reader.clone());
    let top = |cx: &mut VisualTestContext| cx.read_entity(&reader, |reader, _| reader.top_item());
    let before = top(cx);
    let mut samples = Samples::new("reader scroll frame (1 MB HTML body)", FRAME_BUDGET);
    for _ in 0..240 {
        samples.time(|| {
            cx.simulate_event(ScrollEvent {
                position: over_reader,
                delta: ScrollDelta::Pixels(point(px(0.), px(-64.))),
                modifiers: Modifiers::none(),
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            })
        });
    }
    let after = top(cx);
    assert!(
        after > before + 2,
        "the reader scrolled down the body ({before} to {after})"
    );
    println!("reader scroll: list items {before} to {after}");
    results.push(samples);
    results
}

/// (d) Scroll frames in the middle of the Inbox for ten seconds of the
/// test clock, first with nothing else running, then while another thread
/// writes stretches of mail into the account back to back. Returns the
/// two scrolls, the time of the first stretch (written before the second
/// scroll starts) and the writer's time per stretch after it.
///
/// Also returns, for each scroll, the frames the periodic refresh landed
/// in and the refresh's background reads.
fn measure_scroll_during_sync(
    view: &Entity<WorkspaceView>,
    seeded: &Seeded,
    total: usize,
    cx: &mut VisualTestContext,
) -> (Vec<Samples>, [Vec<Samples>; 2]) {
    let idle = scroll_for_ten_seconds(view, seeded, total, "no sync", cx);
    let listed = |cx: &mut VisualTestContext| {
        cx.read_entity(view, |view, cx| {
            view.message_list
                .read(cx)
                .state()
                .mailbox
                .as_ref()
                .map_or(0, |mailbox| mailbox.total_threads)
        })
    };
    let before = listed(cx);
    let store = cx.read_entity(view, |view, _| view.store.clone());
    // The first partial write after the actions above (an Archive among
    // them) costs more than the rest, so it is timed on its own, before
    // the scroll.
    let mut first = Samples::without_budget(format!(
        "first sync write of {} messages after the actions",
        zmail_core::text::thousands(PROTON_STRETCH_MESSAGES)
    ));
    let stretch = proton_mirror_stretch("me@example.test", 0..PROTON_STRETCH_MESSAGES);
    first.time(|| {
        store
            .merge_account_snapshot(seeded.account, &stretch)
            .expect("the stretch is written");
    });
    let stop = Arc::new(AtomicBool::new(false));
    let writer = start_sync_writer(store, seeded.account, stop.clone());
    let syncing = scroll_for_ten_seconds(view, seeded, total, "a sync writing stretches", cx);
    stop.store(true, Ordering::SeqCst);
    // Waits for the stretch being written, so at least one is done.
    let writes = writer.join().expect("the sync writer finishes");
    // A refresh that ran before the first write committed shows no new
    // mail: at a million messages a stretch can take longer than the run.
    let after = listed(cx);
    println!(
        "scroll during sync: {} stretches of {PROTON_STRETCH_MESSAGES} messages written; \
         the Inbox listed {before} threads, then {after}",
        writes.times.len()
    );
    let [idle_frames, idle_refreshes, idle_reads] = idle;
    let [syncing_frames, syncing_refreshes, syncing_reads] = syncing;
    (
        vec![idle_frames, syncing_frames, first, writes],
        [
            vec![idle_refreshes, idle_reads],
            vec![syncing_refreshes, syncing_reads],
        ],
    )
}

/// 1,200 scroll-wheel frames of 64 px from the middle of the Inbox, the
/// test clock moving one 120 Hz frame before each, so the workspace's
/// periodic store refresh (every 5 s) runs twice, in the frame it falls in.
///
/// Each frame is the UI thread's time: the foreground tasks the clock set
/// off, and the scroll. Returns the frames, the frames the refresh landed
/// in, and the refresh's background reads.
fn scroll_for_ten_seconds(
    view: &Entity<WorkspaceView>,
    seeded: &Seeded,
    total: usize,
    name: &str,
    cx: &mut VisualTestContext,
) -> [Samples; 3] {
    const FRAMES: usize = 1_200;
    view.update(cx, |view, cx| view.select_mailbox(seeded.inbox, cx));
    cx.run_until_parked();
    // The pages the scroll reads, once before the clock starts, so the
    // first of the two runs does not pay for reading them from disk.
    let start = total / 2;
    for row in (start..start + 1_000).step_by(50) {
        jump_list_to(view, row, cx);
    }
    jump_list_to(view, start, cx);
    cx.simulate_mouse_move(over_list(), None, Modifiers::none());
    for _ in 0..20 {
        scroll_wheel(-64., cx);
    }
    let before = list_top(view, cx);
    let mut frames = Samples::new(format!("scroll frame, {name}"), FRAME_BUDGET);
    let mut refreshes = Samples::new(
        format!("frame a periodic refresh lands in, {name} (UI thread)"),
        FRAME_BUDGET,
    );
    let mut reads = Samples::without_budget(format!(
        "periodic refresh's reads, {name} (background thread)"
    ));
    // The periodic refresh only: a conversation marked read after the
    // mark-read delay refreshes on the UI thread, as every change does.
    let periodic =
        |cx: &mut VisualTestContext| cx.read_entity(view, |view, _| view.periodic_refreshes);
    for _ in 0..FRAMES {
        let refreshed = periodic(cx);
        let split = advance_clock_split(FRAME_BUDGET, cx, None);
        let started = Instant::now();
        scroll_wheel(-64., cx);
        let frame = split.foreground.time + started.elapsed();
        frames.times.push(frame);
        if periodic(cx) != refreshed {
            refreshes.times.push(frame);
            reads.times.push(split.background.time);
        }
    }
    let after = list_top(view, cx);
    assert!(
        after > before,
        "the list scrolled ({name}: row {before} to {after})"
    );
    assert!(
        !refreshes.times.is_empty(),
        "the periodic refresh ran ({name})"
    );
    println!("{name}: rows {before:.0} to {after:.0}");
    [frames, refreshes, reads]
}

/// Writes Proton-shaped stretches of 1,024 messages
/// (`proton_mirror_stretch`: Inbox, Archive, Sent, Trash, Spam, All Mail
/// and labels) into the account on its own thread and connection, one
/// after another with no pause, as a sync catching up does, until `stop`.
/// The samples are the writes' times. Starts after the first stretch.
fn start_sync_writer(
    store: Arc<LocalStore>,
    account_id: i64,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<Samples> {
    thread::spawn(move || {
        let mut writes = Samples::without_budget(format!(
            "sync write of {} messages (its own thread)",
            zmail_core::text::thousands(PROTON_STRETCH_MESSAGES)
        ));
        // After the stretch `measure_scroll_during_sync` wrote first.
        let mut start = PROTON_STRETCH_MESSAGES;
        while !stop.load(Ordering::SeqCst) {
            let stretch =
                proton_mirror_stretch("me@example.test", start..start + PROTON_STRETCH_MESSAGES);
            writes.time(|| {
                store
                    .merge_account_snapshot(account_id, &stretch)
                    .expect("the stretch is written");
            });
            start += PROTON_STRETCH_MESSAGES;
        }
        writes
    })
}

/// "10k", "100k", "1M": the Inbox's size in the measurements' names.
fn size_label(count: usize) -> String {
    if count >= 1_000_000 && count.is_multiple_of(1_000_000) {
        format!("{}M", count / 1_000_000)
    } else if count >= 1_000 && count.is_multiple_of(1_000) {
        format!("{}k", count / 1_000)
    } else {
        count.to_string()
    }
}

/// A keychain of files in a directory, one per entry, so a fresh process
/// can unlock the store this one seeded, as the app's keychain hands it
/// its key.
struct FileKeychain(PathBuf);

impl FileKeychain {
    fn entry(&self, name: &str) -> PathBuf {
        let file: String = name.bytes().map(|byte| format!("{byte:02x}")).collect();
        self.0.join(file)
    }
}

impl Keychain for FileKeychain {
    fn read_entry(&self, name: &str) -> anyhow::Result<Option<Zeroizing<String>>> {
        match fs::read_to_string(self.entry(name)) {
            Ok(secret) => Ok(Some(Zeroizing::new(secret))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn write_entry(&self, name: &str, secret: &str) -> anyhow::Result<()> {
        fs::create_dir_all(&self.0)?;
        fs::write(self.entry(name), secret)?;
        Ok(())
    }

    fn delete_entry(&self, name: &str) -> anyhow::Result<()> {
        match fs::remove_file(self.entry(name)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }
}

/// The seeded store's directory, under the OS temp directory: the
/// database and the keychain. Removed when dropped.
struct PerfDir(PathBuf);

impl PerfDir {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("zmail-perf-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).expect("the store's directory is created");
        Self(dir)
    }
}

impl Drop for PerfDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn store_path(dir: &Path) -> PathBuf {
    dir.join("store.sqlite3")
}

fn keychain_in(dir: &Path) -> FileKeychain {
    FileKeychain(dir.join("keychain"))
}

/// Unlocks the store in `dir` as the app does: its key from the keychain.
fn unlock(dir: &Path) -> LocalStore {
    LocalStore::unlock(store_path(dir), &keychain_in(dir), &|_| {})
        .expect("the store unlocks")
        .0
}

/// Creates the store in `dir` with the "Work" account and
/// [`perf_snapshot`]'s mail, with a follow-up reminder on `reminders`
/// Inbox conversations spread through it, and closes it. Returns the
/// time it took.
fn seed_store(dir: &Path, total: usize, reminders: usize) -> Duration {
    let started = Instant::now();
    let store = unlock(dir);
    let account_id = insert_work_account(&store);
    let snapshot = perf_snapshot(total);
    store
        .replace_account_snapshot(account_id, &snapshot)
        .expect("the mail is stored");
    if reminders > 0 {
        let inbox = store
            .mailbox_id_by_role(account_id, "inbox")
            .expect("the mailbox lookup works")
            .expect("the Inbox exists");
        let reminded = (0..reminders)
            .filter_map(|index| {
                let row = index * total / reminders;
                store
                    .list_threads(inbox, row..row + 1)
                    .expect("the Inbox lists")
                    .first()
                    .map(|thread| thread.id)
            })
            .collect::<Vec<_>>();
        store
            .thread_batch(|batch| {
                reminded.iter().try_for_each(|&thread_id| {
                    batch.set_follow_up_reminder(
                        thread_id,
                        "2099-01-01T08:00:00Z",
                        "2026-11-30T09:00:00Z",
                    )
                })
            })
            .expect("the batch runs")
            .expect("the reminders are set");
    }
    started.elapsed()
}

/// Gathers the query planner's statistics on the store seeded in `dir`
/// as the app's background maintenance does (#650): the first run, which
/// analyses every table, then five that find nothing to do. Returns
/// their rows.
fn gather_statistics(dir: &Path) -> Vec<Samples> {
    let store = unlock(dir);
    let mut first = Samples::without_budget("planner statistics: the first run (every table)");
    let gathered = first.time(|| store.optimize().expect("the statistics are gathered"));
    assert!(
        gathered.analysed.iter().any(|table| table == "threads") && !gathered.stopped_by_lock,
        "the first run analyses the store: {gathered:?}"
    );
    let mut longest = Samples::without_budget(
        "planner statistics: the first run's longest write transaction (one index)",
    );
    longest.times.push(gathered.longest_transaction);
    let mut again = Samples::without_budget("planner statistics: a run with nothing to do");
    for _ in 0..5 {
        let nothing = again.time(|| store.optimize().expect("the run works"));
        assert!(nothing.analysed.is_empty(), "{nothing:?}");
    }
    vec![first, longest, again]
}

/// The size of the store's database files.
fn store_bytes(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("store."))
        .filter_map(|entry| entry.metadata().ok())
        .filter(|metadata| metadata.is_file())
        .map(|metadata| metadata.len())
        .sum()
}

/// The process's resident set in KiB, from `/proc/self/status` (Linux
/// only; `None` elsewhere).
fn resident_kib() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse()
        .ok()
}

/// One cold start, as [`cold_start_child`] reports it.
struct ColdStart {
    unlock: Duration,
    window: Duration,
    /// Resident set before the store opens and once the window is idle,
    /// in KiB (Linux only).
    resident: Option<(u64, u64)>,
}

/// Runs [`cold_start_child`] `runs` times, each in a fresh process of this
/// test binary, on the store seeded in `dir`.
fn measure_cold_starts(dir: &Path, runs: usize) -> Vec<ColdStart> {
    let exe = std::env::current_exe().expect("the test binary's path");
    let module = module_path!()
        .split_once("::")
        .map_or(module_path!(), |(_, rest)| rest);
    let test = format!("{module}::cold_start_child");
    (0..runs)
        .map(|_| {
            let output = Command::new(&exe)
                .args([test.as_str(), "--exact", "--ignored", "--nocapture"])
                .args(["--test-threads", "1"])
                .env(COLD_START_DIR, dir)
                .output()
                .expect("the cold start process runs");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "the cold start failed:\n{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let line = stdout
                .lines()
                .find_map(|line| line.split_once(COLD_START_LINE).map(|(_, report)| report))
                .unwrap_or_else(|| panic!("the cold start reported its numbers:\n{stdout}"));
            let report: serde_json::Value =
                serde_json::from_str(line).expect("the cold start's report is JSON");
            let duration = |key: &str| {
                Duration::from_secs_f64(report[key].as_f64().expect("a duration") / 1_000.)
            };
            let kib = |key: &str| report[key].as_u64();
            ColdStart {
                unlock: duration("unlock_ms"),
                window: duration("window_ms"),
                resident: kib("rss_before_kib").zip(kib("rss_idle_kib")),
            }
        })
        .collect()
}

/// The cold start rows of the report.
fn cold_start_samples(runs: &[ColdStart]) -> Vec<Samples> {
    let mut unlock = Samples::without_budget("cold start: unlock the store");
    let mut window = Samples::without_budget("cold start: workspace to its first frame");
    let mut total = Samples::new("cold start: to the first painted list", COLD_START_BUDGET);
    for run in runs {
        unlock.times.push(run.unlock);
        window.times.push(run.window);
        total.times.push(run.unlock + run.window);
    }
    vec![unlock, window, total]
}

/// The memory table (Linux only): medians and maxima of the cold starts'
/// resident sets, in MiB. Returns the Markdown and the JSON.
fn memory_report(runs: &[ColdStart], total: usize) -> (String, Vec<serde_json::Value>) {
    let resident: Vec<(u64, u64)> = runs.iter().filter_map(|run| run.resident).collect();
    let mut table = format!(
        "\n### Memory at idle, {} Inbox threads (Linux only; reported, not gated)\n\n",
        size_label(total)
    );
    if resident.is_empty() {
        table.push_str("Not measured: the resident set is read from /proc (Linux only).\n");
        print!("{table}");
        return (table, Vec::new());
    }
    table.push_str("| measurement | n | median | max |\n|---|---|---|---|\n");
    let mut json = Vec::new();
    for (name, values) in [
        (
            "resident set before the store opens",
            resident
                .iter()
                .map(|(before, _)| *before)
                .collect::<Vec<_>>(),
        ),
        (
            "resident set at idle, the list painted",
            resident.iter().map(|(_, idle)| *idle).collect(),
        ),
        (
            "growth: the store and the workspace",
            resident
                .iter()
                .map(|(before, idle)| idle.saturating_sub(*before))
                .collect(),
        ),
    ] {
        let mut sorted = values;
        sorted.sort_unstable();
        let mib = |kib: u64| kib as f64 / 1_024.;
        let median = mib(sorted[(sorted.len() - 1) / 2]);
        let max = mib(*sorted.last().expect("a run"));
        table.push_str(&format!(
            "| {name} | {} | {median:.1} MiB | {max:.1} MiB |\n",
            sorted.len()
        ));
        json.push(serde_json::json!({
            "group": "Memory at idle",
            "gated": false,
            "name": name,
            "n": sorted.len(),
            "median_mib": median,
            "max_mib": max,
        }));
    }
    print!("{table}");
    (table, json)
}

/// One cold start, in the fresh process [`measure_cold_starts`] runs it in:
/// unlocks the store `COLD_START_DIR` names, opens the workspace on it as
/// the app does, and reports on a [`COLD_START_LINE`] the time to unlock,
/// the time from there to the first frame of the Inbox's list, and the
/// resident set before and at idle. Does nothing without
/// `COLD_START_DIR`.
///
/// What the app does before it unlocks (the GPUI platform, the fonts, the
/// menus, the background runtime) is not timed, and neither is what it
/// does after the window opens: starting sync, which the test harness
/// never does. The keychain is files, not the OS keychain, and the
/// database was written moments before, so the OS has it in its file
/// cache; a start after a reboot reads it from disk. The app follows the
/// unlock with a poll every 100 ms (`store_unlock::POLL_INTERVAL`), which
/// is not here either.
#[test]
#[ignore = "a cold start that performance_budgets runs in a fresh process"]
fn cold_start_child() {
    let Some(dir) = std::env::var_os(COLD_START_DIR).map(PathBuf::from) else {
        return;
    };
    let mut app = context_with_platform_text();
    // What `init_app` sets up before the unlock starts.
    app.update(|cx| {
        crate::menus::init(cx);
        cx.set_app_identity(crate::APP_ID, zmail_core::APP_NAME);
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("the runtime starts");
    let secrets: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::default());
    let rss_before = resident_kib();

    let started = Instant::now();
    let store = Arc::new(unlock(&dir));
    let unlocked = started.elapsed();
    // What the app's `on_unlocked` does, then the window; its outbox
    // passes never send, as in every view test.
    let sync_service = SyncService::with_outbox_sender(
        runtime.handle().clone(),
        store.clone(),
        secrets.clone(),
        Arc::new(super::sends::NeverSends::default()),
    )
    .expect("the sync service starts");
    let saved_keymap = store.ui_preferences().expect("the preferences load").keymap;
    let notifier = app.update(|cx| {
        crate::keymap::load_user_keymap(&store, cx);
        crate::keymap::bind_keymap(saved_keymap, cx);
        crate::notifications::start(cx)
    });
    let window_store = store.clone();
    let window = app.open_window(
        size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)),
        move |window, cx| {
            WorkspaceView::new(
                test_bootstrap(),
                window_store,
                sync_service,
                secrets,
                notifier,
                InitialView::Inbox,
                window,
                cx,
            )
        },
    );
    let cx = VisualTestContext::from_window(window.into(), &app);
    cx.run_until_parked();
    let painted = started.elapsed();

    let view = window.root(&mut app).expect("the workspace window is open");
    let (rows, laid_out) = cx.read_entity(&view, |view, cx| {
        let list = view.message_list.read(cx);
        let rows = list
            .state()
            .mailbox
            .as_ref()
            .map_or(0, |mailbox| mailbox.total_threads);
        (
            rows,
            list.thread_scroll().0.borrow().last_item_size.is_some(),
        )
    });
    assert!(
        rows > 0 && laid_out,
        "the first frame drew the Inbox's list"
    );

    // Idle: deferred work done and the first periodic refresh (5 s) run.
    cx.executor().advance_clock(Duration::from_secs(6));
    cx.run_until_parked();
    let rss_idle = resident_kib();
    let report = serde_json::json!({
        "unlock_ms": unlocked.as_secs_f64() * 1_000.,
        "window_ms": (painted - unlocked).as_secs_f64() * 1_000.,
        "rows": rows,
        "rss_before_kib": rss_before,
        "rss_idle_kib": rss_idle,
    });
    // On a line of its own: the test harness has printed the test's name.
    println!("\n{COLD_START_LINE}{report}");
}

/// Scrolling far down a large mailbox reads each page of rows once, not
/// on every frame: the row the list measures (row 0) has its own cache.
#[gpui::test]
fn scrolling_deep_in_a_mailbox_reads_each_page_once(cx: &mut TestAppContext) {
    let snapshot = perf_snapshot(2_000);
    let (view, cx, harness) = open_workspace_with(
        cx,
        Setup::Account,
        |_| crate::InitialView::Inbox,
        |store| {
            let account_id = store.list_accounts().expect("the accounts load")[0].id;
            store
                .replace_account_snapshot(account_id, &snapshot)
                .expect("the mail is stored");
        },
    );
    let seeded = seeded_ids(&harness.store);
    cx.simulate_resize(size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)));
    view.update(cx, |view, cx| view.select_mailbox(seeded.inbox, cx));
    cx.run_until_parked();
    jump_list_to(&view, 1_000, cx);
    cx.simulate_mouse_move(over_list(), None, Modifiers::none());
    let queries = |cx: &mut VisualTestContext| {
        cx.read_entity(&view, |view, cx| {
            view.message_list.read(cx).counters.queries
        })
    };

    // Ten frames of a slow scroll stay inside one page.
    scroll_wheel(-8., cx);
    let before = queries(cx);
    for _ in 0..10 {
        scroll_wheel(-8., cx);
    }
    assert!(list_top(&view, cx) > 1_000., "the list scrolled");
    assert_eq!(queries(cx), before, "no frame read the store again");
}

#[test]
#[ignore = "seeds a 100k-thread store; run with --release (see the module docs)"]
fn performance_budgets() {
    let total = std::env::var("ZMAIL_PERF_THREADS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(100_000);
    let reminders = std::env::var("ZMAIL_PERF_REMINDERS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let statistics = std::env::var("ZMAIL_PERF_STATISTICS").map_or(true, |value| value != "0");
    let dir = PerfDir::new();
    let seed_time = seed_store(&dir.0, total, reminders);
    let disk = store_bytes(&dir.0);
    println!(
        "seeded {total} Inbox threads (+20k Archive, {reminders} with a reminder) in {seed_time:.1?}; the store is {:.0} MiB on disk",
        disk as f64 / 1_048_576.
    );
    let planner_statistics = if statistics {
        gather_statistics(&dir.0)
    } else {
        println!("left without the planner's statistics (ZMAIL_PERF_STATISTICS=0)");
        Vec::new()
    };

    // Each in a fresh process, while nothing here has the store open.
    let cold_starts = measure_cold_starts(&dir.0, COLD_STARTS);

    let mut app = context_with_platform_text();
    let started = Instant::now();
    let store = Arc::new(unlock(&dir.0));
    let (view, cx, harness) =
        open_harness_window(&mut app, harness_on(store.clone()), |_| InitialView::Inbox);
    let seeded = seeded_ids(&store);
    println!("window opened after {:.1?}", started.elapsed());
    cx.simulate_resize(size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)));
    cx.run_until_parked();
    view.update(cx, |view, cx| view.select_mailbox(seeded.inbox, cx));
    cx.run_until_parked();

    let scroll = measure_list_scroll(&view, total, cx);
    let actions = measure_actions(&view, &seeded, total, cx);
    let reader = measure_reader_open(&view, &seeded, cx);
    // Last: the sync adds mail to the Inbox.
    let (mut during_sync, [idle_refreshes, syncing_refreshes]) =
        measure_scroll_during_sync(&view, &seeded, total, cx);
    // The scroll with nothing else running, gated by its worst frame
    // (#660): the open conversation is marked read during it, and the
    // refresh after that reads the deep page on screen again.
    let idle_scroll = during_sync.remove(0);
    let groups = [
        Group {
            title: "Planner statistics, gathered after seeding (#650): wall time",
            gate: Gate::No,
            samples: planner_statistics,
        },
        Group {
            title: "Cold start, a fresh process each: CPU and I/O time",
            gate: Gate::No,
            samples: cold_start_samples(&cold_starts),
        },
        Group {
            title: "List scroll (CPU time per frame)",
            gate: Gate::Median,
            samples: scroll,
        },
        Group {
            title: "Action to visible change (CPU time)",
            gate: Gate::Median,
            samples: actions,
        },
        Group {
            title: "Reader open (CPU time)",
            gate: Gate::Median,
            samples: reader,
        },
        Group {
            title: "Scroll in the middle of the Inbox with no sync: CPU time per frame on the UI thread",
            gate: Gate::Worst,
            samples: vec![idle_scroll],
        },
        Group {
            title: "Scroll during sync: CPU time per frame on the UI thread",
            gate: Gate::No,
            samples: during_sync,
        },
        Group {
            title: "Periodic refresh while nothing else runs: CPU time",
            gate: Gate::Worst,
            samples: idle_refreshes,
        },
        Group {
            title: "Periodic refresh while a sync writes: CPU time",
            gate: Gate::No,
            samples: syncing_refreshes,
        },
    ];
    drop(harness);

    let mut markdown = format!(
        "## Performance budgets, {total} threads\n\nSeeding took {seed_time:.1?}; the store is \
         {:.0} MiB on disk. CPU time on the main thread per step; see docs/performance.md.\n",
        disk as f64 / 1_048_576.
    );
    for group in &groups {
        markdown.push_str(&print_table(group));
    }
    let (memory_table, memory_json) = memory_report(&cold_starts, total);
    markdown.push_str(&memory_table);
    if let Some(dir) = std::env::var_os("ZMAIL_PERF_REPORT") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("the report directory is created");
        let results = groups
            .iter()
            .flat_map(|group| group.samples.iter().map(move |sample| sample.json(group)))
            .collect::<Vec<_>>();
        let report = serde_json::json!({
            "threads": total,
            "seed_ms": seed_time.as_secs_f64() * 1_000.,
            "store_bytes": disk,
            "results": results,
            "memory": memory_json,
        });
        std::fs::write(dir.join("performance.md"), &markdown).expect("the tables are written");
        std::fs::write(
            dir.join("performance.json"),
            serde_json::to_string_pretty(&report).expect("the report serialises"),
        )
        .expect("the report is written");
    }

    // A gross-regression gate (CI): only a median (or for the periodic
    // refresh the worst frame) several times over its budget fails, so
    // runner noise does not. Only the gated groups.
    if let Some(factor) = std::env::var("ZMAIL_PERF_GATE")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
    {
        let over = groups
            .iter()
            .flat_map(|group| {
                group
                    .samples
                    .iter()
                    .map(move |samples| (group.gate, samples))
            })
            .filter_map(|(gate, samples)| {
                let budget = samples.budget?;
                let (value, what) = gate.value(samples)?;
                (value > budget * factor).then(|| {
                    format!(
                        "{}: {what} {} over {factor} × {}",
                        samples.name,
                        ms(value),
                        ms(budget)
                    )
                })
            })
            .collect::<Vec<_>>();
        assert!(
            over.is_empty(),
            "over {factor} times their budget:\n{}",
            over.join("\n")
        );
    }

    // The changes' own gate (#633): CI's run at a million conversations
    // holds the medians of mark read, flag and archive to their budget
    // times this factor (1: the budget itself).
    if let Some(factor) = std::env::var("ZMAIL_PERF_ACTION_GATE")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
    {
        let over = groups
            .iter()
            .flat_map(|group| group.samples.iter())
            .filter(|samples| CHANGE_ACTIONS.contains(&samples.name.as_str()))
            .filter_map(|samples| {
                let (budget, median) = (samples.budget?, samples.percentile(50));
                (median > budget * factor).then(|| {
                    format!(
                        "{}: median {} over {factor} × {}",
                        samples.name,
                        ms(median),
                        ms(budget)
                    )
                })
            })
            .collect::<Vec<_>>();
        assert!(
            over.is_empty(),
            "changes over {factor} times their budget:\n{}",
            over.join("\n")
        );
    }
}
