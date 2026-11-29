//! Privacy mode (#501, ADR 0010): only the selected conversation shows its
//! details. Every other row of the message list, search results and the
//! Outbox draws placeholder bars instead of its text and is announced as
//! hidden; hovering reveals nothing; the switch is a shortcut, a palette
//! command, a toolbar indicator and a Settings row, and it is saved.
//! Notifications, compose windows' titles and recipient suggestions
//! follow it.

use gpui::{AppContext as _, Modifiers, Role, TestAppContext, VisualTestContext};
use zmail_core::preferences::ReadingPanePosition;
use zmail_notify::{NewMailArrival, NewMailBatch};

use super::compose::{new_draft, state, suggestions};
use super::settings::{pick, settings_window};
use super::{
    Harness, Setup, focus, keys, open_workspace, open_workspace_on, open_workspace_with,
    queue_test_message,
};
use crate::a11y::audit;
use crate::actions::{ShowOutbox, TogglePrivacyMode};
use crate::settings::SettingsSection;
use crate::{InitialView, WorkspaceView};

// `debug_bounds` takes `&'static str`; these per-row selectors are built at
// run time, so they are leaked (a few bytes per test).
fn drawn(selector: String, cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds(Box::leak(selector.into_boxed_str()))
        .is_some()
}

/// Whether row `row` (an element id such as `thread-row-7`) is drawn as
/// hidden: its sender, subject and preview are placeholder bars, and its
/// avatar is a plain circle.
fn hidden(row: &str, cx: &mut VisualTestContext) -> bool {
    let bars = ["hidden-sender", "hidden-subject", "hidden-preview"]
        .into_iter()
        .all(|part| drawn(format!("{row}-{part}"), cx));
    bars && drawn(format!("{row}-hidden-avatar"), cx) && !drawn(format!("{row}-avatar"), cx)
}

/// Whether row `row` is drawn in full.
fn shown(row: &str, cx: &mut VisualTestContext) -> bool {
    !drawn(format!("{row}-hidden-subject"), cx) && drawn(format!("{row}-avatar"), cx)
}

/// The list rows' accessible names, as the views drew them in a fresh
/// frame, each once, in the order they were first drawn.
fn row_labels(cx: &mut VisualTestContext) -> Vec<String> {
    audit::start();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let entries = audit::finish();
    let mut labels: Vec<String> = Vec::new();
    for label in audit::labels(&entries, Role::ListBoxOption) {
        if !labels.iter().any(|seen| seen == label) {
            labels.push(label.to_owned());
        }
    }
    labels
}

fn privacy_on(cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| crate::privacy::is_on(cx))
}

fn saved(harness: &Harness) -> zmail_core::preferences::PrivacyPreferences {
    harness
        .store
        .ui_preferences()
        .expect("the preferences load")
        .privacy
}

fn thread_row(thread: i64) -> String {
    format!("thread-row-{thread}")
}

#[gpui::test]
fn the_shortcut_hides_every_conversation_but_the_selected_one(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);
    let [open, second, third] = [0, 1, 2].map(|index| harness.threads[index]);
    assert_eq!(super::selected_thread(&view, cx), Some(open));
    for thread in [open, second, third] {
        assert!(shown(&thread_row(thread), cx), "off: every row shows");
    }
    assert!(!privacy_on(cx));

    keys("secondary-shift-p", cx);
    assert!(privacy_on(cx));
    assert!(saved(&harness).on, "the mode is saved");
    assert!(shown(&thread_row(open), cx), "the selected row shows");
    for thread in [second, third] {
        assert!(hidden(&thread_row(thread), cx), "the others are hidden");
    }
    // The state markers and the date stay.
    assert!(drawn(format!("{}-unread", thread_row(second)), cx));
    assert!(drawn(format!("{}-date", thread_row(second)), cx));

    // A screen reader hears the selected row, and only that a hidden one
    // is hidden, with its state and date.
    let labels = row_labels(cx);
    assert_eq!(labels.len(), 3, "{labels:?}");
    assert!(
        labels[0].contains("Kai Santos") && labels[0].contains("Quarterly report 0"),
        "{labels:?}"
    );
    for label in &labels[1..] {
        assert!(label.starts_with("Hidden message, unread, "), "{label}");
        assert!(
            !label.contains("Kai") && !label.contains("Quarterly"),
            "{label}"
        );
    }

    keys("secondary-shift-p", cx);
    assert!(!privacy_on(cx));
    assert!(!saved(&harness).on);
    for thread in [open, second, third] {
        assert!(shown(&thread_row(thread), cx), "off again: every row shows");
    }
}

