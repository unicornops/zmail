//! Privacy mode (#501, ADR 0010): `H` hides the sender and subject of
//! every message but the one under the cursor, in the Message Index, the
//! Outbox and the postponed messages; the title bar says PRIVACY; new mail
//! and Compose's address completion say nothing of anyone; and the mode
//! is saved for the desktop app too, with a Setup row to start in it.

use std::sync::{Arc, mpsc};

use crossterm::event::{KeyCode, MouseButton, MouseEventKind};
use zmail_core::time::HourCycle;
use zmail_notify::{NewMailArrival, NewMailBatch};

use super::{
    app, app_with, assert_snapshot, control, draw, environment, key, keys, mouse, now,
    open_work_inbox, row_of, seeded_store, text_of,
};
use crate::app::{App, AppOptions, Effect, Screen};

fn saved(app: &App) -> zmail_core::preferences::PrivacyPreferences {
    app.store
        .ui_preferences()
        .expect("the preferences load")
        .privacy
}

/// The Message Index's rows, without the title bar, status and commands.
fn index_rows(screen: &str) -> Vec<&str> {
    screen.lines().skip(1).take(4).collect()
}

#[test]
fn h_hides_every_message_but_the_one_under_the_cursor() {
    for (width, height) in [(80, 24), (160, 48)] {
        let mut app = app();
        let buffer = open_work_inbox(&mut app, width, height);
        assert!(text_of(&buffer).contains("Harbour newsletter"));
        keys(&mut app, "h");
        assert!(app.privacy.on);
        assert!(saved(&app).on, "saved for both frontends");
        let buffer = draw(&mut app, width, height);
        let size = format!("{width}x{height}");
        assert_snapshot(&format!("message-index-privacy-{size}"), &buffer);
        let screen = text_of(&buffer);
        assert!(
            screen
                .lines()
                .next()
                .is_some_and(|title| title.contains("PRIVACY"))
        );
        let rows = index_rows(&screen);
        assert!(rows[0].contains("Launch plan"), "{screen}");
        for hidden in ["Harbour", "山田", "Billing", "Invoice"] {
            assert!(
                rows.iter().all(|row| !row.contains(hidden)),
                "{hidden} is hidden:\n{screen}"
            );
        }
        // The marks and dates stay.
        assert!(
            rows[1].contains('N') && rows[1].contains("Yesterday"),
            "{screen}"
        );
        assert!(rows[2].contains('@') && rows[2].contains("Mon"), "{screen}");

        // The cursor reveals the next one and hides the one it left.
        key(&mut app, KeyCode::Down);
        let screen = text_of(&draw(&mut app, width, height));
        let rows = index_rows(&screen);
        assert!(rows[1].contains("Harbour newsletter"), "{screen}");
        assert!(!rows[0].contains("Launch plan"), "{screen}");

        keys(&mut app, "h");
        assert!(!app.privacy.on);
        assert!(!saved(&app).on);
        let screen = text_of(&draw(&mut app, width, height));
        assert!(screen.contains("Launch plan") && screen.contains("Invoice"));
        assert!(!screen.lines().next().unwrap_or("").contains("PRIVACY"));
    }
}

#[test]
fn a_copy_of_the_index_holds_no_hidden_message() {
    let mut app = app();
    let buffer = open_work_inbox(&mut app, 80, 24);
    keys(&mut app, "h");
    let buffer_after = draw(&mut app, 80, 24);
    let first = row_of(&buffer, "Launch plan");
    let last = row_of(&buffer_after, "25 Sep");
    app.take_effects();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 0, first);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 79, last);
    draw(&mut app, 80, 24);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 79, last);
    let effects = app.take_effects();
    let Some(Effect::Copy(copied)) = effects.first() else {
        panic!("a copy on release, got {effects:?}");
    };
    assert!(copied.contains("Launch plan"), "{copied:?}");
    for hidden in ["Harbour", "Billing", "Invoice", "山田"] {
        assert!(!copied.contains(hidden), "{copied:?}");
    }
}

