//! Snooze in the terminal (#138, ADR 0011): `B` asks when, with the
//! desktop app's presets and their times and a typed date and time in
//! the user's time zone, and snoozes through `zmail-actions` with Undo;
//! the Snoozed folder and view say when each conversation comes back and
//! offer Unsnooze; Proton accounts and accounts with no Snoozed folder
//! get the desktop app's words; and the terminal UI wakes snoozed
//! conversations when it is the Zmail that syncs.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crossterm::event::KeyCode;
use zmail_core::{
    AccountSyncSnapshot, AuthKind, CachePolicySummary, MailboxRole, NewAccount, NewIdentity,
    ProtocolKind,
    time::{HourCycle, Stamp, TimeZone, ZonedDateTime},
};
use zmail_store::LocalStore;

use super::{
    app_with, assert_snapshot, click, control, draw, environment, key, keys, mailbox,
    open_work_inbox, row_of, seeded_store, text_mail, text_of, thread,
    triage::{accounts, app_without_the_sync_lock},
};
use crate::{
    app::{App, AppOptions, Screen},
    keymap::UserKeymap,
};

fn status(app: &App) -> &str {
    app.status.as_deref().unwrap_or_default()
}

fn mailbox_id(store: &LocalStore, account_id: i64, role: MailboxRole) -> i64 {
    store
        .mailbox_id_by_role(account_id, role.as_str())
        .expect("the lookup")
        .expect("the mailbox")
}

fn mailbox_of(store: &LocalStore, thread_id: i64) -> Option<i64> {
    store
        .thread_state(thread_id)
        .expect("the thread loads")
        .map(|thread| thread.mailbox_id)
}

/// When `thread_id` comes back, if it is snoozed here.
fn wake_time(store: &LocalStore, thread_id: i64) -> anyhow::Result<Option<String>> {
    store
        .thread_batch(|batch| batch.snooze_wake_time(thread_id))
        .and_then(|time| time)
}

/// Snoozes `thread_id` until `wake_at` in the store, as another screen
/// or the desktop app would have.
fn snooze(store: &LocalStore, thread_id: i64, wake_at: &str) -> anyhow::Result<()> {
    store
        .thread_batch(|batch| batch.snooze_thread(thread_id, wake_at))
        .and_then(|done| done)
}

/// The conversation under the index's cursor.
fn current(app: &App) -> i64 {
    app.index.entries[app.index.cursor].thread_id
}

/// Gives Work a Snoozed folder (the server's `\Snoozed` mailbox), with
/// `threads` in it, as a sync would.
fn give_work_a_snoozed_folder(store: &LocalStore, threads: Vec<zmail_core::ThreadSnapshot>) {
    let (work, _) = accounts(store);
    store
        .merge_account_snapshot(
            work,
            &AccountSyncSnapshot {
                checkpoint: String::new(),
                detail: String::new(),
                identities: None,
                mailboxes: vec![mailbox("Snoozed", Some("snoozed"), threads)],
            },
        )
        .expect("the Snoozed folder is stored");
}

/// The seeded store, Work with an empty Snoozed folder.
fn store_with_a_snoozed_folder() -> Arc<LocalStore> {
    let store = seeded_store();
    give_work_a_snoozed_folder(&store, Vec::new());
    store
}

/// Opens Work's Snoozed folder from the Folder List.
fn open_work_snoozed(app: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    keys(app, "l");
    let (work, _) = accounts(&app.store);
    let position = app
        .folders
        .iter()
        .position(|row| {
            matches!(row, crate::data::FolderRow::Folder(folder)
                if folder.account_id == Some(work) && folder.snoozed)
        })
        .expect("Work's Snoozed folder");
    app.folder_cursor = position;
    key(app, KeyCode::Enter);
    assert_eq!(app.screen, Screen::Index);
    draw(app, width, height)
}

/// An app on `store` whose clock is `now`.
fn app_at(store: Arc<LocalStore>, now: fn() -> ZonedDateTime) -> App {
    App::new(AppOptions {
        store,
        sync: None,
        runtime: None,
        env: environment(),
        clock: Arc::new(now),
        hour_cycle: HourCycle::H24,
        version: "0.0.0-test".to_owned(),
        arrivals: None,
        secrets: None,
        network: None,
    })
}