#[gpui::test]
fn moving_the_selection_reveals_the_new_row_and_hides_the_old(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);
    let [first, second] = [0, 1].map(|index| harness.threads[index]);
    cx.dispatch_action(TogglePrivacyMode);
    cx.run_until_parked();

    keys("down", cx);
    assert_eq!(super::selected_thread(&view, cx), Some(second));
    assert!(shown(&thread_row(second), cx));
    assert!(hidden(&thread_row(first), cx));

    // A multi-row selection shows only the row it moved to last.
    keys("shift-down", cx);
    let third = harness.threads[2];
    assert!(shown(&thread_row(third), cx), "the focused row shows");
    assert!(
        hidden(&thread_row(second), cx),
        "the rest of the selection is hidden"
    );
}

#[gpui::test]
fn it_works_with_the_reader_below_the_list(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace_with(
        cx,
        Setup::Mail,
        |_| InitialView::Inbox,
        |store| {
            store
                .update_ui_preferences(|preferences| {
                    preferences.reading_pane = ReadingPanePosition::Bottom;
                })
                .expect("saved");
        },
    );
    assert!(cx.read_entity(&view, |view, _| view.pane_layout().reader_below.is_some()));
    let [first, second, third] = [0, 1, 2].map(|index| harness.threads[index]);

    keys("secondary-shift-p", cx);
    assert!(privacy_on(cx));
    assert!(shown(&thread_row(first), cx), "the selected row shows");
    for thread in [second, third] {
        assert!(hidden(&thread_row(thread), cx), "the others are hidden");
    }
    // The reader below still shows the open conversation.
    assert!(cx.debug_bounds("reader-more").is_some());

    // Moving the selection reveals the new row and hides the old one.
    keys("down", cx);
    assert_eq!(super::selected_thread(&view, cx), Some(second));
    assert!(shown(&thread_row(second), cx));
    assert!(hidden(&thread_row(first), cx));

    keys("secondary-shift-p", cx);
    for thread in [first, second, third] {
        assert!(shown(&thread_row(thread), cx), "off again: every row shows");
    }
}

#[gpui::test]
fn hovering_a_hidden_row_reveals_nothing(cx: &mut TestAppContext) {
    let (_view, cx, harness) = open_workspace(cx, Setup::Mail);
    let second = harness.threads[1];
    cx.dispatch_action(TogglePrivacyMode);
    cx.run_until_parked();

    let bounds = cx
        .debug_bounds("thread-row-1")
        .expect("the second row is drawn");
    cx.simulate_mouse_move(bounds.center(), None, Modifiers::none());
    cx.run_until_parked();
    // The quick actions take the date's place, as without privacy mode,
    // and the row stays hidden.
    assert!(drawn(format!("{}-quick-archive", thread_row(second)), cx));
    assert!(hidden(&thread_row(second), cx));
    let labels = row_labels(cx);
    assert!(
        labels[1].starts_with("Hidden message"),
        "the hovered row is still hidden: {labels:?}"
    );
}

