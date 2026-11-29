//! Unsubscribing from a mailing list in Message Text (#138): a note under
//! a list message's headers, the palette's Unsubscribe, and a question on
//! the status line in the desktop app's words before anything happens. A
//! one-click request goes through the sync service, an email opens on the
//! Compose screen for the user to send, and a web page is only copied.

use std::sync::Arc;

use crossterm::event::KeyCode;
use zmail_core::AccountSyncSnapshot;
use zmail_store::LocalStore;

use super::warnings::open;
use super::{
    account, app_with, assert_printable, draw, environment, key, keys, mailbox, text_mail, text_of,
    thread,
};
use crate::app::{App, Cmd, Effect, Prompt, Screen};
use crate::compose::Field;

/// The Work inbox, newest first: a one-click list whose sender the mail
/// server confirmed, a list with only an email address, a list with only
/// a web page, and an ordinary message.
fn store_with_lists() -> Arc<LocalStore> {
    let store = Arc::new(LocalStore::open_ephemeral().expect("the store opens"));
    let work = account(&store, "Work", "me@work.example");
    let list = |id: &str, sender: &'static str, minutes: i64, unsubscribe: &str, post: bool| {
        let mut thread = thread(
            id,
            "This week",
            false,
            &[text_mail(sender, minutes, true, "The news this week.")],
        );
        let headers = &mut thread.messages[0].headers;
        headers.list_unsubscribe = Some(unsubscribe.to_owned());
        headers.list_unsubscribe_post = post.then(|| "List-Unsubscribe=One-Click".to_owned());
        thread
    };
    let mut one_click = list(
        "harbour",
        "Harbour News <news@harbour.example>",
        10,
        "<https://lists.harbour.example/u/1>",
        true,
    );
    one_click.messages[0].headers.authentication_results =
        Some("mx.work.example; dmarc=pass header.from=harbour.example".to_owned());
    let email = list(
        "club",
        "Club <club@club.example>",
        20,
        "<mailto:leave@club.example?subject=stop>",
        false,
    );
    let page = list(
        "shop",
        "Shop <deals@shop.example>",
        30,
        "<https://shop.example/unsubscribe?u=9>",
        false,
    );
    let ordinary = thread(
        "lunch",
        "Lunch?",
        false,
        &[text_mail("Ada <ada@work.example>", 40, true, "Noon?")],
    );
    store
        .replace_account_snapshot(
            work,
            &AccountSyncSnapshot {
                checkpoint: "test:1".to_owned(),
                detail: "Up to date".to_owned(),
                identities: None,
                mailboxes: vec![mailbox(
                    "INBOX",
                    Some("inbox"),
                    vec![one_click, email, page, ordinary],
                )],
            },
        )
        .expect("the mail is stored");
    store
}

fn opened(row: usize) -> App {
    let mut app = app_with(store_with_lists(), environment());
    open(&mut app, row, 80, 24);
    draw(&mut app, 80, 24);
    app
}

/// Runs Unsubscribe from the palette.
fn unsubscribe(app: &mut App) {
    keys(app, ":unsubscribe");
    key(app, KeyCode::Enter);
}

fn palette_has_unsubscribe(app: &mut App) -> bool {
    keys(app, ":");
    let Some(Prompt::Palette(palette)) = &app.prompt else {
        panic!("the palette is open");
    };
    let listed = palette
        .items
        .iter()
        .any(|item| item.entry.cmd == Cmd::Unsubscribe);
    key(app, KeyCode::Esc);
    listed
}

#[test]
fn list_mail_says_how_to_unsubscribe_and_the_palette_offers_it() {
    let mut app = opened(0);
    let buffer = draw(&mut app, 80, 24);
    assert_printable(&buffer);
    let screen = text_of(&buffer);
    assert!(
        screen.contains("Mailing list: harbour.example (: Unsubscribe)"),
        "{screen}"
    );
    assert!(palette_has_unsubscribe(&mut app));

    let mut ordinary = opened(3);
    let screen = text_of(&draw(&mut ordinary, 80, 24));
    assert!(!screen.contains("Mailing list"), "{screen}");
    assert!(!palette_has_unsubscribe(&mut ordinary));
}

#[test]
fn a_one_click_request_is_asked_about_first() {
    let mut app = opened(0);
    unsubscribe(&mut app);
    assert!(matches!(app.prompt, Some(Prompt::Unsubscribe { .. })));
    let question = app.prompt_text().expect("a question");
    assert!(
        question.starts_with("Unsubscribe from harbour.example? Zmail will send an unsubscribe request to lists.harbour.example as a web request."),
        "{question}"
    );
    assert!(
        question.ends_with("(y unsubscribe, n cancel)"),
        "{question}"
    );
    app.take_effects();
    keys(&mut app, "n");
    assert_eq!(app.prompt, None);
    assert!(app.take_effects().is_empty(), "No sends nothing");

    // Without a sync service (as in these tests) it says so.
    unsubscribe(&mut app);
    keys(&mut app, "y");
    assert_eq!(app.prompt, None);
    assert_eq!(
        app.status.as_deref(),
        Some("Unsubscribe requests need the sync service, which isn't running here")
    );
    assert!(
        !app.take_effects()
            .iter()
            .any(|effect| matches!(effect, Effect::Open(_))),
        "nothing opens in a browser"
    );
}

#[test]
fn an_email_unsubscribe_opens_on_the_compose_screen() {
    let mut app = opened(1);
    unsubscribe(&mut app);
    let question = app.prompt_text().expect("a question");
    assert!(
        question.contains("Zmail will open a new email to leave@club.example"),
        "{question}"
    );
    // The sender isn't confirmed: the caution is part of the question.
    assert!(question.contains("Zmail can't confirm"), "{question}");
    assert!(
        question.ends_with("(y write the email, n cancel)"),
        "{question}"
    );
    keys(&mut app, "y");
    assert_eq!(app.screen, Screen::Compose);
    let compose = app.compose.as_ref().expect("a message is being written");
    assert_eq!(compose.text(Field::To), "leave@club.example");
    assert_eq!(compose.text(Field::Subject), "stop");
    assert!(
        app.store
            .list_outbox_jobs(None)
            .expect("the outbox loads")
            .is_empty(),
        "nothing is sent until the user sends it"
    );
}

#[test]
fn a_web_page_is_only_copied() {
    let mut app = opened(2);
    unsubscribe(&mut app);
    let question = app.prompt_text().expect("a question");
    assert!(
        question.contains("The list's unsubscribe page is on shop.example."),
        "{question}"
    );
    assert!(
        question.ends_with("(c copy the link, n cancel)"),
        "{question}"
    );
    app.take_effects();
    keys(&mut app, "y");
    assert_eq!(app.prompt, None, "y is not an answer here: it cancels");
    assert!(app.take_effects().is_empty());
    unsubscribe(&mut app);
    keys(&mut app, "c");
    assert_eq!(
        app.take_effects(),
        vec![Effect::Copy(
            "https://shop.example/unsubscribe?u=9".to_owned()
        )]
    );
}