fn london() -> Option<TimeZone> {
    TimeZone::get("Europe/London").ok()
}

/// Friday 23 October 2026, 09:00 in London (summer time, UTC+1), two
/// days before the clocks go back.
fn london_friday() -> ZonedDateTime {
    let now = zmail_core::time::clock_at("2026-10-23T08:00:00Z").expect("a valid time");
    match london() {
        Some(zone) => now.with_time_zone(zone),
        None => now,
    }
}

#[test]
fn b_offers_the_presets_with_their_times_and_snoozes_with_undo() {
    for (width, height) in [(80, 24), (160, 48)] {
        let mut app = app_with(store_with_a_snoozed_folder(), environment());
        open_work_inbox(&mut app, width, height);
        keys(&mut app, "b");
        let buffer = draw(&mut app, width, height);
        let screen = text_of(&buffer);
        // Thursday 15 October 2026, 12:00: every preset makes sense.
        for (preset, time) in [
            ("Later today", "Today, 15:00"),
            ("Tomorrow morning", "Tomorrow, 08:00"),
            ("This weekend", "Sat, 09:00"),
            ("Next week", "Mon, 08:00"),
        ] {
            let line = screen
                .lines()
                .find(|line| line.contains(preset))
                .unwrap_or_else(|| panic!("{preset} is offered:\n{screen}"));
            assert!(line.contains(time), "{preset} at {time}:\n{screen}");
        }
        assert!(screen.contains("SNOOZE UNTIL"), "{screen}");
        assert!(
            screen.contains("Or type a date and time, in your time zone."),
            "{screen}"
        );
        assert_snapshot(&format!("snooze-picker-{width}x{height}"), &buffer);
    }

    let store = store_with_a_snoozed_folder();
    let (work, _) = accounts(&store);
    let inbox = mailbox_id(&store, work, MailboxRole::Inbox);
    let snoozed = mailbox_id(&store, work, MailboxRole::Snoozed);
    let mut app = app_with(store.clone(), environment());
    open_work_inbox(&mut app, 80, 24);
    let launch = current(&app);

    // Down to Tomorrow morning; Enter snoozes until then, with Undo.
    keys(&mut app, "b");
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    assert_eq!(mailbox_of(&store, launch), Some(snoozed));
    assert_eq!(
        wake_time(&store, launch).expect("the lookup").as_deref(),
        Some("2026-10-16T08:00:00Z")
    );
    assert_eq!(status(&app), "Conversation snoozed. U Undo");
    assert_ne!(current(&app), launch, "it left the folder");
    assert!(!text_of(&draw(&mut app, 80, 24)).contains("SNOOZE UNTIL"));

    // U puts it back where it was, and forgets the time.
    keys(&mut app, "u");
    assert_eq!(mailbox_of(&store, launch), Some(inbox));
    assert_eq!(wake_time(&store, launch).expect("the lookup"), None);
    assert_eq!(status(&app), "Undone: Conversation snoozed");

    // Esc asks nothing more and changes nothing.
    keys(&mut app, "b");
    key(&mut app, KeyCode::Esc);
    assert!(app.prompt.is_none());
    assert_eq!(mailbox_of(&store, launch), Some(inbox));

    // A click on a preset snoozes until it.
    keys(&mut app, "b");
    let buffer = draw(&mut app, 80, 24);
    let row = row_of(&buffer, "Next week");
    click(&mut app, 8, row);
    assert_eq!(
        wake_time(&store, launch).expect("the lookup").as_deref(),
        Some("2026-10-19T08:00:00Z")
    );
}

#[test]
fn message_text_snoozes_the_open_conversation_and_moves_on() {
    let store = store_with_a_snoozed_folder();
    let (work, _) = accounts(&store);
    let snoozed = mailbox_id(&store, work, MailboxRole::Snoozed);
    let mut app = app_with(store.clone(), environment());
    open_work_inbox(&mut app, 80, 24);
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.screen, Screen::Message);
    let open = app
        .message
        .as_ref()
        .expect("a message is open")
        .conversation
        .thread_id;
    let screen = text_of(&draw(&mut app, 160, 48));
    assert!(screen.contains("B Snooze"), "on the bar:\n{screen}");
    keys(&mut app, "B");
    key(&mut app, KeyCode::Enter);
    assert_eq!(mailbox_of(&store, open), Some(snoozed));
    assert_eq!(status(&app), "Conversation snoozed. U Undo");
    assert_eq!(app.screen, Screen::Message, "the next one opens");
    assert_ne!(
        app.message
            .as_ref()
            .map(|state| state.conversation.thread_id),
        Some(open)
    );
}

