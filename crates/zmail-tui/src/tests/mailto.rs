//! `mailto:` links in Message Text (#640): after the link's real address
//! is shown, `y` starts a new message on the Compose screen, filled from
//! the link, as the desktop app's link dialog does, instead of handing
//! the link to the system's mail app.

use std::sync::Arc;

use crossterm::event::KeyCode;
use zmail_core::AccountSyncSnapshot;
use zmail_store::LocalStore;

use super::warnings::open;
use super::{account, app_with, draw, environment, key, keys, mailbox, text_mail, text_of, thread};
use crate::app::{App, Cmd, Effect, Screen};
use crate::compose::Field;

/// The Work inbox with one message holding a good `mailto:` link and
/// one whose address hides a line break.
fn opened() -> App {
    let store = Arc::new(LocalStore::open_ephemeral().expect("the store opens"));
    let work = account(&store, "Work", "me@work.example");
    let order = thread(
        "order",
        "Your order",
        false,
        &[text_mail(
            "Shop <orders@shop.example>",
            10,
            true,
            "Questions? Write to mailto:help@shop.example?cc=desk@shop.example&subject=Order%2042&body=Hello%20there\n\
             Or mailto:a@shop.example%0D%0ARCPT%20TO:b@evil.example",
        )],
    );
    store
        .replace_account_snapshot(
            work,
            &AccountSyncSnapshot {
                checkpoint: "test:1".to_owned(),
                detail: "Up to date".to_owned(),
                identities: None,
                mailboxes: vec![mailbox("INBOX", Some("inbox"), vec![order])],
            },
        )
        .expect("the mail is stored");
    let mut app = app_with(store, environment());
    open(&mut app, 0, 80, 24);
    draw(&mut app, 80, 24);
    app
}

#[test]
fn a_mailto_link_writes_an_email_on_the_compose_screen() {
    let mut app = opened();
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Enter);
    let question = app.prompt_text().expect("a question");
    assert_eq!(
        question,
        "Write to mailto:help@shop.example?cc=desk@shop.example&subject=Order%2042&body=Hello%20there? \
         It opens a new message in Zmail. (y write, c copy, n cancel)"
    );
    let bar = app.builtin_commands();
    assert!(
        bar.iter()
            .any(|entry| entry.cmd == Cmd::Select && entry.label == "WriteEmail"),
        "{bar:?}"
    );

    app.take_effects();
    keys(&mut app, "y");
    assert!(
        !app.take_effects()
            .iter()
            .any(|effect| matches!(effect, Effect::Open(_))),
        "the link is not handed to the system"
    );
    assert_eq!(app.screen, Screen::Compose);
    let compose = app.compose.as_ref().expect("a message is being written");
    assert_eq!(compose.text(Field::To), "help@shop.example");
    assert_eq!(compose.text(Field::Cc), "desk@shop.example");
    assert_eq!(compose.text(Field::Subject), "Order 42");
    assert!(
        compose.text(Field::Body).contains("Hello there"),
        "{:?}",
        compose.text(Field::Body)
    );
    let drafts = app.store.list_drafts(None).expect("the drafts load");
    assert_eq!(drafts.len(), 1, "a draft from the Work account");
    assert!(
        app.store
            .list_outbox_jobs(None)
            .expect("the outbox loads")
            .is_empty(),
        "nothing is sent until the user sends it"
    );
}

#[test]
fn a_mailto_link_can_still_be_copied_or_left() {
    let mut app = opened();
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Enter);
    keys(&mut app, "n");
    assert_eq!(app.screen, Screen::Message);
    assert!(app.compose.is_none());
    key(&mut app, KeyCode::Enter);
    app.take_effects();
    keys(&mut app, "c");
    assert_eq!(
        app.take_effects(),
        vec![Effect::Copy(
            "mailto:help@shop.example?cc=desk@shop.example&subject=Order%2042&body=Hello%20there"
                .to_owned()
        )]
    );
    assert!(
        app.store
            .list_drafts(None)
            .expect("the drafts load")
            .is_empty()
    );
}

#[test]
fn a_mailto_link_hiding_a_line_break_writes_nothing() {
    let mut app = opened();
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Enter);
    let screen = text_of(&draw(&mut app, 200, 24));
    assert!(
        screen.contains("Write to mailto:a@shop.example"),
        "{screen}"
    );
    app.take_effects();
    keys(&mut app, "y");
    assert!(app.take_effects().is_empty(), "nothing opens");
    assert_eq!(app.screen, Screen::Message);
    assert_eq!(
        app.status.as_deref(),
        Some("This email link can't be used: an address in it holds a control character.")
    );
    assert!(
        app.store
            .list_drafts(None)
            .expect("the drafts load")
            .is_empty()
    );
}