#[gpui::test]
fn search_results_and_the_outbox_hide_every_row_but_the_selected_one(cx: &mut TestAppContext) {
    let (view, cx, harness) =
        open_workspace_on(cx, Setup::Mail, |_| InitialView::Search("Quarterly"));
    cx.dispatch_action(TogglePrivacyMode);
    cx.run_until_parked();
    let selected = super::selected_thread(&view, cx);
    for thread in harness.threads.clone() {
        let row = format!("search-row-{thread}");
        if Some(thread) == selected {
            assert!(shown(&row, cx), "{row} is selected and shows");
        } else {
            assert!(hidden(&row, cx), "{row} is hidden");
        }
    }
    let labels = row_labels(cx);
    let hidden_count = labels
        .iter()
        .filter(|label| label.starts_with("Hidden message"))
        .count();
    assert_eq!(hidden_count, labels.len() - usize::from(selected.is_some()));
    // A hidden search hit says nothing of its folder either.
    assert!(
        labels
            .iter()
            .filter(|label| label.starts_with("Hidden message"))
            .all(|label| !label.contains("Inbox")),
        "{labels:?}"
    );

    let first = queue_test_message(&harness.store, "Salary review");
    let second = queue_test_message(&harness.store, "Doctor's results");
    view.update(cx, |view, cx| {
        view.refresh_from_store(cx);
        cx.notify();
    });
    cx.dispatch_action(ShowOutbox);
    cx.run_until_parked();
    let selected = cx.read_entity(&view, |view, _| view.selected_outbox_job_id);
    let (shown_job, hidden_job) = if selected == Some(second) {
        (second, first)
    } else {
        (first, second)
    };
    assert!(drawn(format!("outbox-row-{shown_job}-avatar"), cx));
    assert!(hidden(&format!("outbox-row-{hidden_job}"), cx));
    let labels = row_labels(cx);
    assert!(
        labels
            .iter()
            .any(|label| label.starts_with("Hidden message")),
        "{labels:?}"
    );
    let hidden_subject = if hidden_job == first {
        "Salary review"
    } else {
        "Doctor's results"
    };
    assert!(
        labels.iter().all(|label| !label.contains(hidden_subject)),
        "{labels:?}"
    );
}