#[test]
fn a_typed_time_is_read_in_the_users_time_zone_and_refused_with_the_desktop_apps_reasons() {
    let Some(_) = london() else {
        return;
    };
    let store = store_with_a_snoozed_folder();
    let mut app = app_at(store.clone(), london_friday);
    open_work_inbox(&mut app, 80, 24);
    let launch = current(&app);

    // The presets are London's: Next week is Monday 08:00 GMT, after the
    // clocks go back on Sunday.
    keys(&mut app, "b");
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(screen.contains("Today, 12:00"), "{screen}");
    assert!(screen.contains("Tomorrow, 09:00"), "{screen}");

    // Typing goes to the field on the status line; each refusal is the
    // desktop app's, under the presets, and the picker stays open.
    for (typed, reason) in [
        (
            "2026-10-23 08:30",
            "That time has passed. Pick a later one.",
        ),
        (
            "next tuesday",
            "Type a date and time, such as 2026-12-05 09:00.",
        ),
        ("2027-03-28 01:30", "Clocks skip that time. Pick another."),
    ] {
        control(&mut app, 'u');
        keys(&mut app, typed);
        let screen = text_of(&draw(&mut app, 80, 24));
        assert!(
            screen.contains(&format!("Snooze until: {typed}")),
            "{screen}"
        );
        key(&mut app, KeyCode::Enter);
        let screen = text_of(&draw(&mut app, 80, 24));
        assert!(screen.contains(reason), "{typed}: {reason}\n{screen}");
        assert!(screen.contains("SNOOZE UNTIL"), "still asking:\n{screen}");
        assert_eq!(wake_time(&store, launch).expect("the lookup"), None);
    }
    // Typing again clears the reason.
    keys(&mut app, "x");
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(!screen.contains("Clocks skip"), "{screen}");

    // A date and time in December is GMT; a date alone is 08:00.
    control(&mut app, 'u');
    keys(&mut app, "2026-12-05 09:30");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        wake_time(&store, launch).expect("the lookup").as_deref(),
        Some("2026-12-05T09:30:00Z")
    );
    keys(&mut app, "u");
    keys(&mut app, "b");
    keys(&mut app, "2026-10-24");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        wake_time(&store, launch).expect("the lookup").as_deref(),
        Some("2026-10-24T07:00:00Z"),
        "08:00 in London's summer time"
    );
    keys(&mut app, "u");

    // Next week, from the list: Monday 08:00 in London is 08:00 UTC.
    keys(&mut app, "b");
    for _ in 0..3 {
        key(&mut app, KeyCode::Down);
    }
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        wake_time(&store, launch).expect("the lookup").as_deref(),
        Some("2026-10-26T08:00:00Z")
    );
}

#[test]
fn the_terminal_ui_reads_times_in_the_system_time_zone() {
    // The picker's times are in the clock's zone, so the clock the
    // terminal UI runs with must be the system's own zone, with its
    // daylight-saving rules, not today's offset fixed for every date.
    let now = crate::system_clock()();
    assert_eq!(
        now.time_zone(),
        &TimeZone::system(),
        "the system time zone, not a fixed offset"
    );
}

