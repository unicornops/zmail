//! WhereIs with a short last word (#670): a trailing word of one or two
//! characters is left out while typing, and the whole query runs off the
//! UI thread after a pause or on Enter. Its results are dropped when the
//! text has changed since.

use std::time::Instant;

use crossterm::event::KeyCode;
use zmail_core::search::SHORT_PREFIX_SETTLE;

use super::{app, draw, key, keys, open_work_inbox, text_of};
use crate::app::App;

fn subjects(app: &App) -> Vec<String> {
    app.index
        .entries
        .iter()
        .map(|entry| entry.subject.clone())
        .collect()
}

/// The pause has passed: the whole query starts, and its read lands.
fn pause(app: &mut App) {
    app.search_if_settled(Instant::now() + SHORT_PREFIX_SETTLE);
    app.wait_for_search();
}

#[test]
fn a_short_last_word_waits_for_a_pause() {
    let mut app = app();
    open_work_inbox(&mut app, 80, 24);
    keys(&mut app, "wharbour");
    assert_eq!(subjects(&app), ["Harbour newsletter, issue 42"]);

    // The short word is left out: the results are still "harbour"'s.
    keys(&mut app, " x");
    assert_eq!(subjects(&app), ["Harbour newsletter, issue 42"]);
    // Before the pause nothing more runs.
    app.search_if_settled(Instant::now());
    app.wait_for_search();
    assert_eq!(subjects(&app), ["Harbour newsletter, issue 42"]);

    // After it, the whole query.
    pause(&mut app);
    assert!(subjects(&app).is_empty(), "{:?}", subjects(&app));

    // A third character makes a word, which runs as it is typed.
    key(&mut app, KeyCode::Backspace);
    keys(&mut app, "issue");
    assert_eq!(subjects(&app), ["Harbour newsletter, issue 42"]);
}

#[test]
fn a_short_word_on_its_own_changes_nothing_until_a_pause() {
    let mut app = app();
    open_work_inbox(&mut app, 80, 24);
    let folder = subjects(&app);
    assert_eq!(folder.len(), 4);
    keys(&mut app, "wx");
    assert_eq!(subjects(&app), folder, "the folder stays");
    pause(&mut app);
    assert!(subjects(&app).is_empty(), "{:?}", subjects(&app));
}

#[test]
fn enter_reads_a_short_last_word_off_the_ui_thread() {
    let mut app = app();
    open_work_inbox(&mut app, 80, 24);
    keys(&mut app, "wharbour x");
    key(&mut app, KeyCode::Enter);
    // Enter returns before the read.
    assert_eq!(subjects(&app), ["Harbour newsletter, issue 42"]);
    app.wait_for_search();
    assert!(subjects(&app).is_empty(), "{:?}", subjects(&app));
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(screen.contains("Search \"harbour x\""), "{screen}");
    assert!(screen.contains("0 matches for \"harbour x\""), "{screen}");
}

#[test]
fn results_for_text_since_changed_are_dropped() {
    let mut app = app();
    open_work_inbox(&mut app, 80, 24);
    keys(&mut app, "wharbour x");
    // The pause passes and the read starts, but the text changes before
    // it lands.
    app.search_if_settled(Instant::now() + SHORT_PREFIX_SETTLE);
    keys(&mut app, "y");
    app.wait_for_search();
    assert_eq!(
        subjects(&app),
        ["Harbour newsletter, issue 42"],
        "the read for \"harbour x\" was dropped"
    );
    pause(&mut app);
    assert!(subjects(&app).is_empty(), "{:?}", subjects(&app));
}