#[gpui::test]
fn the_toolbar_and_the_palette_switch_it_and_say_when_it_is_on(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_workspace(cx, Setup::Mail);
    let toolbar_names = |cx: &mut VisualTestContext| {
        audit::start();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let entries = audit::finish();
        audit::labels(&entries, Role::Button)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert!(cx.debug_bounds("toolbar-privacy").is_some());
    assert!(toolbar_names(cx).contains(&crate::toolbar::PRIVACY_OFF_LABEL.to_owned()));

    // The palette lists the command.
    keys("secondary-k", cx);
    cx.simulate_input("privacy");
    cx.run_until_parked();
    let palette = cx
        .read_entity(&view, |view, _| {
            view.command_palette
                .as_ref()
                .map(|open| open.palette().clone())
        })
        .expect("the palette opens");
    let labels = cx.read_entity(&palette, |palette, _| palette.matching_labels());
    assert_eq!(
        labels.first().map(String::as_str),
        Some("Privacy Mode On/Off")
    );
    keys("enter", cx);
    assert!(privacy_on(cx), "the palette's entry turns it on");

    // While it is on, the toolbar says so in words.
    assert!(toolbar_names(cx).contains(&crate::toolbar::PRIVACY_ON_LABEL.to_owned()));
}

#[gpui::test]
fn it_is_remembered_and_settings_can_start_every_session_in_it(cx: &mut TestAppContext) {
    // On when Zmail last quit: on again.
    let (_view, cx, _harness) = open_workspace_with(
        cx,
        Setup::Mail,
        |_| InitialView::Inbox,
        |store| {
            store
                .update_ui_preferences(|preferences| preferences.privacy.on = true)
                .expect("saved");
        },
    );
    assert!(privacy_on(cx));
}

#[gpui::test]
fn starting_in_privacy_mode_turns_it_on_whatever_it_was(cx: &mut TestAppContext) {
    let (_view, cx, harness) = open_workspace_with(
        cx,
        Setup::Mail,
        |_| InitialView::Settings(SettingsSection::Privacy),
        |store| {
            store
                .update_ui_preferences(|preferences| preferences.privacy.start_on = true)
                .expect("saved");
        },
    );
    assert!(privacy_on(cx));
    assert!(saved(&harness).on, "starting in it saves it as on");

    // Settings → Privacy shows both rows and switches the mode at once.
    let (root, mut window_cx) = settings_window(cx);
    let privacy = root.read_with(&window_cx, |root, _| root.privacy().clone());
    let [now, at_start] = privacy.read_with(&window_cx, |privacy, _| privacy.privacy_selects());
    let selected = |select: &gpui::Entity<crate::components::Select>,
                    window_cx: &mut VisualTestContext| {
        select.read_with(window_cx, |select, _| select.selected_index())
    };
    assert_eq!(selected(&now, &mut window_cx), Some(1), "On");
    assert_eq!(selected(&at_start, &mut window_cx), Some(1), "Always On");
    pick(&now, 0, &mut window_cx);
    assert!(!privacy_on(cx), "Off applies at once");
    assert!(!saved(&harness).on);
    pick(&at_start, 0, &mut window_cx);
    assert!(!saved(&harness).start_on);
}

#[gpui::test]
fn notifications_say_only_new_mail_while_it_is_on(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);
    let notifier = cx.read_entity(&view, |view: &WorkspaceView, _| view.notifier.clone());
    assert!(notifier.shows_content());
    cx.dispatch_action(TogglePrivacyMode);
    cx.run_until_parked();
    assert!(!notifier.shows_content(), "privacy mode keeps content out");

    notifier.set_quiet(false);
    let account_id = harness.store.list_accounts().expect("accounts")[0].id;
    notifier.notify_new_mail(&NewMailBatch {
        account_id,
        account: "Work".to_owned(),
        arrivals: vec![NewMailArrival {
            subject: "Divorce papers".to_owned(),
            sender: "Ana Lawyer".to_owned(),
            mailbox: "INBOX".to_owned(),
            remote_thread_id: "thread-0".to_owned(),
        }],
    });
    cx.run_until_parked();
    let shown = cx.shown_system_notifications();
    let last = shown.last().expect("a notification is posted");
    for text in [last.title.as_ref(), last.body.as_ref()] {
        assert!(!text.contains("Divorce") && !text.contains("Ana"), "{text}");
    }

    // Off again: the saved choice (sender and subject) comes back.
    cx.dispatch_action(TogglePrivacyMode);
    cx.run_until_parked();
    assert!(notifier.shows_content());
}

#[gpui::test]
fn compose_windows_keep_the_subject_out_of_the_title_and_suggest_no_one(cx: &mut TestAppContext) {
    // The Inbox has mail from Kai Santos <kai@example.test>.
    let (_view, cx, compose, mut w, _harness) = new_draft(Setup::Mail, cx);
    cx.dispatch_action(TogglePrivacyMode);
    cx.run_until_parked();

    let subject = state(&compose, &mut w, |compose, _| compose.subject.clone());
    focus(&subject, &mut w);
    w.simulate_input("Quarterly report");
    w.run_until_parked();
    assert_eq!(w.window_title().as_deref(), Some("New Message"));

    let to = state(&compose, &mut w, |compose, _| compose.to.clone());
    let to_input = state(&compose, &mut w, |compose, cx| {
        compose.to.read(cx).input().clone()
    });
    focus(&to_input, &mut w);
    w.simulate_input("sant");
    w.run_until_parked();
    assert!(suggestions(&to, &mut w).is_empty(), "no one is suggested");

    // Off again: the title follows the subject and suggestions come back.
    cx.dispatch_action(TogglePrivacyMode);
    cx.run_until_parked();
    w.run_until_parked();
    assert_eq!(w.window_title().as_deref(), Some("Quarterly report"));
    w.simulate_input("o");
    w.run_until_parked();
    assert_eq!(suggestions(&to, &mut w), ["kai@example.test"]);
}
