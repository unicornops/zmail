//! Downloading a conversation's message bodies again (#665): a download
//! cut short at Proton's batch budget (#641) or one that failed is tried
//! again when the conversation is opened again, or with `G` (the desktop
//! app's Download More and Retry), never twice at once and never in a
//! loop. The conversation says while it downloads, when there is more to
//! download, and when the download failed and why.
//!
//! The sync service is a fake here: it records each download started and
//! the test says how it ended, with the outcomes #664's Proton tests give
//! (a batch that stopped at its budget, a failure).

use std::sync::{Arc, Mutex};

use crossterm::event::KeyCode;
use zmail_core::{AccountSyncSnapshot, HydratedBody, MessageHeaders};
use zmail_store::LocalStore;
use zmail_sync::BodyDownload;

use super::{Mail, account, app_with, draw, environment, key, keys, mailbox, text_mail, text_of};
use crate::app::{App, Screen};
use crate::downloads::{BodyDownloader, DownloadDone, DownloadError, download_failed_text};
use zmail_setup::accounts::DownloadFailure;

/// The fake sync service: the downloads started, and how to end each.
#[derive(Default)]
struct FakeDownloads {
    started: Mutex<Vec<(i64, i64, Option<DownloadDone>)>>,
}

impl BodyDownloader for FakeDownloads {
    fn start(&self, account_id: i64, thread_id: i64, done: DownloadDone) {
        self.started
            .lock()
            .expect("the fake's lock")
            .push((account_id, thread_id, Some(done)));
    }
}

impl FakeDownloads {
    /// How many downloads started.
    fn count(&self) -> usize {
        self.started.lock().expect("the fake's lock").len()
    }

    /// The thread the last download was for.
    fn last_thread(&self) -> i64 {
        self.started
            .lock()
            .expect("the fake's lock")
            .last()
            .expect("a download started")
            .1
    }

    /// Ends the last download with `result`, and lets the app hear of it.
    fn finish(&self, app: &mut App, result: Result<BodyDownload, DownloadError>) {
        let done = self
            .started
            .lock()
            .expect("the fake's lock")
            .last_mut()
            .expect("a download started")
            .2
            .take()
            .expect("the download is still running");
        done(result);
        app.tick();
    }
}

/// A Proton batch that stopped at its budget with messages still to
/// download (#641).
const CUT_SHORT: BodyDownload = BodyDownload {
    hydrated: 1,
    more_to_download: true,
};

/// A download that fetched the rest.
const COMPLETE: BodyDownload = BodyDownload {
    hydrated: 1,
    more_to_download: false,
};

/// The error a Proton download gives offline.
const OFFLINE: &str = "Proton API request failed: connection refused";

/// A download that failed offline.
fn offline() -> DownloadError {
    failed(DownloadFailure::Unreachable, OFFLINE)
}

/// A download that failed with `failure` and `message`.
fn failed(failure: DownloadFailure, message: &str) -> DownloadError {
    DownloadError {
        failure,
        message: message.to_owned(),
    }
}

/// A Work inbox whose newest conversation has two messages with no body
/// downloaded yet (large Proton mail, say), and an ordinary conversation.
fn store_with_large_conversation() -> Arc<LocalStore> {
    let store = Arc::new(LocalStore::open_ephemeral().expect("the store opens"));
    let work = account(&store, "Work", "me@work.example");
    let no_body = |sender, minutes_ago| Mail {
        sender,
        minutes_ago,
        read: true,
        text: None,
        html: None,
        attachments: &[],
    };
    let large = super::thread(
        "scans",
        "Site survey scans",
        false,
        &[
            no_body("Ada <ada@work.example>", 30),
            no_body("Grace <grace@work.example>", 10),
        ],
    );
    let lunch = super::thread(
        "lunch",
        "Lunch?",
        false,
        &[text_mail("Ada <ada@work.example>", 120, true, "Noon?")],
    );
    store
        .replace_account_snapshot(
            work,
            &AccountSyncSnapshot {
                checkpoint: "test:1".to_owned(),
                detail: "Up to date".to_owned(),
                identities: None,
                mailboxes: vec![mailbox("INBOX", Some("inbox"), vec![large, lunch])],
            },
        )
        .expect("the mail is stored");
    store
}

/// An app on that store with the fake sync service, in the Work inbox.
fn app_with_fake() -> (App, Arc<FakeDownloads>, Arc<LocalStore>) {
    let store = store_with_large_conversation();
    let mut app = app_with(store.clone(), environment());
    let fake = Arc::new(FakeDownloads::default());
    app.body_downloads = Some(fake.clone());
    (app, fake, store)
}

/// Opens the conversation on `row` of the index in Message Text.
fn open(app: &mut App, row: usize) {
    if app.screen != Screen::Index {
        keys(app, "i");
    }
    keys(app, "<");
    keys(app, "i");
    assert_eq!(app.screen, Screen::Index);
    key(app, KeyCode::Home);
    for _ in 0..row {
        key(app, KeyCode::Down);
    }
    key(app, KeyCode::Enter);
    assert_eq!(app.screen, Screen::Message);
}

