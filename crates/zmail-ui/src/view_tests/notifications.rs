//! New-mail notifications (#288): what the sync service reports is posted
//! as a system notification, and clicking it opens that conversation.
//! Settings → Mail can leave the sender and subject out (#461).
//! GPUI's test platform records the posted notifications and simulates
//! the click; the operating systems' own click delivery is not covered.

use std::sync::Arc;

use gpui::{
    AppContext as _, Entity, SystemNotification, SystemNotificationResponse, VisualTestContext,
};
use zmail_notify::{NewMailArrival, NewMailBatch};

use super::settings::{pick, settings_window};
use super::{
    Harness, Setup, focused_pane, open_workspace, open_workspace_on, open_workspace_with,
    selected_thread,
};
use crate::components::Select;
use crate::notifications::MailNotifier;
use crate::pane::Pane;
use crate::settings::{self, SettingsSection, SettingsWindow};
use crate::{InitialView, ListMode, WorkspaceView};

fn notifier(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> Arc<MailNotifier> {
    cx.read_entity(view, |view, _| view.notifier.clone())
}

/// One arrival in Home's Inbox, as the sync service reports it.
fn home_arrival(harness: &Harness, remote_thread_id: &str) -> NewMailBatch {
    NewMailBatch {
        account_id: harness.home_account_id.expect("the Home account"),
        account: "Home".to_owned(),
        arrivals: vec![NewMailArrival {
            subject: format!("Home {remote_thread_id}"),
            sender: "Kai Santos".to_owned(),
            mailbox: "INBOX".to_owned(),
            remote_thread_id: remote_thread_id.to_owned(),
        }],
    }
}

/// Reports `batch` with the window in the background and returns the
/// notification it posted.
fn posted(
    view: &Entity<WorkspaceView>,
    batch: &NewMailBatch,
    cx: &mut VisualTestContext,
) -> SystemNotification {
    let notifier = notifier(view, cx);
    notifier.set_quiet(false);
    let before = cx.shown_system_notifications().len();
    notifier.notify_new_mail(batch);
    cx.run_until_parked();
    let shown = cx.shown_system_notifications();
    assert_eq!(shown.len(), before + 1, "a notification is posted");
    shown.last().expect("a notification is posted").clone()
}

/// Reports `batch` with the window in the background and returns the tag
/// of the notification it posted.
fn post(view: &Entity<WorkspaceView>, batch: &NewMailBatch, cx: &mut VisualTestContext) -> String {
    posted(view, batch, cx).tag.to_string()
}

/// Whether a notification names Home's arrival `remote_thread_id`: its
/// subject or its sender, in the title or the body.
fn names_the_arrival(shown: &SystemNotification, remote_thread_id: &str) -> bool {
    let subject = format!("Home {remote_thread_id}");
    [shown.title.as_ref(), shown.body.as_ref()]
        .into_iter()
        .any(|text| text.contains(&subject) || text.contains("Kai Santos"))
}

/// Opens Settings on Mail and returns its window's root and context.
fn mail_settings(cx: &mut VisualTestContext) -> (Entity<SettingsWindow>, VisualTestContext) {
    cx.update(|_, cx| settings::open(Some(SettingsSection::Mail), cx));
    cx.run_until_parked();
    settings_window(cx)
}

/// Settings → Mail's picker that shows `label`.
fn mail_picker_showing(
    label: &str,
    root: &Entity<SettingsWindow>,
    window_cx: &mut VisualTestContext,
) -> Entity<Select> {
    root.read_with(window_cx, |root, cx| root.mail().read(cx).selects())
        .into_iter()
        .find(|select| {
            select.read_with(window_cx, |select, _| {
                select
                    .selected_label()
                    .is_some_and(|selected| selected.as_ref() == label)
            })
        })
        .unwrap_or_else(|| panic!("Settings → Mail has a picker showing {label:?}"))
}

fn click(tag: &str, cx: &mut VisualTestContext) {
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: tag.to_owned().into(),
        action_id: None,
    });
    cx.run_until_parked();
}

#[gpui::test]
fn reported_mail_is_posted_with_an_opaque_tag(cx: &mut gpui::TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Accounts);
    let tag = post(&view, &home_arrival(&harness, "oldest"), cx);

    let shown = cx.shown_system_notifications();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].title.as_ref(), "New mail: Home oldest");
    assert!(shown[0].body.contains("Home"), "{}", shown[0].body);
    assert!(shown[0].actions.is_empty());
    assert!(
        !tag.contains("oldest") && !tag.contains("INBOX"),
        "the tag carries no server ids: {tag}"
    );

    // While the window is focused, nothing is posted.
    let notifier = notifier(&view, cx);
    notifier.set_quiet(true);
    notifier.notify_new_mail(&home_arrival(&harness, "newest"));
    cx.run_until_parked();
    assert_eq!(cx.shown_system_notifications().len(), 1);
}

