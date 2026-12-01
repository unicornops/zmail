//! Send Later (#138): compose's Send Later… asks when, through Send's own
//! checks, and the message waits in the Outbox, saying Zmail must be open
//! then; the Outbox shows when it goes and can send it now, move it, edit
//! it or put it back in Drafts.

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use zmail_core::{
    DraftState, NewDraft, OutboxJobState, OutboxJobSummary, send_later::presets,
    snooze::CustomTimeError, time::Stamp,
};

use super::{
    Harness, Setup, click, click_toast_undo, compose_window, focus, keys, open_workspace, toasts,
};
use crate::WorkspaceView;
use crate::actions::ShowOutbox;
use crate::compose::ComposeView;
use crate::compose::send_checks::SendCheck;
use crate::send_later::SendLaterPicker;

/// Opens the workspace with a draft to Kai stored and opened in its
/// compose window, with `subject`.
fn open_draft<'a>(
    subject: &str,
    cx: &'a mut TestAppContext,
) -> (
    Entity<WorkspaceView>,
    &'a mut VisualTestContext,
    Entity<ComposeView>,
    VisualTestContext,
    i64,
    Harness,
) {
    let (view, main, harness) = open_workspace(cx, Setup::Account);
    let account_id = harness.store.list_accounts().expect("accounts load")[0].id;
    let identity_id = harness
        .store
        .list_identities(account_id)
        .expect("identities load")[0]
        .id;
    let draft_id = harness
        .store
        .create_draft(&NewDraft {
            account_id,
            identity_id,
            to: vec!["kai@example.test".to_owned()],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: subject.to_owned(),
            body: "See you on Monday.".to_owned(),
            threading: Default::default(),
        })
        .expect("the draft is stored");
    main.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.open_draft_in_window(draft_id, true, window, cx)
        })
    });
    main.run_until_parked();
    let (compose, mut w) = compose_window(&view, main);
    w.update(|window, _| window.activate_window());
    w.run_until_parked();
    (view, main, compose, w, draft_id, harness)
}

fn picker(
    compose: &Entity<ComposeView>,
    cx: &mut VisualTestContext,
) -> Option<Entity<SendLaterPicker>> {
    cx.read_entity(compose, |compose, _| compose.send_later_picker())
}

fn jobs(harness: &Harness) -> Vec<OutboxJobSummary> {
    harness.store.list_outbox_jobs(None).expect("jobs load")
}

fn draft_state(harness: &Harness, draft_id: i64) -> DraftState {
    harness
        .store
        .draft_detail(draft_id)
        .expect("the draft loads")
        .expect("the draft exists")
        .state
}

#[gpui::test]
fn send_later_schedules_the_draft_and_says_zmail_must_be_open(cx: &mut TestAppContext) {
    let (view, main, compose, mut w, draft_id, harness) = open_draft("Monday", cx);
    assert!(
        w.debug_bounds("compose-window-send-later").is_some()
            || w.debug_bounds("compose-send-later").is_some(),
        "Send Later… sits beside Send"
    );

    keys("secondary-shift-enter", &mut w);
    let dialog = picker(&compose, &mut w).expect("the dialog opens");
    let labels = w.read_entity(&dialog, |picker, _| picker.preset_labels());
    assert!(
        labels[0].starts_with("Tomorrow morning \u{00B7} Tomorrow, "),
        "{labels:?}"
    );
    assert!(
        labels
            .iter()
            .any(|label| label.starts_with("Tomorrow afternoon"))
    );
    assert!(
        w.debug_bounds("send-later-note").is_some(),
        "it says Zmail must be open then"
    );
    assert!(jobs(&harness).is_empty(), "nothing is queued yet");

    let expected = presets(&zmail_core::time::now())[0].1;
    click("send-later-preset-0", &mut w);

    // The window closes; the message waits in the Outbox for its time.
    assert!(main.read_entity(&view, |view, _| view.compose_windows.is_empty()));
    let outbox = jobs(&harness);
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].scheduled_for(), Some(expected));
    assert_eq!(draft_state(&harness, draft_id), DraftState::Queued);
    let shown = toasts(&view, main);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert!(
        shown[0].starts_with("Scheduled for Tomorrow, "),
        "{shown:?}"
    );
    assert!(shown[0].ends_with("Zmail must be open then to send it."));

    // No outbox pass sends it early: not Send's, not the poll's.
    let sync = main.read_entity(&view, |view, _| view.sync_service.clone());
    assert_eq!(
        sync.process_outbox_and_wait(None).expect("the pass runs"),
        0
    );
    assert_eq!(jobs(&harness)[0].attempt_count, 0);
    assert!(harness.sends.would_have_sent().is_empty());

    // Undo takes it back to a draft, in its window.
    click_toast_undo(&view, main);
    assert!(jobs(&harness).is_empty());
    assert_eq!(draft_state(&harness, draft_id), DraftState::Editing);
    let (reopened, w) = compose_window(&view, main);
    assert!(w.read_entity(&reopened, |compose, _| compose.draft_id()) == Some(draft_id));
}

