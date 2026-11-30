//! Follow-up reminders (#138): Remind Me If No Reply… asks when, the
//! conversation stays where it is, the Reminders view lists it, and
//! Cancel Reminder and Undo take it back.

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use zmail_core::{VirtualMailbox, follow_up::FollowUpState, time::HourCycle};

use super::{
    Setup, click, focus, keys, mailbox_of, open_workspace, open_workspace_on, right_click_row,
    selected_thread, toasts,
};
use crate::{InitialView, WorkspaceView};

/// The dialog's preset labels while it shows.
fn dialog(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> Option<Vec<String>> {
    cx.read_entity(view, |view, _| {
        view.follow_up_dialog.showing(HourCycle::H24)
    })
}

fn reminder(store: &zmail_store::LocalStore, thread_id: i64) -> Option<FollowUpState> {
    store
        .follow_up_states(&[thread_id])
        .expect("states load")
        .remove(&thread_id)
}

#[gpui::test]
fn remind_me_asks_when_and_leaves_the_conversation_where_it_is(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);
    let threads = harness.threads.clone();
    assert_eq!(selected_thread(&view, cx), Some(threads[0]));

    cx.dispatch_action(crate::actions::RemindIfNoReply);
    cx.run_until_parked();
    let presets = dialog(&view, cx).expect("the dialog opens");
    assert_eq!(presets.len(), 2, "{presets:?}");
    assert!(presets[0].starts_with("In 2 days \u{00B7} "), "{presets:?}");
    assert!(presets[1].starts_with("In a week \u{00B7} "), "{presets:?}");
    // Escape closes it, setting nothing.
    keys("escape", cx);
    assert_eq!(dialog(&view, cx), None);
    assert_eq!(reminder(&harness.store, threads[0]), None);

    cx.dispatch_action(crate::actions::RemindIfNoReply);
    cx.run_until_parked();
    click("follow-up-preset-0", cx);
    assert_eq!(dialog(&view, cx), None);
    assert!(matches!(
        reminder(&harness.store, threads[0]),
        Some(FollowUpState::Waiting { .. })
    ));
    assert_eq!(mailbox_of(&harness, threads[0]), harness.inbox_id);
    assert_eq!(selected_thread(&view, cx), Some(threads[0]), "it stays");
    assert_eq!(toasts(&view, cx), ["Reminder set"]);

    // The Reminders view lists it, and Cancel Reminder takes it off.
    view.update(cx, |view, cx| {
        view.select_virtual_mailbox(VirtualMailbox::Reminders, cx)
    });
    cx.run_until_parked();
    assert_eq!(selected_thread(&view, cx), Some(threads[0]));
    cx.dispatch_action(crate::actions::CancelReminder);
    cx.run_until_parked();
    assert_eq!(reminder(&harness.store, threads[0]), None);
    assert_eq!(toasts(&view, cx), ["Reminder cancelled"]);
    assert_eq!(mailbox_of(&harness, threads[0]), harness.inbox_id);

    // Undo puts it back.
    keys("secondary-z", cx);
    assert!(reminder(&harness.store, threads[0]).is_some());
}

#[gpui::test]
fn a_typed_time_must_be_ahead(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);
    let first = harness.threads[0];

    cx.dispatch_action(crate::actions::RemindIfNoReply);
    cx.run_until_parked();
    let field = cx.read_entity(&view, |view, _| view.follow_up_dialog.custom_field());
    focus(&field, cx);
    cx.simulate_input("2001-02-03 04:05");
    keys("enter", cx);
    assert!(dialog(&view, cx).is_some(), "it stays open");
    assert_eq!(
        cx.read_entity(&view, |view, _| view.follow_up_dialog.error()),
        Some("That time has passed. Pick a later one.")
    );
    assert_eq!(reminder(&harness.store, first), None);

    field.update(cx, |field, cx| field.clear(cx));
    cx.simulate_input("2099-12-31 09:30");
    click("follow-up-custom", cx);
    assert_eq!(dialog(&view, cx), None);
    let Some(FollowUpState::Waiting { remind_at }) = reminder(&harness.store, first) else {
        panic!("a reminder is set");
    };
    assert!(
        remind_at.starts_with("2099-12-31T") || remind_at.starts_with("2100-01-01T"),
        "{remind_at}"
    );
}

#[gpui::test]
fn the_context_menu_offers_cancel_reminder_once_one_is_set(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);
    let threads = harness.threads.clone();

    let labels = right_click_row(&view, 1, cx);
    assert!(labels.iter().any(|label| label == "Remind Me If No Reply…"));
    assert!(!labels.iter().any(|label| label == "Cancel Reminder"));
    keys("escape", cx);

    harness
        .store
        .thread_batch(|batch| {
            batch.set_follow_up_reminder(threads[1], "2099-01-01T08:00:00Z", "2026-03-25T09:00:00Z")
        })
        .expect("batch")
        .expect("sets");
    view.update(cx, |view, cx| view.refresh_from_store(cx));
    cx.run_until_parked();

    let labels = right_click_row(&view, 1, cx);
    assert!(labels.iter().any(|label| label == "Cancel Reminder"));
}

#[gpui::test]
fn the_window_can_open_on_the_reminder_picker(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_workspace_on(cx, Setup::Mail, |harness| {
        InitialView::ReminderPicker(harness.threads[0])
    });
    cx.run_until_parked();
    assert!(dialog(&view, cx).is_some());
}

#[gpui::test]
fn remind_me_needs_a_conversation(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_workspace(cx, Setup::NoAccount);
    cx.dispatch_action(crate::actions::RemindIfNoReply);
    cx.run_until_parked();
    assert_eq!(dialog(&view, cx), None);
}
