//! Send Later in the terminal (#138): `l` at `^X`'s question asks when, a
//! preset by number or a typed date and time, and the message waits in
//! the Outbox saying when it goes, where `D` takes it back.

use crossterm::event::KeyCode;
use zmail_core::{DraftState, OutboxJobState};

use super::{
    app_with, control, draw, environment, key, keys, open_work_inbox, seeded_store, text_of,
};
use crate::app::{App, Prompt, Screen, TextPurpose};
use crate::compose::Confirm;

fn status(app: &App) -> &str {
    app.status.as_deref().unwrap_or_default()
}

fn type_text(app: &mut App, text: &str) {
    for ch in text.chars() {
        key(app, KeyCode::Char(ch));
    }
}

#[test]
fn l_at_the_send_question_schedules_the_message_for_a_typed_time() {
    let store = seeded_store();
    let mut app = app_with(store.clone(), environment());
    open_work_inbox(&mut app, 80, 24);
    keys(&mut app, "c");
    type_text(&mut app, "ada@example.com");
    key(&mut app, KeyCode::Down);
    control(&mut app, 'x');
    assert_eq!(app.prompt, Some(Prompt::Confirm(Confirm::Send)));
    let bar = text_of(&draw(&mut app, 80, 24));
    assert!(bar.contains("Send message? (y/n, l later)"), "{bar}");

    keys(&mut app, "l");
    assert!(matches!(
        app.prompt,
        Some(Prompt::Text {
            purpose: TextPurpose::SendLater,
            ..
        })
    ));
    // Unreadable, then passed: it asks again, keeping what was typed.
    type_text(&mut app, "soon");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        status(&app),
        "Type a date and time, such as 2026-12-05 09:00."
    );
    assert!(matches!(
        &app.prompt,
        Some(Prompt::Text { purpose: TextPurpose::SendLater, input }) if input == "soon"
    ));
    for _ in 0.."soon".len() {
        key(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "2001-01-01 09:00");
    key(&mut app, KeyCode::Enter);
    assert_eq!(status(&app), "That time has passed. Pick a later one.");
    assert!(store.list_outbox_jobs(None).expect("jobs").is_empty());

    for _ in 0.."2001-01-01 09:00".len() {
        key(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "2099-01-05 09:30");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        app.screen,
        super::Screen::Index,
        "back where compose started"
    );
    assert!(
        status(&app).starts_with("Scheduled for Mon 5 Jan 2099, "),
        "{}",
        status(&app)
    );
    assert!(status(&app).contains("Zmail must be running then"));
    let jobs = store.list_outbox_jobs(None).expect("jobs");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, OutboxJobState::Queued);
    assert!(jobs[0].scheduled_for().is_some());
    let draft_id = jobs[0].draft_id;

    // The Outbox says when it goes; D takes it back to the postponed
    // messages.
    keys(&mut app, "mt");
    assert_eq!(app.screen, Screen::Outbox);
    let screen = text_of(&draw(&mut app, 160, 48));
    assert!(screen.contains("Scheduled for Mon 5 Jan 2099"), "{screen}");
    keys(&mut app, "d");
    assert!(store.list_outbox_jobs(None).expect("jobs").is_empty());
    assert_eq!(
        store
            .draft_detail(draft_id)
            .expect("loads")
            .expect("exists")
            .state,
        DraftState::Editing
    );
}

#[test]
fn n_at_the_send_question_still_sends_nothing() {
    let store = seeded_store();
    let mut app = app_with(store.clone(), environment());
    open_work_inbox(&mut app, 80, 24);
    keys(&mut app, "c");
    type_text(&mut app, "ada@example.com");
    control(&mut app, 'x');
    keys(&mut app, "l");
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.prompt, None);
    assert_eq!(app.screen, Screen::Compose, "still writing");
    assert!(store.list_outbox_jobs(None).expect("jobs").is_empty());
}