#[gpui::test]
fn a_typed_time_is_checked_and_sends_checks_still_ask(cx: &mut TestAppContext) {
    let (_view, _main, compose, mut w, draft_id, harness) = open_draft("", cx);
    // Send Later… sits in the title bar beside Send, or below the fields
    // where the platform puts Send there.
    if w.debug_bounds("compose-window-send-later").is_some() {
        click("compose-window-send-later", &mut w);
    } else {
        click("compose-send-later", &mut w);
    }
    let dialog = picker(&compose, &mut w).expect("the dialog opens");
    let field = w.read_entity(&dialog, |picker, _| picker.custom_field());

    focus(&field, &mut w);
    w.simulate_input("next week");
    keys("enter", &mut w);
    assert_eq!(
        w.read_entity(&dialog, |picker, _| picker.error()),
        Some(CustomTimeError::Unreadable.message())
    );
    focus(&field, &mut w);
    keys("secondary-a backspace", &mut w);
    w.simulate_input("2001-01-01 09:00");
    click("send-later-confirm", &mut w);
    assert_eq!(
        w.read_entity(&dialog, |picker, _| picker.error()),
        Some(CustomTimeError::InThePast.message())
    );
    assert!(jobs(&harness).is_empty());

    focus(&field, &mut w);
    keys("secondary-a backspace", &mut w);
    w.simulate_input("2099-01-05 09:30");
    keys("enter", &mut w);
    assert!(picker(&compose, &mut w).is_none(), "the dialog closes");

    // The draft has no subject: Send's question comes first.
    assert_eq!(
        w.read_entity(&compose, |compose, _| compose.send_check()),
        Some(SendCheck::NoSubject)
    );
    assert!(jobs(&harness).is_empty());
    click("send-check-confirm", &mut w);
    let outbox = jobs(&harness);
    assert_eq!(outbox.len(), 1);
    let at = outbox[0].scheduled_for().expect("scheduled");
    assert_eq!(
        at.local_minute(&zmail_core::time::system_zone()),
        zmail_core::time::Date::new(2099, 1, 5)
            .and_then(|day| day.at(9, 30, &zmail_core::time::system_zone()))
            .expect("a time")
            .local_minute(&zmail_core::time::system_zone())
    );
    assert_eq!(draft_state(&harness, draft_id), DraftState::Queued);
}

#[gpui::test]
fn cancelling_the_dialog_or_the_question_sends_nothing(cx: &mut TestAppContext) {
    let (_view, _main, compose, mut w, draft_id, harness) = open_draft("", cx);
    keys("secondary-shift-enter", &mut w);
    assert!(picker(&compose, &mut w).is_some());
    click("send-later-cancel", &mut w);
    assert!(picker(&compose, &mut w).is_none());
    assert!(jobs(&harness).is_empty());

    keys("secondary-shift-enter", &mut w);
    click("send-later-preset-0", &mut w);
    assert_eq!(
        w.read_entity(&compose, |compose, _| compose.send_check()),
        Some(SendCheck::NoSubject)
    );
    click("send-check-cancel", &mut w);
    assert!(jobs(&harness).is_empty());
    assert_eq!(draft_state(&harness, draft_id), DraftState::Editing);

    // A plain Send afterwards is a send now, not the time picked before.
    keys("secondary-enter", &mut w);
    click("send-check-confirm", &mut w);
    let outbox = jobs(&harness);
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].scheduled_for(), None);
}