#[test]
fn proton_accounts_are_refused_with_the_desktop_apps_words() {
    let store = Arc::new(LocalStore::open_ephemeral().expect("the store opens"));
    let account_id = store
        .insert_account(&NewAccount {
            display_name: "Private".to_owned(),
            protocol: ProtocolKind::Proton,
            auth: AuthKind::Password,
            endpoint: "https://mail-api.proton.me".to_owned(),
            username: "me@proton.example".to_owned(),
            cache_policy: CachePolicySummary::performance_first(),
            outgoing: None,
            identities: vec![NewIdentity {
                display_name: "Me".to_owned(),
                email_address: "me@proton.example".to_owned(),
                signature: String::new(),
                is_primary: true,
            }],
        })
        .expect("the account is stored");
    store
        .replace_account_snapshot(
            account_id,
            &AccountSyncSnapshot {
                checkpoint: "test:1".to_owned(),
                detail: "Up to date".to_owned(),
                identities: None,
                mailboxes: vec![
                    mailbox(
                        "Inbox",
                        Some("inbox"),
                        vec![thread(
                            "proton",
                            "Proton mail",
                            false,
                            &[text_mail("Ada <ada@proton.example>", 30, false, "Hi.")],
                        )],
                    ),
                    // Proton has a Snoozed label; Zmail can't use it yet.
                    mailbox("Snoozed", Some("snoozed"), Vec::new()),
                ],
            },
        )
        .expect("the mail is stored");
    let mut app = app_with(store.clone(), environment());
    keys(&mut app, "i");
    assert_eq!(app.screen, Screen::Index);
    let thread_id = current(&app);
    let inbox = mailbox_of(&store, thread_id);
    keys(&mut app, "b");
    assert!(app.prompt.is_none(), "no picker");
    assert_eq!(
        status(&app),
        "Snooze isn't available for Proton Mail accounts yet."
    );
    assert_eq!(mailbox_of(&store, thread_id), inbox);
}

#[test]
fn an_account_without_a_snoozed_folder_makes_one_on_the_server_first() {
    // No sync service (the fixture): nothing can make it.
    let store = seeded_store();
    let (work, _) = accounts(&store);
    let inbox = mailbox_id(&store, work, MailboxRole::Inbox);
    let mut app = app_with(store.clone(), environment());
    open_work_inbox(&mut app, 80, 24);
    let launch = current(&app);
    keys(&mut app, "b");
    assert!(
        text_of(&draw(&mut app, 80, 24)).contains("SNOOZE UNTIL"),
        "the picker asks first, as the desktop app's does"
    );
    key(&mut app, KeyCode::Enter);
    assert!(
        status(&app).starts_with("Couldn't make the Snoozed folder: "),
        "{}",
        status(&app)
    );
    assert_eq!(mailbox_of(&store, launch), Some(inbox));

    // With a sync service it asks the server, in the background; this
    // account's server can't be reached (it has no password here).
    let store = seeded_store();
    let (work, _) = accounts(&store);
    let inbox = mailbox_id(&store, work, MailboxRole::Inbox);
    let held = store.try_sync_lock().expect("the lock file opens");
    assert!(held.is_some());
    let (mut app, _runtime) = app_without_the_sync_lock(store.clone());
    open_work_inbox(&mut app, 80, 24);
    let launch = current(&app);
    keys(&mut app, "b");
    key(&mut app, KeyCode::Enter);
    assert_eq!(status(&app), "Making a Snoozed folder on the server…");
    let deadline = Instant::now() + Duration::from_secs(20);
    while status(&app) == "Making a Snoozed folder on the server…" && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        app.tick();
    }
    assert!(
        status(&app).starts_with("Couldn't make the Snoozed folder: "),
        "{}",
        status(&app)
    );
    assert_eq!(mailbox_of(&store, launch), Some(inbox));
    assert_eq!(wake_time(&store, launch).expect("the lookup"), None);
}