#[gpui::test]
fn clicking_a_notification_opens_its_conversation_in_another_account(
    cx: &mut gpui::TestAppContext,
) {
    // A search is open in the Work account's Inbox.
    let (view, cx, harness) =
        open_workspace_on(cx, Setup::Accounts, |_| InitialView::Search("Quarterly"));
    let work_inbox = harness.inbox_id.expect("Work's Inbox");
    assert_eq!(
        cx.read_entity(&view, |view, _| (view.selected_mailbox_id, view.list_mode)),
        (Some(work_inbox), ListMode::Search)
    );

    let tag = post(&view, &home_arrival(&harness, "oldest"), cx);
    click(&tag, cx);

    let oldest = harness.home_threads[1];
    assert_eq!(selected_thread(&view, cx), Some(oldest));
    assert_eq!(
        cx.read_entity(&view, |view, _| (
            view.selected_account_id,
            view.selected_mailbox_id,
            view.list_mode,
        )),
        (
            harness.home_account_id,
            harness.home_inbox_id,
            ListMode::Mail
        ),
        "the conversation opens selected in its own mailbox"
    );
    assert_eq!(focused_pane(&view, cx), Some(Pane::Detail));
    assert!(
        cx.read_entity(&view, |view, cx| view
            .reader
            .read(cx)
            .state()
            .thread
            .as_ref()
            .is_some_and(|thread| thread.id == oldest)),
        "the reader shows the conversation"
    );
}

#[gpui::test]
fn clicking_a_notification_for_a_gone_conversation_changes_nothing(cx: &mut gpui::TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Accounts);
    let before = cx.read_entity(&view, |view, _| {
        (view.selected_mailbox_id, view.selected_thread_id)
    });

    let tag = post(&view, &home_arrival(&harness, "moved-away"), cx);
    click(&tag, cx);
    // A tag from an earlier run is not known at all.
    click("new-mail-999", cx);

    assert_eq!(
        cx.read_entity(&view, |view, _| (
            view.selected_mailbox_id,
            view.selected_thread_id
        )),
        before
    );
}

#[gpui::test]
fn notifications_can_show_only_new_mail(cx: &mut gpui::TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Accounts);
    let (root, mut window_cx) = mail_settings(cx);
    // Sender and subject show by default.
    let content = mail_picker_showing("Sender and subject", &root, &mut window_cx);
    let shown = posted(&view, &home_arrival(&harness, "first"), cx);
    assert!(names_the_arrival(&shown, "first"), "{shown:?}");

    // Only "New mail": the next notification names neither.
    pick(&content, 1, &mut window_cx);
    cx.run_until_parked();
    assert!(
        !harness
            .store
            .ui_preferences()
            .expect("the preferences load")
            .notifications
            .show_content
    );
    let shown = posted(&view, &home_arrival(&harness, "hidden"), cx);
    assert_eq!(shown.title.as_ref(), "New mail");
    assert!(!names_the_arrival(&shown, "hidden"), "{shown:?}");
    assert!(shown.body.contains("Home"), "it still names the account");

    // Back to the sender and subject.
    pick(&content, 0, &mut window_cx);
    cx.run_until_parked();
    let shown = posted(&view, &home_arrival(&harness, "shown"), cx);
    assert_eq!(shown.title.as_ref(), "New mail: Home shown");
    assert!(shown.body.contains("Kai Santos"), "{shown:?}");

    // The row only matters while notifications are on.
    assert!(!content.read_with(&window_cx, |select, _| select.is_disabled()));
    // The first picker showing On is New mail notifications'.
    let notifications = mail_picker_showing("On", &root, &mut window_cx);
    pick(&notifications, 1, &mut window_cx);
    assert!(content.read_with(&window_cx, |select, _| select.is_disabled()));
    pick(&notifications, 0, &mut window_cx);
    assert!(!content.read_with(&window_cx, |select, _| select.is_disabled()));
}

#[gpui::test]
fn showing_only_new_mail_survives_a_restart(cx: &mut gpui::TestAppContext) {
    let (view, cx, harness) = open_workspace_with(
        cx,
        Setup::Accounts,
        |_| InitialView::Inbox,
        |store| {
            store
                .update_ui_preferences(|preferences| {
                    preferences.notifications.show_content = false;
                })
                .expect("the preferences save");
        },
    );
    let shown = posted(&view, &home_arrival(&harness, "after-restart"), cx);
    assert_eq!(shown.title.as_ref(), "New mail");
    assert!(!names_the_arrival(&shown, "after-restart"), "{shown:?}");

    let (root, mut window_cx) = mail_settings(cx);
    mail_picker_showing("Only 'New mail'", &root, &mut window_cx);
}