/// Stores a draft to Kai scheduled for `seconds` from now, and returns
/// its job.
fn schedule(harness: &Harness, seconds: i64) -> i64 {
    let account_id = harness.store.list_accounts().expect("accounts")[0].id;
    let identity_id = harness
        .store
        .list_identities(account_id)
        .expect("identities")[0]
        .id;
    let draft_id = harness
        .store
        .create_draft(&NewDraft {
            account_id,
            identity_id,
            to: vec!["kai@example.test".to_owned()],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Quarterly figures".to_owned(),
            body: "Attached.".to_owned(),
            threading: Default::default(),
        })
        .expect("the draft is stored");
    let at = Stamp::from_seconds(Stamp::now().seconds() + seconds).expect("a time");
    harness
        .store
        .schedule_draft(draft_id, at)
        .expect("scheduled")
}

fn show_outbox(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        view.refresh_from_store(cx);
        cx.notify();
    });
    cx.run_until_parked();
    cx.dispatch_action(ShowOutbox);
    cx.run_until_parked();
}

fn job(harness: &Harness, job_id: i64) -> Option<OutboxJobSummary> {
    jobs(harness).into_iter().find(|job| job.id == job_id)
}

#[gpui::test]
fn the_outbox_shows_a_scheduled_message_and_changes_its_time(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);
    let job_id = schedule(&harness, 3 * 24 * 3_600);
    show_outbox(&view, cx);

    let shown = cx
        .read_entity(&view, |view, cx| {
            view.outbox_detail.read(cx).state().job.clone()
        })
        .expect("the message shows");
    assert_eq!(shown.id, job_id);
    assert!(cx.debug_bounds("outbox-detail-running-note").is_some());
    assert!(cx.debug_bounds("outbox-detail-send-now").is_some());
    assert!(cx.debug_bounds("outbox-detail-retry").is_none());

    // Change Time…: the dialog, then the first preset.
    click("outbox-detail-reschedule", cx);
    assert!(
        cx.read_entity(&view, |view, cx| view
            .outbox_detail
            .read(cx)
            .send_later_picker())
            .is_some(),
        "the dialog opens"
    );
    let expected = presets(&zmail_core::time::now())[0].1;
    click("send-later-preset-0", cx);
    assert_eq!(
        job(&harness, job_id).and_then(|job| job.scheduled_for()),
        Some(expected)
    );
    let shown = toasts(&view, cx);
    assert!(
        shown
            .last()
            .is_some_and(|toast| toast.starts_with("Scheduled for Tomorrow, ")),
        "{shown:?}"
    );
}

#[gpui::test]
fn send_now_sends_a_scheduled_message_with_undo(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);
    let job_id = schedule(&harness, 3_600);
    show_outbox(&view, cx);
    click("outbox-detail-send-now", cx);
    let now = job(&harness, job_id).expect("still in the Outbox");
    assert_eq!(now.scheduled_for(), None, "it is a send now");
    assert_eq!(now.state, OutboxJobState::Queued, "waiting out Undo Send");
    assert_eq!(toasts(&view, cx), ["Sending message…"]);
    click_toast_undo(&view, cx);
    assert_eq!(job(&harness, job_id), None, "Undo takes it back");
}

#[gpui::test]
fn move_to_drafts_takes_a_scheduled_message_back(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);
    let job_id = schedule(&harness, 3_600);
    let draft_id = job(&harness, job_id).expect("the job").draft_id;
    show_outbox(&view, cx);
    click("outbox-detail-unschedule", cx);
    assert_eq!(job(&harness, job_id), None);
    assert_eq!(draft_state(&harness, draft_id), DraftState::Editing);
    assert_eq!(
        toasts(&view, cx),
        ["Scheduled send cancelled. The message is in Drafts."]
    );
}