#[test]
fn the_snoozed_view_says_when_each_comes_back_and_unsnoozes() {
    let store = seeded_store();
    // "Quarterly numbers" was snoozed on another device: it is in the
    // Snoozed folder with no time here.
    give_work_a_snoozed_folder(
        &store,
        vec![thread(
            "elsewhere",
            "Quarterly numbers",
            false,
            &[text_mail(
                "Edsger Dijkstra <edsger@work.example>",
                2 * 24 * 60,
                true,
                "The numbers.",
            )],
        )],
    );
    let (work, _) = accounts(&store);
    let inbox = mailbox_id(&store, work, MailboxRole::Inbox);
    let snoozed = mailbox_id(&store, work, MailboxRole::Snoozed);
    let launch = store.list_threads(inbox, 0..1).expect("threads")[0].id;
    snooze(&store, launch, "2026-10-16T08:00:00Z").expect("snoozed");

    // The Folder List has the Snoozed view across accounts, and Work's
    // own Snoozed folder.
    let mut app = app_with(store.clone(), environment());
    keys(&mut app, "l");
    let screen = text_of(&draw(&mut app, 80, 24));
    let all_accounts = screen
        .lines()
        .position(|line| line.contains("All accounts"))
        .expect("the All accounts collection");
    let work_title = screen
        .lines()
        .position(|line| line.starts_with("Work"))
        .expect("Work's collection");
    let view = screen
        .lines()
        .position(|line| line.trim_start().starts_with("Snoozed"))
        .expect("the Snoozed view");
    assert!(all_accounts < view && view < work_title, "{screen}");

    for (width, height) in [(80, 24), (160, 48)] {
        let buffer = open_work_snoozed(&mut app, width, height);
        let screen = text_of(&buffer);
        let line = |needle: &str| {
            screen
                .lines()
                .find(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("{needle} is listed:\n{screen}"))
                .to_owned()
        };
        assert!(line("Launch plan").contains("Tomorrow, 08:00"), "{screen}");
        assert!(
            line("Quarterly numbers").contains("Other device"),
            "{screen}"
        );
        assert_snapshot(&format!("snoozed-{width}x{height}"), &buffer);
    }

    // The Snoozed view across accounts lists the same.
    keys(&mut app, "l");
    app.folder_cursor = app
        .folders
        .iter()
        .position(|row| {
            matches!(row, crate::data::FolderRow::Folder(folder)
                if folder.account_id.is_none() && folder.snoozed)
        })
        .expect("the Snoozed view");
    key(&mut app, KeyCode::Enter);
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(screen.contains("Folder: Snoozed"), "{screen}");
    assert!(screen.contains("Tomorrow, 08:00"), "{screen}");
    assert!(screen.contains("Other device"), "{screen}");

    // Unsnooze is in the palette there, and back in the Inbox now.
    open_work_snoozed(&mut app, 80, 24);
    assert_eq!(current(&app), launch);
    keys(&mut app, ":unsnooze");
    key(&mut app, KeyCode::Enter);
    assert_eq!(mailbox_of(&store, launch), Some(inbox));
    assert_eq!(wake_time(&store, launch).expect("the lookup"), None);
    assert_eq!(status(&app), "Conversation unsnoozed. U Undo");
    // Undo snoozes it again until the same time.
    keys(&mut app, "u");
    assert_eq!(mailbox_of(&store, launch), Some(snoozed));
    assert_eq!(
        wake_time(&store, launch).expect("the lookup").as_deref(),
        Some("2026-10-16T08:00:00Z")
    );

    // B there changes the time.
    assert_eq!(current(&app), launch);
    keys(&mut app, "b");
    key(&mut app, KeyCode::End);
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        wake_time(&store, launch).expect("the lookup").as_deref(),
        Some("2026-10-19T08:00:00Z")
    );

    // The one from another device comes back too; then the folder is
    // empty and says how to snooze.
    keys(&mut app, ":unsnooze");
    key(&mut app, KeyCode::Enter);
    keys(&mut app, ":unsnooze");
    key(&mut app, KeyCode::Enter);
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(screen.contains("Nothing snoozed."), "{screen}");
    assert!(screen.contains("B snoozes"), "{screen}");

    // Outside the Snoozed view Unsnooze isn't offered.
    open_work_inbox(&mut app, 80, 24);
    keys(&mut app, ":unsnooze");
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(screen.contains("Nothing matches"), "{screen}");
}

#[test]
fn apply_snoozes_every_selected_conversation() {
    let store = store_with_a_snoozed_folder();
    let (work, _) = accounts(&store);
    let snoozed = mailbox_id(&store, work, MailboxRole::Snoozed);
    let mut app = app_with(store.clone(), environment());
    open_work_inbox(&mut app, 80, 24);
    let first = current(&app);
    keys(&mut app, ";");
    let second = current(&app);
    keys(&mut app, ";");
    keys(&mut app, "a");
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(screen.contains("B Snooze"), "{screen}");
    keys(&mut app, "b");
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(screen.contains("SNOOZE 2 CONVERSATIONS UNTIL"), "{screen}");
    key(&mut app, KeyCode::Enter);
    assert_eq!(mailbox_of(&store, first), Some(snoozed));
    assert_eq!(mailbox_of(&store, second), Some(snoozed));
    assert_eq!(status(&app), "2 conversations snoozed. U Undo");
    keys(&mut app, "u");
    assert_ne!(mailbox_of(&store, first), Some(snoozed));
    assert_ne!(mailbox_of(&store, second), Some(snoozed));
}

