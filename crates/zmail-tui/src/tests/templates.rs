//! Templates (#138): `^T` in Compose's message text lists the templates
//! made in the desktop app, and Enter inserts one as the desktop app
//! does: in place of an empty message, otherwise at the cursor, with the
//! template's subject only when Subject is empty.

use crossterm::event::KeyCode;
use zmail_store::TemplateFields;

use super::{app, assert_snapshot, control, draw, key, keys, open_work_inbox, text_of};
use crate::{
    app::{App, Screen},
    compose::{Field, PickerKind},
};

fn compose(app: &App) -> &crate::compose::Compose {
    app.compose.as_ref().expect("a message is being written")
}

fn status(app: &App) -> &str {
    app.status.as_deref().unwrap_or_default()
}

fn add_template(app: &App, name: &str, subject: &str, body: &str) -> i64 {
    app.store
        .create_template(&TemplateFields {
            name: name.to_owned(),
            subject: subject.to_owned(),
            body: body.to_owned(),
        })
        .expect("the template stores")
}

/// A new message with the cursor in its (empty) message text.
fn new_message_in_body(app: &mut App) {
    keys(app, "c");
    assert_eq!(app.screen, Screen::Compose);
    for _ in 0..5 {
        key(app, KeyCode::Down);
    }
    assert_eq!(compose(app).focus, Field::Body);
}

#[test]
fn without_templates_ctrl_t_in_the_message_text_says_where_they_come_from() {
    let mut app = app();
    new_message_in_body(&mut app);
    control(&mut app, 't');
    assert!(compose(&app).picker.is_none());
    assert_eq!(
        status(&app),
        "No templates yet: make them in the Zmail window, in Settings, Templates"
    );
}

#[test]
fn a_template_fills_an_empty_message_and_its_subject() {
    let mut app = app();
    add_template(
        &app,
        "Thanks",
        "Your order",
        "Thanks for your order.\n\nSam",
    );
    add_template(&app, "Away", "", "Away until Monday.");
    // A name from another program's store is filtered like mail.
    add_template(&app, "\u{1b}[31mRed", "", "Red.");
    new_message_in_body(&mut app);

    control(&mut app, 't');
    let picker = compose(&app).picker.clone().expect("the templates show");
    assert!(matches!(picker.kind, PickerKind::Templates(_)));
    let labels: Vec<_> = picker
        .entries
        .iter()
        .map(|entry| entry.label.clone())
        .collect();
    assert_eq!(labels, ["Red", "Away", "Thanks"], "by name, filtered");
    assert_snapshot("compose-templates-80x24", &draw(&mut app, 80, 24));

    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    let compose = compose(&app);
    assert!(compose.picker.is_none());
    assert_eq!(compose.focus, Field::Body);
    assert_eq!(compose.text(Field::Body), "Thanks for your order.\n\nSam");
    assert_eq!(compose.body.cursor(), (2, 3), "the cursor ends after it");
    assert_eq!(compose.text(Field::Subject), "Your order");
    assert!(compose.dirty, "the draft autosaves");
    assert_eq!(status(&app), "Inserted Thanks");
}

#[test]
fn a_template_goes_in_at_the_cursor_and_keeps_a_subject() {
    let mut app = app();
    add_template(&app, "Thanks", "Your order", "Thanks!");
    new_message_in_body(&mut app);
    for ch in "Hi Kai,\n\nSam".chars() {
        match ch {
            '\n' => key(&mut app, KeyCode::Enter),
            ch => key(&mut app, KeyCode::Char(ch)),
        }
    }
    // Up to the blank line.
    key(&mut app, KeyCode::Up);
    control(&mut app, 't');
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        compose(&app).text(Field::Body),
        "Hi Kai,\nThanks!\nSam",
        "inserted at the cursor"
    );
    assert_eq!(
        compose(&app).text(Field::Subject),
        "Your order",
        "an empty subject takes the template's"
    );

    // A reply has a subject already, which stays; the text goes above the
    // quote, where the cursor starts.
    let mut app2 = super::app();
    add_template(&app2, "Thanks", "Your order", "Thanks!");
    open_work_inbox(&mut app2, 80, 24);
    key(&mut app2, KeyCode::Enter);
    draw(&mut app2, 80, 24);
    keys(&mut app2, "r");
    assert_eq!(compose(&app2).focus, Field::Body);
    let subject = compose(&app2).text(Field::Subject);
    control(&mut app2, 't');
    key(&mut app2, KeyCode::Enter);
    assert_eq!(compose(&app2).text(Field::Subject), subject);
    assert!(
        compose(&app2)
            .text(Field::Body)
            .starts_with("Thanks!\n\nOn "),
        "above the quote: {:?}",
        compose(&app2).text(Field::Body)
    );
}

#[test]
fn escape_closes_the_list_and_the_bar_offers_it_in_the_message_text() {
    let mut app = app();
    add_template(&app, "Thanks", "", "Thanks!");
    new_message_in_body(&mut app);
    let bar = text_of(&draw(&mut app, 80, 24));
    assert!(bar.contains("^T Template"), "{bar}");
    control(&mut app, 't');
    key(&mut app, KeyCode::Esc);
    assert!(compose(&app).picker.is_none());
    assert_eq!(compose(&app).text(Field::Body), "");

    // Elsewhere ^T still browses what the field holds.
    key(&mut app, KeyCode::Up);
    assert_eq!(compose(&app).focus, Field::Subject);
    control(&mut app, 't');
    assert!(compose(&app).picker.is_none());
    assert!(status(&app).contains("templates in the message text"));
}