#[test]
fn new_mail_does_not_name_its_subject() {
    let (sender, arrivals) = mpsc::channel();
    let mut app = App::new(AppOptions {
        store: seeded_store(),
        sync: None,
        runtime: None,
        env: environment(),
        clock: Arc::new(now),
        hour_cycle: HourCycle::H24,
        version: "0.0.0-test".to_owned(),
        arrivals: Some(arrivals),
        secrets: None,
        network: None,
    });
    keys(&mut app, "h");
    sender
        .send(NewMailBatch {
            account_id: 1,
            account: "Work".to_owned(),
            arrivals: vec![NewMailArrival {
                subject: "Divorce papers".to_owned(),
                sender: "Ana".to_owned(),
                mailbox: "INBOX".to_owned(),
                remote_thread_id: "papers".to_owned(),
            }],
        })
        .expect("sent");
    app.tick();
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(screen.contains("[1 new message in Work]"), "{screen}");
    assert!(!screen.contains("Divorce"), "{screen}");
}

#[test]
fn compose_completes_no_address_and_lists_none() {
    let mut app = app();
    keys(&mut app, "h");
    keys(&mut app, "c");
    assert_eq!(app.screen, Screen::Compose);
    for ch in "gra".chars() {
        key(&mut app, KeyCode::Char(ch));
    }
    key(&mut app, KeyCode::Tab);
    let compose = app.compose.as_ref().expect("a message is being written");
    assert_eq!(compose.text(crate::compose::Field::To), "gra");
    assert!(
        app.status
            .as_deref()
            .is_some_and(|status| status.starts_with("Privacy mode is on")),
        "{:?}",
        app.status
    );
    control(&mut app, 't');
    let compose = app.compose.as_ref().expect("a message is being written");
    assert!(compose.picker.is_none(), "no address book");
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(!screen.contains("grace@work.example"), "{screen}");
}

#[test]
fn the_outbox_and_postponed_messages_hide_all_but_the_cursor() {
    let store = seeded_store();
    let account = store.list_accounts().expect("accounts")[0].id;
    let identity = store.list_identities(account).expect("identities")[0].id;
    for (subject, to) in [
        ("Salary review", "boss@example.com"),
        ("Doctor's results", "clinic@example.com"),
    ] {
        let draft = store
            .create_draft(&zmail_core::NewDraft {
                account_id: account,
                identity_id: identity,
                to: vec![to.to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: subject.to_owned(),
                body: "Body".to_owned(),
                threading: Default::default(),
            })
            .expect("draft");
        store.queue_draft(draft).expect("queued");
    }
    let mut app = app_with(store, environment());
    keys(&mut app, "h");
    keys(&mut app, "t");
    assert_eq!(app.screen, Screen::Outbox);
    let buffer = draw(&mut app, 80, 24);
    assert_snapshot("outbox-privacy-80x24", &buffer);
    let screen = text_of(&buffer);
    let shown = usize::from(screen.contains("Salary review"))
        + usize::from(screen.contains("Doctor's results"));
    assert_eq!(shown, 1, "only the cursor's message shows:\n{screen}");
    let addresses = usize::from(screen.contains("boss@example.com"))
        + usize::from(screen.contains("clinic@example.com"));
    assert_eq!(addresses, 1, "{screen}");
}

#[test]
fn setup_can_start_every_session_in_it() {
    let store = seeded_store();
    let mut app = app_with(store.clone(), environment());
    keys(&mut app, "s");
    assert_eq!(app.screen, Screen::Setup);
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(screen.contains("[ ] Start in privacy mode"), "{screen}");
    // The row above the external editor, the last: start in privacy
    // mode.
    key(&mut app, KeyCode::End);
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Enter);
    assert!(saved(&app).start_on);
    assert!(!app.privacy.on, "starting in it waits for the next start");
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(screen.contains("[X] Start in privacy mode"), "{screen}");
    // H on Setup turns it on now; the title bar says so.
    keys(&mut app, "h");
    assert!(app.privacy.on);
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(
        screen
            .lines()
            .next()
            .is_some_and(|title| title.contains("PRIVACY"))
    );
    keys(&mut app, "h");
    assert!(!app.privacy.on && !saved(&app).on);

    // The next session starts in it, and saves it as on.
    let app = app_with(store.clone(), environment());
    assert!(app.privacy.on);
    assert!(saved(&app).on);
}