#[test]
fn snooze_and_unsnooze_can_be_bound_in_the_keymap_file() {
    let store = seeded_store();
    give_work_a_snoozed_folder(&store, Vec::new());
    let (work, _) = accounts(&store);
    let inbox = mailbox_id(&store, work, MailboxRole::Inbox);
    let launch = store.list_threads(inbox, 0..1).expect("threads")[0].id;
    snooze(&store, launch, "2026-10-16T08:00:00Z").expect("snoozed");
    let keymap = UserKeymap::parse(
        r#"[{ "context": "MessageIndex", "bindings": { "g": "Snooze", "j": "Unsnooze" } }]"#,
    );
    assert_eq!(keymap.error, None);
    let mut app = app_with(store.clone(), environment());
    app.set_keymap(keymap);
    open_work_inbox(&mut app, 80, 24);
    assert!(
        app.commands()
            .iter()
            .any(|entry| entry.key == "G" && entry.label == "Snooze"),
        "the bar shows the user's key"
    );
    // Unsnooze works only in the Snoozed view.
    keys(&mut app, "j");
    assert_eq!(status(&app), "Unsnooze doesn't work on this screen");
    keys(&mut app, "g");
    assert!(text_of(&draw(&mut app, 80, 24)).contains("SNOOZE UNTIL"));
    key(&mut app, KeyCode::Esc);
    open_work_snoozed(&mut app, 80, 24);
    keys(&mut app, "j");
    assert_eq!(mailbox_of(&store, launch), Some(inbox));
}

#[test]
fn help_names_the_snooze_key() {
    let mut app = app_with(seeded_store(), environment());
    keys(&mut app, "?");
    let screen = text_of(&draw(&mut app, 160, 200));
    assert!(screen.contains("B          snooze"), "{screen}");
    assert!(screen.contains("Unsnooze"), "{screen}");
}

#[test]
fn the_terminal_ui_wakes_snoozed_conversations_when_it_syncs() {
    // Only the terminal UI is open: it takes the sync lock, and with it
    // the snooze timer, which wakes a snooze that is due.
    let store = store_with_a_snoozed_folder();
    let (work, _) = accounts(&store);
    let inbox = mailbox_id(&store, work, MailboxRole::Inbox);
    let snoozed = mailbox_id(&store, work, MailboxRole::Snoozed);
    // 東京オフィスの会議 is read; waking marks it unread.
    let tokyo = store
        .list_threads(inbox, 0..10)
        .expect("threads")
        .into_iter()
        .find(|thread| thread.subject.contains("東京"))
        .expect("the Tokyo thread")
        .id;
    let soon = Stamp::from_seconds(Stamp::now().seconds() + 2)
        .expect("a time")
        .format_utc();
    snooze(&store, tokyo, &soon).expect("snoozed");
    assert_eq!(mailbox_of(&store, tokyo), Some(snoozed));

    let runtime = zmail_sync::BackgroundRuntime::start(1).expect("a runtime");
    let sync = zmail_sync::SyncService::with_sync_lock(
        runtime.handle().clone(),
        store.clone(),
        zmail_security::InMemorySecretStore::shared(),
    )
    .expect("the service starts");
    assert!(sync.runs_sync(), "nothing else syncs");
    let mut app = App::new(AppOptions {
        store: store.clone(),
        sync: Some(sync),
        runtime: Some(runtime.handle().clone()),
        env: environment(),
        clock: Arc::new(super::now),
        hour_cycle: HourCycle::H24,
        version: "0.0.0-test".to_owned(),
        arrivals: None,
        secrets: None,
        network: None,
    });
    open_work_inbox(&mut app, 80, 24);
    assert!(!text_of(&draw(&mut app, 80, 24)).contains("東京"));

    let deadline = Instant::now() + Duration::from_secs(30);
    while mailbox_of(&store, tokyo) != Some(inbox) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(mailbox_of(&store, tokyo), Some(inbox), "woken");
    assert!(
        !store
            .thread_state(tokyo)
            .expect("the thread loads")
            .expect("the thread")
            .is_read(),
        "back unread"
    );
    assert_eq!(wake_time(&store, tokyo).expect("the lookup"), None);
    // The index shows it at its next look at the store.
    app.refresh();
    let screen = text_of(&draw(&mut app, 80, 24));
    assert!(screen.contains("東京"), "{screen}");
}