/// Stores a body for the `index`th message of `thread_id` that has none,
/// as a download does.
fn hydrate(store: &LocalStore, thread_id: i64, index: usize) {
    let missing = store
        .messages_missing_bodies(thread_id)
        .expect("read")
        .expect("the thread");
    let (message_id, _) = missing[index];
    store
        .hydrate_message_body(
            message_id,
            &HydratedBody {
                body_text: Some("The scans are attached.".to_owned()),
                sanitized_html: None,
                raw_html: None,
                has_remote_content: false,
                body_preview: "The scans are attached.".to_owned(),
                attachments: Vec::new(),
                headers: MessageHeaders {
                    captured: true,
                    ..Default::default()
                },
            },
        )
        .expect("the body is stored");
}

fn screen(app: &mut App) -> String {
    text_of(&draw(app, 80, 24))
}

fn status(app: &App) -> &str {
    app.status.as_deref().unwrap_or_default()
}

#[test]
fn opening_a_conversation_downloads_it_once_while_the_download_runs() {
    let (mut app, fake, _) = app_with_fake();
    open(&mut app, 0);
    assert_eq!(fake.count(), 1, "opening it starts a download");
    let shown = screen(&mut app);
    assert!(
        shown.contains("Downloading the rest of this conversation"),
        "{shown}"
    );

    // The store is read again while it runs, and the conversation is
    // opened again: no second download.
    app.refresh();
    screen(&mut app);
    open(&mut app, 0);
    assert_eq!(fake.count(), 1, "a download is running already");

    // Nor with G.
    keys(&mut app, "g");
    assert_eq!(fake.count(), 1);
    assert_eq!(status(&app), "This conversation is downloading already");
}

#[test]
fn a_download_cut_short_says_there_is_more_and_reopening_fetches_the_next_part() {
    let (mut app, fake, store) = app_with_fake();
    open(&mut app, 0);
    let thread_id = fake.last_thread();
    hydrate(&store, thread_id, 0);
    fake.finish(&mut app, Ok(CUT_SHORT));
    let shown = screen(&mut app);
    assert!(shown.contains("More to download"), "{shown}");
    assert!(shown.contains("G Download More"), "{shown}");
    assert!(!shown.contains("Downloading the rest"), "{shown}");
    assert!(shown.contains("The scans are attached."), "{shown}");

    // Reading the store again does not download it again by itself.
    for _ in 0..3 {
        app.refresh();
        app.tick();
        screen(&mut app);
    }
    assert_eq!(fake.count(), 1, "no download without opening it again");

    // Opened again, the next part downloads, once.
    open(&mut app, 0);
    assert_eq!(fake.count(), 2);
    assert!(screen(&mut app).contains("Downloading the rest of this conversation"));
    hydrate(&store, thread_id, 0);
    fake.finish(&mut app, Ok(COMPLETE));
    let shown = screen(&mut app);
    assert!(!shown.contains("More to download"), "{shown}");
    assert!(!shown.contains("Downloading the rest"), "{shown}");
    assert!(
        !shown.contains("hasn't been downloaded yet"),
        "every body is here: {shown}"
    );

    // Downloaded: opening it again downloads nothing.
    open(&mut app, 0);
    assert_eq!(fake.count(), 2);
}

#[test]
fn download_more_fetches_the_next_part_with_g() {
    let (mut app, fake, store) = app_with_fake();
    open(&mut app, 0);
    let thread_id = fake.last_thread();
    hydrate(&store, thread_id, 0);
    fake.finish(&mut app, Ok(CUT_SHORT));
    let shown = screen(&mut app);
    assert!(
        shown.contains("G DownldMore"),
        "on the command bar: {shown}"
    );

    keys(&mut app, "g");
    assert_eq!(fake.count(), 2, "G downloads the next part");
    assert_eq!(status(&app), "Downloading the rest of this conversation");
    keys(&mut app, "G");
    assert_eq!(fake.count(), 2, "not twice at once");

    hydrate(&store, thread_id, 0);
    fake.finish(&mut app, Ok(COMPLETE));
    let shown = screen(&mut app);
    assert!(!shown.contains("More to download"), "{shown}");
    assert!(!shown.contains("DownldMore"), "nothing left: {shown}");
}

#[test]
fn a_failed_download_says_why_and_is_tried_again_on_reopening_or_with_g() {
    let (mut app, fake, _) = app_with_fake();
    open(&mut app, 0);
    fake.finish(&mut app, Err(offline()));
    let shown = screen(&mut app);
    assert!(
        shown.contains("Couldn't download this conversation"),
        "{shown}"
    );
    assert!(
        shown.contains("Proton API request failed"),
        "the error: {shown}"
    );
    assert!(shown.contains("G Retry"), "{shown}");

    // No retry loop: reading the store again tries nothing.
    for _ in 0..3 {
        app.refresh();
        app.tick();
        screen(&mut app);
    }
    assert_eq!(fake.count(), 1);

    // G tries again, once.
    keys(&mut app, "g");
    assert_eq!(fake.count(), 2);
    let shown = screen(&mut app);
    assert!(
        shown.contains("Downloading the rest of this conversation"),
        "{shown}"
    );
    assert!(!shown.contains("Couldn't download"), "{shown}");
    keys(&mut app, "g");
    assert_eq!(fake.count(), 2);

    // It fails again; opening the conversation again tries once more.
    fake.finish(&mut app, Err(offline()));
    assert!(screen(&mut app).contains("Couldn't download this conversation"));
    open(&mut app, 0);
    assert_eq!(fake.count(), 3);
    open(&mut app, 0);
    assert_eq!(fake.count(), 3, "still running");
}

