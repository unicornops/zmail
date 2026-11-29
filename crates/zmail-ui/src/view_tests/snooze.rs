//! Snooze (#138): Snooze… asks when, the conversation waits in the
//! Snoozed folder and the Snoozed view says when it comes back, and
//! Unsnooze and Undo bring it back.

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use zmail_core::{
    AccountSyncSnapshot, MailboxRole, MailboxSnapshot, VirtualMailbox, time::HourCycle,
};
use zmail_store::LocalStore;

use super::{
    Setup, click, focus, keys, mailbox_of, open_workspace, open_workspace_with, selected_thread,
    toasts,
};
use crate::{InitialView, WorkspaceView};

/// Gives the account a Snoozed folder, as its first snooze would.
fn add_snoozed_folder(store: &LocalStore) {
    let account_id = store.list_accounts().expect("accounts load")[0].id;
    store
        .merge_account_snapshot(
            account_id,
            &AccountSyncSnapshot {
                checkpoint: "test".to_owned(),
                detail: "test".to_owned(),
                identities: None,
                mailboxes: vec![MailboxSnapshot {
                    name: "Snoozed".to_owned(),
                    role: Some("snoozed".to_owned()),
                    ..MailboxSnapshot::default()
                }],
            },
        )
        .expect("the folder is added");
}

fn snoozed_folder(store: &LocalStore) -> i64 {
    let account_id = store.list_accounts().expect("accounts load")[0].id;
    store
        .snoozed_mailbox_id(account_id)
        .expect("lookup")
        .expect("a Snoozed folder")
}

/// The dialog's preset labels while it shows.
fn dialog(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> Option<Vec<String>> {
    cx.read_entity(view, |view, _| view.snooze_dialog.showing(HourCycle::H24))
}

#[gpui::test]
fn snooze_asks_when_and_the_snoozed_view_brings_it_back(cx: &mut TestAppContext) {
    let (view, cx, harness) =
        open_workspace_with(cx, Setup::Mail, |_| InitialView::Inbox, add_snoozed_folder);
    let threads = harness.threads.clone();
    let snoozed = snoozed_folder(&harness.store);
    assert_eq!(selected_thread(&view, cx), Some(threads[0]));

    keys("secondary-shift-h", cx);
    let presets = dialog(&view, cx).expect("the dialog opens");
    assert!(
        presets
            .iter()
            .any(|label| label.starts_with("Tomorrow morning \u{00B7} Tomorrow, 08:00")),
        "{presets:?}"
    );
    // Which others show depends on the day the test runs.
    assert!((1..=4).contains(&presets.len()), "{presets:?}");
    // Escape closes it, snoozing nothing.
    keys("escape", cx);
    assert_eq!(dialog(&view, cx), None);
    assert_eq!(mailbox_of(&harness, threads[0]), harness.inbox_id);

    keys("secondary-shift-h", cx);
    click("snooze-preset-0", cx);
    assert_eq!(dialog(&view, cx), None);
    assert_eq!(mailbox_of(&harness, threads[0]), Some(snoozed));
    assert_eq!(toasts(&view, cx), ["Conversation snoozed"]);
    assert_eq!(
        selected_thread(&view, cx),
        Some(threads[1]),
        "the row below takes its place"
    );
    assert!(
        harness
            .store
            .snooze_wake_times(&[threads[0]])
            .expect("times")
            .contains_key(&threads[0])
    );

    // The Snoozed view lists it; Unsnooze puts it back in the Inbox.
    view.update(cx, |view, cx| {
        view.select_virtual_mailbox(VirtualMailbox::Unified(MailboxRole::Snoozed), cx)
    });
    cx.run_until_parked();
    assert_eq!(selected_thread(&view, cx), Some(threads[0]));
    cx.dispatch_action(crate::actions::Unsnooze);
    cx.run_until_parked();
    assert_eq!(mailbox_of(&harness, threads[0]), harness.inbox_id);
    assert_eq!(toasts(&view, cx), ["Conversation unsnoozed"]);
    assert!(
        harness
            .store
            .snooze_wake_times(&[threads[0]])
            .expect("times")
            .is_empty()
    );

    // Undo snoozes it again, until the same time.
    keys("secondary-z", cx);
    assert_eq!(mailbox_of(&harness, threads[0]), Some(snoozed));
}

#[gpui::test]
fn a_typed_time_must_be_ahead(cx: &mut TestAppContext) {
    let (view, cx, harness) =
        open_workspace_with(cx, Setup::Mail, |_| InitialView::Inbox, add_snoozed_folder);
    let first = harness.threads[0];
    let snoozed = snoozed_folder(&harness.store);

    keys("secondary-shift-h", cx);
    let field = cx.read_entity(&view, |view, _| view.snooze_dialog.custom_field());
    focus(&field, cx);
    cx.simulate_input("2001-02-03 04:05");
    keys("enter", cx);
    assert!(dialog(&view, cx).is_some(), "it stays open");
    assert_eq!(
        cx.read_entity(&view, |view, _| view.snooze_dialog.error()),
        Some("That time has passed. Pick a later one.")
    );
    assert_eq!(mailbox_of(&harness, first), harness.inbox_id);

    field.update(cx, |field, cx| field.clear(cx));
    cx.simulate_input("2099-12-31 09:30");
    assert_eq!(
        cx.read_entity(&view, |view, _| view.snooze_dialog.error()),
        None,
        "typing clears the error"
    );
    click("snooze-custom", cx);
    assert_eq!(dialog(&view, cx), None);
    assert_eq!(mailbox_of(&harness, first), Some(snoozed));
    let wake = harness
        .store
        .snooze_wake_times(&[first])
        .expect("times")
        .remove(&first)
        .expect("a wake time");
    assert!(
        wake.starts_with("2099-12-31T") || wake.starts_with("2100-01-01T"),
        "{wake}"
    );
}

#[gpui::test]
fn snooze_needs_a_conversation(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_workspace(cx, Setup::NoAccount);
    keys("secondary-shift-h", cx);
    assert_eq!(dialog(&view, cx), None);
}