#[test]
fn the_preview_pane_tries_a_failed_download_again_when_the_cursor_comes_back() {
    let (mut app, fake, _) = app_with_fake();
    keys(&mut app, "i");
    let shown = text_of(&draw(&mut app, 160, 48));
    assert_eq!(fake.count(), 1, "the preview opened it");
    assert!(
        shown.contains("Downloading the rest of this conversation"),
        "{shown}"
    );
    fake.finish(&mut app, Err(offline()));
    let shown = text_of(&draw(&mut app, 160, 48));
    assert!(
        shown.contains("Couldn't download this conversation"),
        "{shown}"
    );

    // Redrawn and read again: nothing new.
    app.refresh();
    draw(&mut app, 160, 48);
    draw(&mut app, 160, 48);
    assert_eq!(fake.count(), 1);

    // Away and back: tried again once.
    key(&mut app, KeyCode::Down);
    draw(&mut app, 160, 48);
    assert_eq!(fake.count(), 1, "the other conversation has its bodies");
    key(&mut app, KeyCode::Up);
    draw(&mut app, 160, 48);
    draw(&mut app, 160, 48);
    assert_eq!(fake.count(), 2);

    // G in the index works on the conversation under the cursor.
    fake.finish(&mut app, Err(offline()));
    keys(&mut app, "g");
    assert_eq!(fake.count(), 3);
}

#[test]
fn g_says_when_nothing_is_left_or_nothing_can_download() {
    // Nothing missing: G isn't offered.
    let (mut app, fake, _) = app_with_fake();
    open(&mut app, 1);
    assert_eq!(fake.count(), 0, "its bodies are here");
    let shown = screen(&mut app);
    assert!(!shown.contains("DownldMore"), "{shown}");

    // A session that doesn't connect to mail servers says so.
    let mut app = app_with(store_with_large_conversation(), environment());
    open(&mut app, 0);
    keys(&mut app, "g");
    assert_eq!(
        status(&app),
        "Couldn't download: this session doesn't connect to mail servers"
    );
}

#[test]
fn help_lists_download_more() {
    let help = crate::view::HELP;
    assert!(help.contains("  G          Download More"), "{help}");
}

/// Issue #718: a key failure points at the account's sync report, which
/// names the key and why, rather than at the connection, and leaves the
/// long key detail out of the conversation.
#[test]
fn a_key_failure_points_at_the_account_status() {
    let (mut app, fake, _) = app_with_fake();
    open(&mut app, 0);
    fake.finish(
        &mut app,
        Err(failed(
            DownloadFailure::Keys,
            "Proton key with ID user-key could not be unlocked: Zmail could not read it",
        )),
    );
    let shown = screen(&mut app);
    assert!(
        shown.contains("Zmail couldn't unlock this account's keys"),
        "{shown}"
    );
    assert!(!shown.contains("Check your connection"), "{shown}");
    assert!(!shown.contains("user-key"), "{shown}");
    assert!(shown.contains("G Retry"), "{shown}");
    assert_eq!(
        download_failed_text(&failed(DownloadFailure::Keys, "Proton key error")),
        "Couldn't download this conversation: Zmail couldn't unlock this account's keys. Zmail \
         is showing the preview it has. Its sync report in Setup \u{2192} Accounts says which, \
         and why."
    );
}

/// Issue #718: a network failure says why and points at the connection.
#[test]
fn a_network_failure_points_at_the_connection() {
    assert_eq!(
        download_failed_text(&offline()),
        "Couldn't download this conversation: Proton API request failed: connection refused. \
         Zmail is showing the preview it has. Check your connection, then try again."
    );
}

/// Issue #718: a refused or ended sign-in points at signing in again.
#[test]
fn a_sign_in_failure_points_at_signing_in_again() {
    assert_eq!(
        download_failed_text(&failed(
            DownloadFailure::SignIn,
            "the Proton session for account 3 has ended; sign in again"
        )),
        "Couldn't download this conversation: the Proton session for account 3 has ended; sign \
         in again. Zmail is showing the preview it has. Sign in to this account again in Setup \
         \u{2192} Accounts, then try again."
    );
}

/// Issue #718: any other failure says why and only to try again.
#[test]
fn any_other_failure_gets_a_neutral_line() {
    let text = download_failed_text(&failed(DownloadFailure::Other, "thread 7 does not exist."));
    assert_eq!(
        text,
        "Couldn't download this conversation: thread 7 does not exist. Zmail is showing the \
         preview it has. Try again in a moment."
    );
    assert!(!text.contains("connection"), "{text}");
}
