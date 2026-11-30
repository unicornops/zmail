//! Setup → Accounts: the list, every step of Add (presets, discovery with
//! its progress and the ISPDB question, the sign-in methods, the servers,
//! OAuth locally and over SSH, the connection test, the identity, saving),
//! Change and Delete, Proton's steps, and that no password or hostile
//! server string ever reaches the screen.
//!
//! Discovery runs against a fake network, so nothing here leaves the
//! machine except the connection test's attempt on a closed local port.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crossterm::event::KeyCode;
use ratatui::style::Color;
use url::Url;
use zmail_autodiscover::{
    Discovery, DnsLookup, EmailAddress, Fetch, FetchResponse, MxRecord, Network, PortProbe,
    SrvRecord, Step as DiscoveryStep, StepFindings,
};
use zmail_core::{AuthKind, ProtocolKind, time::HourCycle};
use zmail_security::{InMemorySecretStore, SecretStore};
use zmail_setup::check::CheckPart;
use zmail_store::LocalStore;

use super::{
    app_with, assert_printable, assert_snapshot, control, draw, environment, key, keys, now,
    open_work_inbox, row_of, seeded_store, text_of,
};
use crate::{
    accounts::Step,
    app::{App, AppOptions, Effect, Environment, NO_ACCOUNTS, Prompt, Screen},
};

const AUTOCONFIG_URL: &str = "https://autoconfig.example.test/mail/config-v1.1.xml";

const AUTOCONFIG: &str = r#"<?xml version="1.0"?>
<clientConfig version="1.1"><emailProvider id="example.test">
  <incomingServer type="imap"><hostname>imap.example.test</hostname><port>993</port>
    <socketType>SSL</socketType><authentication>password-cleartext</authentication>
    <username>%EMAILADDRESS%</username></incomingServer>
  <outgoingServer type="smtp"><hostname>smtp.example.test</hostname><port>465</port>
    <socketType>SSL</socketType><authentication>password-cleartext</authentication>
    <username>%EMAILADDRESS%</username></outgoingServer>
</emailProvider></clientConfig>"#;

/// The password typed in these tests, which must never be drawn.
const PASSWORD: &str = "hunter2-secret-app-password";

/// Serves the autoconfig file, or fails every request with a hostile
/// error message.
struct FakeWeb {
    autoconfig: bool,
}

impl Fetch for FakeWeb {
    fn get(&self, url: &Url) -> Result<FetchResponse, String> {
        if self.autoconfig && url.as_str() == AUTOCONFIG_URL {
            return Ok(FetchResponse {
                status: 200,
                url: url.clone(),
                body: AUTOCONFIG.as_bytes().to_vec(),
            });
        }
        if self.autoconfig {
            return Ok(FetchResponse {
                status: 404,
                url: url.clone(),
                body: Vec::new(),
            });
        }
        Err("dns error: \x1b]0;owned\x07no record \x1b[2Jfound\u{202e}".to_owned())
    }
}

struct NoPorts;

impl PortProbe for NoPorts {
    fn reachable(&self, _: &str, _: u16) -> bool {
        false
    }
}

fn network(autoconfig: bool) -> Network {
    Network {
        fetch: Arc::new(FakeWeb { autoconfig }),
        dns: None,
        probe: Arc::new(NoPorts),
    }
}

/// A domain that publishes no settings: every request is a 404.
struct NoSettings;

impl Fetch for NoSettings {
    fn get(&self, url: &Url) -> Result<FetchResponse, String> {
        Ok(FetchResponse {
            status: 404,
            url: url.clone(),
            body: Vec::new(),
        })
    }
}

/// DNS whose `_imaps` and `_submissions` records for example.test point
/// at the host it holds.
struct SrvTo(&'static str);

impl DnsLookup for SrvTo {
    fn srv(&self, name: &str) -> Result<Vec<SrvRecord>, String> {
        let port = match name {
            "_imaps._tcp.example.test" => 993,
            "_submissions._tcp.example.test" => 465,
            _ => return Ok(Vec::new()),
        };
        Ok(vec![SrvRecord {
            priority: 0,
            weight: 0,
            port,
            target: format!("{}.", self.0),
        }])
    }

    fn mx(&self, _: &str) -> Result<Vec<MxRecord>, String> {
        Ok(Vec::new())
    }
}

/// An app whose discovery finds `jane@example.test`'s servers only in
/// DNS records pointing at `target` (the domain serves no settings
/// file), at the step after discovery.
fn discovered_by_srv(target: &'static str) -> App {
    let store = Arc::new(LocalStore::open_ephemeral().expect("a store"));
    let (mut app, _) = setup_app(store, environment(), true);
    app.network = Network {
        dns: Some(Arc::new(SrvTo(target))),
        fetch: Arc::new(NoSettings),
        probe: Arc::new(NoPorts),
    };
    start_adding(&mut app);
    keys(&mut app, "jane@example.test");
    key(&mut app, KeyCode::Enter);
    wait_for(&mut app, "discovery to finish", |app| {
        app.add.as_ref().is_some_and(|add| add.step == Step::Method)
    });
    app
}

/// An app that can add accounts: an in-memory keychain, the fake network
/// and (for the connection test) a runtime.
fn setup_app(
    store: Arc<LocalStore>,
    env: Environment,
    autoconfig: bool,
) -> (App, Arc<dyn SecretStore>) {
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    let app = App::new(AppOptions {
        store,
        sync: None,
        runtime: Some(runtime()),
        env,
        clock: Arc::new(now),
        hour_cycle: HourCycle::H24,
        version: "0.0.0-test".to_owned(),
        arrivals: None,
        secrets: Some(secrets.clone()),
        network: Some(network(autoconfig)),
    });
    (app, secrets)
}

/// A runtime shared by the tests, kept for the process.
fn runtime() -> tokio::runtime::Handle {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("a runtime")
        })
        .handle()
        .clone()
}

fn empty_app() -> (App, Arc<dyn SecretStore>) {
    let store = Arc::new(LocalStore::open_ephemeral().expect("a store"));
    setup_app(store, environment(), true)
}

fn add(app: &App) -> &crate::accounts::AddAccount {
    app.add.as_ref().expect("an account is being added")
}

fn add_mut(app: &mut App) -> &mut crate::accounts::AddAccount {
    app.add.as_mut().expect("an account is being added")
}

/// Ticks until `done`, or fails after a few seconds.
fn wait_for(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(app) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
        app.tick();
    }
}

/// The screen, checked for printable text and the password.
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let buffer = draw(app, width, height);
    assert_printable(&buffer);
    let text = text_of(&buffer);
    assert!(!text.contains(PASSWORD), "the password is drawn:\n{text}");
    text
}

/// From the first run's Main Menu to the address step.
fn start_adding(app: &mut App) {
    assert_eq!(app.status.as_deref(), Some(NO_ACCOUNTS));
    keys(app, "s");
    assert_eq!(app.screen, Screen::AddAccount, "S goes straight to Add");
}

#[test]
fn the_accounts_list_and_its_commands() {
    let (mut app, _) = setup_app(seeded_store(), environment(), true);
    keys(&mut app, "s");
    assert_eq!(app.screen, Screen::Setup, "with accounts, S is Setup");
    keys(&mut app, "a");
    assert_eq!(app.screen, Screen::Accounts);
    for (width, height) in [(80, 24), (160, 48)] {
        let buffer = draw(&mut app, width, height);
        assert_snapshot(&format!("accounts-{width}x{height}"), &buffer);
    }
    keys(&mut app, "n");
    assert_eq!(app.accounts_cursor, 1);
    key(&mut app, KeyCode::Left);
    assert_eq!(app.screen, Screen::Setup, "< goes back to Setup");
}

#[test]
fn the_accounts_list_shows_the_sync_details_of_the_account_under_the_cursor() {
    let store = seeded_store();
    let (_, proton) = seed_jmap_and_proton(&store);
    let home = store.list_accounts().expect("accounts")[1].id;
    store
        .record_sync_success(
            proton,
            "Fetched 512 of 2,000 messages; older mail is still arriving",
            r#"{"event_id":"ev","backfill_end_id":"m512","listed":512,"total":2000}"#,
        )
        .expect("recorded");
    // The error comes from the server, so it may carry escapes.
    for _ in 0..3 {
        store
            .record_sync_failure(
                home,
                "Sync failed",
                "connection refused\x1b[2J by \u{202E}imap.home.example",
            )
            .expect("recorded");
    }
    let (mut app, _) = setup_app(store, environment(), true);
    keys(&mut app, "sa");
    assert_eq!(app.screen, Screen::Accounts);
    // The store stamps the real time; pin the times so the screen is stable.
    app.refresh();
    for account in &mut app.accounts {
        let status = &mut account.sync_status;
        status.last_attempt_at = Some(super::ago(1));
        if status.last_success_at.is_some() {
            status.last_success_at = Some(super::ago(1));
        }
    }

    keys(&mut app, "n");
    let buffer = draw(&mut app, 80, 24);
    assert_printable(&buffer);
    assert_snapshot("accounts-details-failed-80x24", &buffer);
    let text = text_of(&buffer);
    assert!(text.contains("Retrying") || text.contains("Sync failed"));
    assert!(text.contains("3 times in a row"), "{text}");

    keys(&mut app, "nn");
    let buffer = draw(&mut app, 80, 24);
    let text = text_of(&buffer);
    assert!(
        text.contains("Last synced : Thu 15 Oct 2026, 11:59"),
        "{text}"
    );
    // Only a build with Proton reads its checkpoint.
    #[cfg(feature = "proton")]
    {
        assert_snapshot("accounts-details-proton-80x24", &buffer);
        assert!(
            text.contains("Older mail  : 1,488 of 2,000 messages still to fetch"),
            "{text}"
        );
    }
}

// Issue #478: while older Proton mail arrives, the details say what the
// last stretch of it cost, so the download rate can be read off.
#[cfg(feature = "proton")]
#[test]
fn the_proton_sync_details_show_what_the_last_stretch_cost() {
    let store = seeded_store();
    let (_, proton) = seed_jmap_and_proton(&store);
    store
        .record_sync_success(
            proton,
            "Fetched 5,080 of 85,000 messages; older mail is still arriving",
            r#"{"event_id":"ev","backfill_end_id":"m9","listed":5080,"total":85000,
            "stretch":{"messages":1016,"total_ms":16600,
            "events":{"requests":1,"ms":300},
            "lookups":{"requests":4,"rate_limited":1,"ms":12500,"waited_ms":12000},
            "pages":{"requests":8,"ms":3300},
            "write_ms":200,"ended_at_ms":1800000000000,"since_previous_ms":1700}}"#,
        )
        .expect("recorded");
    let (mut app, _) = setup_app(store, environment(), true);
    keys(&mut app, "sa");
    app.refresh();
    for account in &mut app.accounts {
        let status = &mut account.sync_status;
        status.last_attempt_at = Some(super::ago(1));
        if status.last_success_at.is_some() {
            status.last_success_at = Some(super::ago(1));
        }
    }
    let row = app
        .accounts
        .iter()
        .position(|account| account.id == proton)
        .expect("the Proton account");
    for _ in 0..row {
        keys(&mut app, "n");
    }
    let buffer = draw(&mut app, 160, 48);
    assert_printable(&buffer);
    assert_snapshot("accounts-details-proton-stretch-160x48", &buffer);
    let text = text_of(&buffer);
    assert!(
        text.contains(
            "Last stretch : 1,016 messages in 16.6 s, writing 0.2 s; about 3,331 a minute"
        ),
        "{text}"
    );
    assert!(
        text.contains("Its requests : 13 in 16.1 s: events 0.3 s, addresses and labels 12.5 s"),
        "{text}"
    );
}

#[test]
fn delete_asks_then_removes_the_account_and_its_secrets() {
    let (mut app, secrets) = setup_app(seeded_store(), environment(), true);
    let work = app.accounts[0].id;
    secrets.set_account_secret(work, PASSWORD).expect("kept");
    keys(&mut app, "sa");
    keys(&mut app, "d");
    assert!(matches!(app.prompt, Some(Prompt::RemoveAccount { .. })));
    assert_snapshot("accounts-delete-80x24", &draw(&mut app, 80, 24));
    keys(&mut app, "n");
    assert_eq!(app.accounts.len(), 2, "n keeps it");
    keys(&mut app, "dy");
    assert_eq!(app.accounts.len(), 1);
    assert!(secrets.get_account_secret(work).is_err());
    assert!(
        app.status
            .as_deref()
            .is_some_and(|status| status.starts_with("Removed Work")),
        "{:?}",
        app.status
    );
}

#[test]
fn change_saves_a_new_password_hidden_and_cycles_the_cache_budget() {
    let (mut app, secrets) = setup_app(seeded_store(), environment(), true);
    let work = app.accounts[0].id;
    keys(&mut app, "sa");
    keys(&mut app, "c");
    assert_eq!(app.screen, Screen::EditAccount);
    keys(&mut app, PASSWORD);
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("New password : [hidden]"), "{text}");
    assert_snapshot("account-change-80x24", &draw(&mut app, 80, 24));
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        secrets.get_account_secret(work).expect("kept").as_str(),
        PASSWORD
    );
    assert!(
        app.edit
            .as_ref()
            .expect("still changing")
            .password
            .is_empty()
    );

    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        app.store.account_disk_budget_bytes(work).expect("read"),
        Some(250 * 1024 * 1024)
    );
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.screen, Screen::Accounts);
}

/// Links Work's identity to a server identity whose name differs and
/// whose strings are hostile (a conflict), and leaves a second identity
/// the server stopped listing.
fn seed_identities_needing_attention(store: &LocalStore) {
    use zmail_core::identity_sync::{IdentityValues, ServerIdentity};
    let work = store.list_accounts().expect("accounts")[0].id;
    let server = |id: &str, email: &str, name: &str, signature: &str| ServerIdentity {
        id: id.to_owned(),
        email: email.to_owned(),
        values: IdentityValues {
            name: name.to_owned(),
            reply_to: String::new(),
            signature: signature.to_owned(),
        },
        may_delete: true,
    };
    let both = [
        server(
            "i1",
            "me@work.example",
            "Work\x1b[2J \u{202E}Server",
            "-- sent\x1b]0;pwned\x07 from\nthe web",
        ),
        server("i2", "help@work.example", "Help desk", ""),
    ];
    store.merge_server_identities(work, &both).expect("merged");
    store
        .merge_server_identities(work, &both[..1])
        .expect("merged");
}

#[test]
fn change_lists_identities_and_offers_both_directions_for_a_differing_one() {
    use zmail_core::identity_sync::IdentitySyncStatus;

    let store = seeded_store();
    seed_identities_needing_attention(&store);
    let (mut app, _) = setup_app(store, environment(), true);
    let work = app.accounts[0].id;
    keys(&mut app, "sa");
    keys(&mut app, "c");
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    for (width, height) in [(80, 24), (160, 48)] {
        let text = screen(&mut app, width, height);
        assert!(
            text.contains("changed in Zmail and on the server"),
            "{text}"
        );
        assert!(
            text.contains("UpdServer") && text.contains("UseServer"),
            "{text}"
        );
        assert!(!text.contains("pwned\u{7}"), "{text}");
        assert_snapshot(
            &format!("account-identities-{width}x{height}"),
            &draw(&mut app, width, height),
        );
    }

    // Updating the server needs the sync service, which tests lack.
    keys(&mut app, "u");
    assert_eq!(
        app.status.as_deref(),
        Some("This Zmail can't reach the server right now")
    );

    // S takes the server's values, filtered only when drawn.
    keys(&mut app, "s");
    let identities = app.store.list_synced_identities(work).expect("identities");
    assert_eq!(identities[0].status, IdentitySyncStatus::InSync);
    assert_eq!(identities[0].local.name, "Work\x1b[2J \u{202E}Server");
    screen(&mut app, 80, 24);

    // The one the server no longer lists: R or D, and D asks first.
    key(&mut app, KeyCode::Down);
    let text = screen(&mut app, 160, 48);
    assert!(
        text.contains("help@work.example is no longer on the server"),
        "{text}"
    );
    assert!(
        text.contains("Recreate") && text.contains("Remove"),
        "{text}"
    );
    keys(&mut app, "d");
    assert!(matches!(app.prompt, Some(Prompt::RemoveIdentity { .. })));
    keys(&mut app, "n");
    assert_eq!(
        app.store.list_identities(work).expect("identities").len(),
        2
    );
    keys(&mut app, "d");
    keys(&mut app, "y");
    assert_eq!(
        app.store.list_identities(work).expect("identities").len(),
        1
    );
    assert_eq!(
        app.status.as_deref(),
        Some("Removed help@work.example from Zmail")
    );
    assert_eq!(
        app.edit.as_ref().expect("still changing").cursor,
        crate::accounts::EDIT_ROWS
    );
}

#[test]
fn the_identity_form_edits_an_identity_and_new_mail_uses_it() {
    let store = seeded_store();
    let (mut app, _) = setup_app(store.clone(), environment(), true);
    let work = app.accounts[0].id;
    keys(&mut app, "sa");
    keys(&mut app, "c");
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);

    // Ret opens the form; ^C leaves it unchanged.
    key(&mut app, KeyCode::Enter);
    assert!(app.edit.as_ref().is_some_and(|edit| edit.form.is_some()));
    assert!(screen(&mut app, 80, 24).contains("CHANGE IDENTITY"));
    keys(&mut app, "zz");
    control(&mut app, 'c');
    assert_eq!(app.status.as_deref(), Some("Nothing changed"));
    assert_eq!(
        app.store.list_identities(work).expect("identities")[0].display_name,
        "Work"
    );

    // A bad address keeps the form open, saying why under the field.
    keys(&mut app, "e");
    control(&mut app, 'u');
    keys(&mut app, "Me at work");
    key(&mut app, KeyCode::Tab);
    control(&mut app, 'u');
    keys(&mut app, "not an address");
    control(&mut app, 'x');
    assert_eq!(
        app.status.as_deref(),
        Some("Address: Enter an address like name@example.com.")
    );
    for (width, height) in [(80, 24), (160, 48)] {
        let text = screen(&mut app, width, height);
        assert!(text.contains("Enter an address like"), "{text}");
        assert_snapshot(
            &format!("identity-form-error-{width}x{height}"),
            &draw(&mut app, width, height),
        );
    }

    // Fixed, with a reply-to and a two-line signature: saved in Zmail only
    // (IMAP keeps identities locally).
    control(&mut app, 'u');
    keys(&mut app, "me@work.example");
    key(&mut app, KeyCode::Down);
    keys(&mut app, "team@work.example");
    key(&mut app, KeyCode::Enter);
    keys(&mut app, "Regards");
    key(&mut app, KeyCode::Enter);
    keys(&mut app, "Me");
    control(&mut app, 'x');
    assert!(app.prompt.is_none());
    assert_eq!(app.status.as_deref(), Some("Saved me@work.example"));
    let saved = &app.store.list_synced_identities(work).expect("identities")[0];
    assert_eq!(saved.local.name, "Me at work");
    assert_eq!(saved.local.reply_to, "team@work.example");
    assert_eq!(saved.local.signature, "Regards\nMe");
    assert!(app.edit.as_ref().is_some_and(|edit| edit.form.is_none()));

    // A new message starts from the edited signature.
    let mut app = app_with(store, environment());
    open_work_inbox(&mut app, 80, 24);
    keys(&mut app, "c");
    let compose = app.compose.as_ref().expect("composing");
    assert_eq!(compose.text(crate::compose::Field::Body), "\n\nRegards\nMe");
}

/// Adds a JMAP account, Fastmail, whose identity and help desk are linked
/// to server identities the user may delete (the help desk's name is
/// hostile), and a Proton account; returns their ids.
fn seed_jmap_and_proton(store: &LocalStore) -> (i64, i64) {
    use zmail_core::{
        CachePolicySummary, NewAccount, NewIdentity,
        identity_sync::{IdentityValues, ServerIdentity},
    };
    let account = |name: &str, protocol: ProtocolKind, email: &str| NewAccount {
        display_name: name.to_owned(),
        protocol,
        auth: AuthKind::Password,
        endpoint: "https://api.fast.example/jmap/session".to_owned(),
        username: email.to_owned(),
        cache_policy: CachePolicySummary::performance_first(),
        outgoing: None,
        identities: vec![NewIdentity {
            display_name: name.to_owned(),
            email_address: email.to_owned(),
            signature: String::new(),
            is_primary: true,
        }],
    };
    let jmap = store
        .insert_account(&account("Fastmail", ProtocolKind::Jmap, "me@fast.example"))
        .expect("stored");
    let proton = store
        .insert_account(&account(
            "Proton",
            ProtocolKind::Proton,
            "me@proton.example",
        ))
        .expect("stored");
    let server = |id: &str, email: &str, name: &str| ServerIdentity {
        id: id.to_owned(),
        email: email.to_owned(),
        values: IdentityValues {
            name: name.to_owned(),
            reply_to: String::new(),
            signature: "-- sent\x1b]0;pwned\x07 from the server".to_owned(),
        },
        may_delete: true,
    };
    store
        .merge_server_identities(
            jmap,
            &[
                server("i1", "me@fast.example", "Fastmail"),
                server("i2", "help@fast.example", "Help\x1b[2J \u{202E}desk"),
            ],
        )
        .expect("merged");
    (jmap, proton)
}

#[test]
fn a_jmap_identity_keeps_its_address_and_the_server_is_offered_each_change() {
    use zmail_core::identity_sync::IdentitySyncStatus;

    let store = seeded_store();
    let (jmap, proton) = seed_jmap_and_proton(&store);
    let (mut app, _) = setup_app(store, environment(), true);
    keys(&mut app, "sa");
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    keys(&mut app, "c");
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    for (width, height) in [(80, 24), (160, 48)] {
        let text = screen(&mut app, width, height);
        assert!(text.contains("(primary, same as the server)"), "{text}");
        assert!(!text.contains("pwned\u{7}"), "{text}");
        assert_snapshot(
            &format!("identity-list-{width}x{height}"),
            &draw(&mut app, width, height),
        );
    }

    // The help desk: its address is the server's, drawn fixed, and the
    // cursor skips it (Name, Reply-To, Signature).
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    for (width, height) in [(80, 24), (160, 48)] {
        let text = screen(&mut app, width, height);
        assert!(text.contains("The server sets this address"), "{text}");
        assert!(text.contains("^X") && text.contains("Save"), "{text}");
        assert!(!text.contains("pwned\u{7}"), "{text}");
        assert_snapshot(
            &format!("identity-form-{width}x{height}"),
            &draw(&mut app, width, height),
        );
    }
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Tab);
    control(&mut app, 'u');
    keys(&mut app, "-- The help desk");
    control(&mut app, 'x');
    // Saved; the server can have it too.
    assert!(matches!(
        app.prompt,
        Some(Prompt::IdentityToServer { create: false, .. })
    ));
    let help = app
        .store
        .list_synced_identities(jmap)
        .expect("identities")
        .into_iter()
        .find(|identity| identity.identity.email_address == "help@fast.example")
        .expect("listed");
    assert_eq!(help.status, IdentitySyncStatus::ChangedHere);
    assert_eq!(help.local.signature, "-- The help desk");
    // The untouched name keeps its stored value, not the filtered one.
    assert_eq!(help.local.name, "Help\x1b[2J \u{202E}desk");
    assert!(
        app.prompt_text()
            .is_some_and(|text| text.contains("Update the server too?"))
    );
    // (Updating needs the sync service, which tests lack; the live James
    // test covers it.)
    keys(&mut app, "y");
    assert_eq!(
        app.status.as_deref(),
        Some("This Zmail can't reach the server right now")
    );

    // Add, and keep it in Zmail.
    keys(&mut app, "a");
    assert!(screen(&mut app, 80, 24).contains("ADD IDENTITY"));
    keys(&mut app, "Alias");
    key(&mut app, KeyCode::Tab);
    keys(&mut app, "alias@fast.example");
    control(&mut app, 'x');
    assert!(matches!(
        app.prompt,
        Some(Prompt::IdentityToServer { create: true, .. })
    ));
    keys(&mut app, "n");
    assert_eq!(app.status.as_deref(), Some("Added alias@fast.example"));
    let identities = app.store.list_synced_identities(jmap).expect("identities");
    assert_eq!(identities.len(), 3);
    assert_eq!(identities[2].status, IdentitySyncStatus::Local);

    // The cursor is on it: make it primary, and it lists first.
    keys(&mut app, "*");
    assert_eq!(
        app.status.as_deref(),
        Some("New mail now starts from alias@fast.example")
    );
    let identities = app.store.list_identities(jmap).expect("identities");
    assert_eq!(identities[0].email_address, "alias@fast.example");
    assert!(identities[0].is_primary);
    let edit = app.edit.as_ref().expect("changing");
    assert_eq!(
        edit.identity_at_cursor()
            .map(|identity| identity.identity.id),
        Some(identities[0].id)
    );

    // The primary stays.
    keys(&mut app, "d");
    assert!(app.prompt.is_none());
    assert!(
        app.status
            .as_deref()
            .is_some_and(|status| status.contains("primary identity, so it stays"))
    );

    // The help desk: removing it asks, offering the server too.
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    keys(&mut app, "d");
    assert!(matches!(
        app.prompt,
        Some(Prompt::RemoveIdentity {
            everywhere: true,
            ..
        })
    ));
    assert!(
        app.commands()
            .iter()
            .any(|entry| entry.label == "AndServer"),
        "{:?}",
        app.commands()
    );
    keys(&mut app, "n");
    assert_eq!(app.status.as_deref(), Some("Nothing removed"));
    keys(&mut app, "d");
    keys(&mut app, "s");
    assert_eq!(
        app.status.as_deref(),
        Some("This Zmail can't reach the server right now")
    );
    keys(&mut app, "d");
    keys(&mut app, "y");
    assert_eq!(
        app.status.as_deref(),
        Some("Removed help@fast.example from Zmail")
    );
    assert_eq!(
        app.store.list_identities(jmap).expect("identities").len(),
        2
    );

    // The server still lists it, so it is hidden from later syncs, under
    // Hidden identities; Ret brings it back.
    let edit = app.edit.as_ref().expect("changing");
    assert_eq!(edit.hidden.len(), 1);
    let rows = edit.rows();
    while app.edit.as_ref().is_some_and(|edit| edit.cursor + 1 < rows) {
        key(&mut app, KeyCode::Down);
    }
    for (width, height) in [(80, 24), (160, 48)] {
        let text = screen(&mut app, width, height);
        assert!(text.contains("Hidden identities"), "{text}");
        assert!(text.contains("BringBack"), "{text}");
        assert!(!text.contains('\u{202E}'), "{text}");
        assert_snapshot(
            &format!("identity-hidden-{width}x{height}"),
            &draw(&mut app, width, height),
        );
    }
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        app.status.as_deref(),
        Some("Brought back help@fast.example")
    );
    assert_eq!(
        app.store.list_identities(jmap).expect("identities").len(),
        3
    );
    assert!(
        app.store
            .list_hidden_identities(jmap)
            .expect("hidden")
            .is_empty()
    );

    // Proton: no adding, and the address is Proton's.
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Down);
    keys(&mut app, "c");
    // (On the first row, letters type the new password.)
    key(&mut app, KeyCode::Down);
    keys(&mut app, "a");
    assert!(
        app.status
            .as_deref()
            .is_some_and(|status| status.contains("Proton's settings")),
        "{:?}",
        app.status
    );
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    let form = app
        .edit
        .as_ref()
        .and_then(|edit| edit.form.as_ref())
        .expect("the form is open");
    assert!(!form.address_editable);
    assert_eq!(app.edit.as_ref().map(|edit| edit.account.id), Some(proton));
}

#[test]
fn a_preset_address_skips_discovery_and_the_password_never_shows() {
    let (mut app, secrets) = empty_app();
    start_adding(&mut app);
    // Builds with Proton offer it on this step.
    let name = if cfg!(feature = "proton") {
        "add-address-proton"
    } else {
        "add-address"
    };
    for (width, height) in [(80, 24), (160, 48)] {
        assert_snapshot(
            &format!("{name}-{width}x{height}"),
            &draw(&mut app, width, height),
        );
    }
    keys(&mut app, "jane@icloud.com");
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Method, "no discovery for iCloud");
    assert!(add(&app).discovery.is_none());
    assert_snapshot("add-method-80x24", &draw(&mut app, 80, 24));
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("App password for iCloud"), "{text}");
    assert!(
        text.contains("app-specific password"),
        "the GUI's hint:\n{text}"
    );

    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Credentials);
    keys(&mut app, "Jane Doe");
    key(&mut app, KeyCode::Tab);
    keys(&mut app, PASSWORD);
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("Password : [hidden]"), "{text}");
    assert_snapshot("add-credentials-80x24", &draw(&mut app, 80, 24));

    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Servers);
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("imap.mail.me.com"), "{text}");
    assert_snapshot("add-servers-80x24", &draw(&mut app, 80, 24));
    assert!(
        !format!("{:?}", add(&app).form).contains(PASSWORD),
        "Debug leaves the password out"
    );

    // Skip the live test: the identity step, then saving.
    add_mut(&mut app).step = Step::Identity;
    add_mut(&mut app).focus = 0;
    add_mut(&mut app).form.identity_email = "jane@icloud.com".to_owned();
    assert_snapshot("add-identity-80x24", &draw(&mut app, 80, 24));
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Tab);
    keys(&mut app, "Jane");
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Done, "{:?}", add(&app).error);
    let account_id = add(&app).account_id.expect("saved");
    assert_eq!(
        secrets
            .get_account_secret(account_id)
            .expect("kept")
            .as_str(),
        PASSWORD
    );
    assert!(add(&app).form.password.is_empty(), "forgotten once saved");
    let stored = app.store.list_accounts().expect("accounts");
    assert_eq!(stored[0].username, "jane@icloud.com");
    let identities = app.store.list_identities(account_id).expect("identities");
    assert_eq!(identities[0].display_name, "Jane Doe");
    assert_eq!(identities[0].signature, "Jane");
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("jane@icloud.com is added"), "{text}");
    assert_snapshot("add-done-80x24", &draw(&mut app, 80, 24));
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.screen, Screen::Accounts);
    assert_eq!(app.accounts.len(), 1);
}

#[test]
fn discovery_shows_each_step_and_asks_before_mozilla() {
    let (mut app, _) = empty_app();
    start_adding(&mut app);
    keys(&mut app, "jane@example.test");
    // A step part way through, for the snapshot.
    let email = EmailAddress::parse("jane@example.test").expect("valid");
    let mut discovery = Discovery::new(email.clone(), false);
    discovery.record(DiscoveryStep::DomainAutoconfig, Ok(StepFindings::default()));
    {
        let add = add_mut(&mut app);
        add.step = Step::Discovering;
        add.discovery = Some(discovery);
        add.running = Some(DiscoveryStep::WellKnownJmap);
    }
    assert_snapshot("add-discovering-80x24", &draw(&mut app, 80, 24));

    // Every step before ISPDB ran: the question.
    let mut discovery = Discovery::new(email, false);
    discovery.record(DiscoveryStep::DomainAutoconfig, Ok(StepFindings::default()));
    discovery.record(
        DiscoveryStep::WellKnownJmap,
        Err("error sending request: dns error: no record found".to_owned()),
    );
    {
        let add = add_mut(&mut app);
        add.discovery = Some(discovery);
        add.running = None;
    }
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("Ask Mozilla's database?"), "{text}");
    assert_snapshot("add-consent-80x24", &draw(&mut app, 80, 24));
    keys(&mut app, "n");
    wait_for(&mut app, "discovery to finish", |app| {
        app.add.as_ref().is_some_and(|add| add.step == Step::Method)
    });
    assert!(add(&app).found.is_none(), "nothing found");
    assert_eq!(
        add(&app).form.imap_host,
        "imap.example.test",
        "the usual guess"
    );
}

#[test]
fn discovery_runs_in_the_background_and_fills_the_servers() {
    let (mut app, _) = empty_app();
    start_adding(&mut app);
    keys(&mut app, "jane@example.test");
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Discovering);
    wait_for(&mut app, "the autoconfig file", |app| {
        app.add.as_ref().is_some_and(|add| add.step == Step::Method)
    });
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("imap.example.test:993"), "{text}");
    assert!(text.contains("Password"), "{text}");
    assert!(
        !text.contains("Press Y"),
        "no question for the domain's own file"
    );
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Credentials);
}

#[test]
fn servers_dns_points_outside_the_domain_need_y_before_signing_in() {
    let mut app = discovered_by_srv("mail.provider.test");
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("mail.provider.test:993"), "{text}");
    assert!(
        text.contains("The DNS records for example.test point to mail.provider.test"),
        "the question shows:\n{text}"
    );
    assert!(text.contains("Press Y to use these servers"), "{text}");
    let buffer = draw(&mut app, 80, 24);
    let row = row_of(&buffer, "The DNS records");
    assert_eq!(
        buffer[(2, row)].fg,
        Color::Red,
        "the question is in the flag colour"
    );
    // Enter (or >) does nothing until the servers are confirmed.
    key(&mut app, KeyCode::Enter);
    keys(&mut app, ">");
    assert_eq!(add(&app).step, Step::Method, "no sign-in yet");
    assert_snapshot("add-method-outside-domain-80x24", &draw(&mut app, 80, 24));

    keys(&mut app, "y");
    let text = screen(&mut app, 80, 24);
    assert!(!text.contains("Press Y"), "{text}");
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Credentials);
    assert_eq!(add(&app).form.imap_host, "mail.provider.test");
}

#[test]
fn servers_dns_points_outside_the_domain_can_be_typed_instead() {
    let mut app = discovered_by_srv("mail.provider.test");
    keys(&mut app, "e");
    let text = screen(&mut app, 80, 24);
    assert!(!text.contains("The DNS records"), "{text}");
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Credentials, "on to the sign-in");
    keys(&mut app, "Jane Doe");
    key(&mut app, KeyCode::Tab);
    keys(&mut app, PASSWORD);
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Servers);
    let text = screen(&mut app, 80, 24);
    assert!(
        !text.contains("couldn't find"),
        "discovery did find something:\n{text}"
    );
    assert!(text.contains("mail.provider.test"), "editable:\n{text}");
}

/// `E` takes the servers into the form, and the question with them: the
/// servers step asks it too, and tests nothing until the servers from DNS
/// are confirmed (Use these servers) or typed over.
#[test]
fn e_still_asks_about_servers_left_as_found_outside_the_domain() {
    let mut app = discovered_by_srv("mail.provider.test");
    let tested = fake_check(&mut app, None);
    keys(&mut app, "e");
    key(&mut app, KeyCode::Enter);
    keys(&mut app, "Jane Doe");
    key(&mut app, KeyCode::Tab);
    keys(&mut app, PASSWORD);
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Servers);
    let text = screen(&mut app, 80, 24);
    assert!(
        text.contains("The DNS records for example.test point to mail.provider.test"),
        "the question shows:\n{text}"
    );
    assert!(text.contains("Use these servers"), "{text}");
    submit(&mut app);
    assert_eq!(add(&app).step, Step::Servers, "nothing tested yet");
    assert!(tested.lock().expect("lock").is_empty());
    assert!(
        add(&app)
            .error
            .as_deref()
            .is_some_and(|error| error.contains("Use these servers")),
        "{:?}",
        add(&app).error
    );

    // Use these servers, then Enter on the last row tests them.
    let row = add(&app)
        .rows()
        .iter()
        .position(|row| *row == crate::accounts::Row::UseServers)
        .expect("the row is on the form");
    add_mut(&mut app).focus = row;
    keys(&mut app, " ");
    submit(&mut app);
    wait_for(&mut app, "the connection test", |_| {
        tested.lock().expect("lock").len() == 2
    });
    assert_eq!(
        tested.lock().expect("lock")[0].1,
        "imaps://mail.provider.test:993"
    );
}

/// Servers typed over in the form after `E` are the user's own: no
/// question.
#[test]
fn e_asks_nothing_once_the_servers_are_typed_over() {
    let mut app = discovered_by_srv("mail.provider.test");
    let tested = fake_check(&mut app, None);
    keys(&mut app, "e");
    key(&mut app, KeyCode::Enter);
    keys(&mut app, "Jane Doe");
    key(&mut app, KeyCode::Tab);
    keys(&mut app, PASSWORD);
    key(&mut app, KeyCode::Enter);
    retype(
        &mut app,
        zmail_setup::AccountField::ImapHost,
        "imap.example.test",
    );
    let text = screen(&mut app, 80, 24);
    assert!(
        text.contains("The DNS records"),
        "SMTP is still DNS's:\n{text}"
    );
    retype(
        &mut app,
        zmail_setup::AccountField::SmtpHost,
        "smtp.example.test",
    );
    let text = screen(&mut app, 80, 24);
    assert!(!text.contains("The DNS records"), "{text}");
    assert!(!add(&app).rows().contains(&crate::accounts::Row::UseServers));
    submit(&mut app);
    wait_for(&mut app, "the connection test", |_| {
        tested.lock().expect("lock").len() == 2
    });
    assert_eq!(
        tested.lock().expect("lock")[0].1,
        "imaps://imap.example.test:993"
    );
}

#[test]
fn servers_dns_points_inside_the_domain_need_no_confirming() {
    let mut app = discovered_by_srv("mail.example.test");
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("mail.example.test:993"), "{text}");
    assert!(!text.contains("The DNS records"), "{text}");
    assert!(!text.contains("Press Y"), "{text}");
    assert_snapshot("add-method-in-domain-80x24", &draw(&mut app, 80, 24));
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Credentials);
}

#[test]
fn hostile_discovery_errors_are_filtered() {
    let store = Arc::new(LocalStore::open_ephemeral().expect("a store"));
    let (mut app, _) = setup_app(store, environment(), false);
    start_adding(&mut app);
    keys(&mut app, "jane@example.test");
    key(&mut app, KeyCode::Enter);
    wait_for(&mut app, "the ISPDB question", |app| {
        app.add.as_ref().is_some_and(|add| {
            add.running.is_none() && add.discovery.as_ref().is_some_and(Discovery::needs_consent)
        })
    });
    let text = screen(&mut app, 160, 48);
    assert!(text.contains("found"), "the error shows:\n{text}");
    assert!(
        !text.contains("owned\x07") && !text.contains('\u{202e}'),
        "{text}"
    );
}

#[test]
fn oauth_shows_the_url_and_opens_the_browser_locally() {
    let (mut app, _) = empty_app();
    start_adding(&mut app);
    keys(&mut app, "jane@gmail.com");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    assert!(add(&app).form.use_oauth);
    // The field being edited is in view, under the guide; PageUp reads
    // the guide, and typing brings the field back.
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("Your name"), "the field:\n{text}");
    for _ in 0..3 {
        key(&mut app, KeyCode::PageUp);
    }
    let text = screen(&mut app, 80, 24);
    assert!(
        text.contains("Create a Google Cloud project"),
        "the guide:\n{text}"
    );
    keys(&mut app, "Jane");
    let text = screen(&mut app, 80, 24);
    assert!(
        text.contains("Your name") && !text.contains("Create a Google Cloud project"),
        "the field:\n{text}"
    );
    key(&mut app, KeyCode::Tab);
    keys(&mut app, "42-abc.apps.googleusercontent.com");
    key(&mut app, KeyCode::Tab);
    keys(&mut app, "GOCSPX-not-shown");
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Servers);
    key(&mut app, KeyCode::End);
    while add(&app).focus + 1 < add(&app).rows().len() {
        key(&mut app, KeyCode::Tab);
    }
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Browser);
    let effects = app.take_effects();
    let url = add(&app).sign_in_url.clone().expect("a URL");
    assert!(url.starts_with("https://accounts.google.com/"), "{url}");
    assert!(!url.contains("GOCSPX"), "the secret never goes in the URL");
    assert_eq!(effects, vec![Effect::Open(url)]);
    // A fixed URL for the snapshot: the real one has a random state.
    add_mut(&mut app).sign_in_url = Some(fixed_url());
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("open this address yourself"), "{text}");
    assert!(!text.contains("SSH"), "{text}");
    assert_snapshot("add-oauth-80x24", &draw(&mut app, 80, 24));
    // Leaving stops the wait and frees the loopback port.
    control(&mut app, 'c');
    assert!(app.add.is_none());
}

fn fixed_url() -> String {
    "https://accounts.google.com/o/oauth2/v2/auth?response_type=code&client_id=42-abc.apps.googleusercontent.com&redirect_uri=http%3A%2F%2F127.0.0.1%3A8357%2Fcallback&state=STATE&code_challenge=CHALLENGE&code_challenge_method=S256&scope=https%3A%2F%2Fmail.google.com%2F".to_owned()
}

#[test]
fn oauth_over_ssh_says_the_redirect_cannot_reach_this_machine() {
    let store = Arc::new(LocalStore::open_ephemeral().expect("a store"));
    let (mut app, _) = setup_app(
        store,
        Environment {
            over_ssh: true,
            ..environment()
        },
        true,
    );
    start_adding(&mut app);
    keys(&mut app, "jane@gmail.com");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Down);
    let text = screen(&mut app, 80, 48);
    assert!(
        text.contains("connected over SSH"),
        "said on the method step:\n{text}"
    );
    key(&mut app, KeyCode::Enter);
    keys(&mut app, "Jane");
    key(&mut app, KeyCode::Tab);
    keys(&mut app, "42-abc.apps.googleusercontent.com");
    key(&mut app, KeyCode::Tab);
    keys(&mut app, "GOCSPX-x");
    key(&mut app, KeyCode::Enter);
    while add(&app).focus + 1 < add(&app).rows().len() {
        key(&mut app, KeyCode::Tab);
    }
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Browser);
    assert!(
        app.take_effects().is_empty(),
        "no browser opened on the remote machine"
    );
    add_mut(&mut app).sign_in_url = Some(fixed_url());
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("can't reach Zmail on this"), "{text}");
    assert_snapshot("add-oauth-ssh-80x24", &draw(&mut app, 80, 24));
    control(&mut app, 'c');
}

#[test]
fn the_connection_test_names_the_server_that_failed() {
    let (mut app, _) = empty_app();
    start_adding(&mut app);
    keys(&mut app, "jane@example.test");
    {
        // Straight to the servers: a closed port on this machine.
        let add = add_mut(&mut app);
        add.form.name = "Jane".to_owned();
        add.form.password = PASSWORD.to_owned();
        add.form.imap_host = "127.0.0.1".to_owned();
        add.form.imap_port = "9".to_owned();
        add.form.smtp_host = "127.0.0.1".to_owned();
        add.form.smtp_port = "9".to_owned();
        add.form
            .set_imap_security(zmail_autodiscover::Security::None);
        add.form.imap_port = "9".to_owned();
        add.form.allow_cleartext = true;
        add.step = Step::Servers;
    }
    while add(&app).focus + 1 < add(&app).rows().len() {
        key(&mut app, KeyCode::Tab);
    }
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Testing);
    wait_for(&mut app, "the connection test", |app| {
        app.add
            .as_ref()
            .is_some_and(|add| add.step != Step::Testing)
    });
    assert_eq!(add(&app).step, Step::Servers, "back to fix the server");
    let error = add(&app).error.clone().unwrap_or_default();
    assert!(
        error.starts_with("Zmail couldn't connect to the incoming server (127.0.0.1:9)"),
        "{error}"
    );
    screen(&mut app, 80, 24);

    // The testing step and an error state, with fixed text for the
    // snapshots (the operating system's own words differ).
    add_mut(&mut app).step = Step::Testing;
    add_mut(&mut app).error = None;
    add_mut(&mut app).checking = Some(CheckPart::Outgoing);
    assert_snapshot("add-testing-80x24", &draw(&mut app, 80, 24));
    add_mut(&mut app).step = Step::Servers;
    add_mut(&mut app).error = Some(
        "Zmail couldn't connect to the incoming server (127.0.0.1:9): IMAP authentication \
         failed: \x1b[31mNO\x1b[0m [AUTHENTICATIONFAILED] Invalid credentials"
            .to_owned(),
    );
    let text = screen(&mut app, 80, 24);
    assert!(!text.contains("[31m"), "{text}");
    assert_snapshot("add-error-80x24", &draw(&mut app, 80, 24));
}

#[test]
fn esc_goes_back_a_step_and_ctrl_c_cancels() {
    let (mut app, _) = empty_app();
    start_adding(&mut app);
    keys(&mut app, "jane@icloud.com");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Credentials);
    key(&mut app, KeyCode::Esc);
    assert_eq!(add(&app).step, Step::Method);
    key(&mut app, KeyCode::Esc);
    assert_eq!(add(&app).step, Step::Address);
    control(&mut app, 'c');
    assert!(app.add.is_none());
    assert_eq!(app.screen, Screen::Accounts);
    assert!(app.store.list_accounts().expect("accounts").is_empty());
}

#[test]
fn errors_show_beside_their_fields_and_pastes_are_text() {
    let (mut app, _) = empty_app();
    start_adding(&mut app);
    key(&mut app, KeyCode::Enter);
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("Enter your email address."), "{text}");
    app.handle_event(crossterm::event::Event::Paste(
        "jane@example.test\x1b[2J".to_owned(),
    ));
    assert_eq!(add(&app).form.email, "jane@example.test", "filtered");
}

#[test]
fn without_a_keychain_accounts_cannot_be_added() {
    let store = Arc::new(LocalStore::open_ephemeral().expect("a store"));
    let mut app = super::app_with(store, environment());
    keys(&mut app, "s");
    assert!(app.add.is_none());
    assert!(
        app.status
            .as_deref()
            .is_some_and(|status| status.contains("no keychain")),
        "{:?}",
        app.status
    );
}

#[test]
fn a_saved_account_is_an_imap_account_with_the_typed_servers() {
    let (mut app, _) = empty_app();
    start_adding(&mut app);
    keys(&mut app, "jane@example.test");
    {
        let add = add_mut(&mut app);
        add.form.password = PASSWORD.to_owned();
        add.form.imap_host = "imap.example.test".to_owned();
        add.form.smtp_host = "smtp.example.test".to_owned();
        add.form.identity_email = "jane@example.test".to_owned();
        add.step = Step::Identity;
    }
    while add(&app).focus + 1 < add(&app).rows().len() {
        key(&mut app, KeyCode::Tab);
    }
    key(&mut app, KeyCode::Enter);
    let account_id = add(&app).account_id.expect("saved");
    let target = app
        .store
        .sync_target(account_id)
        .expect("read")
        .expect("there");
    assert_eq!(target.protocol, ProtocolKind::Imap);
    assert_eq!(target.auth, AuthKind::Password);
    assert_eq!(target.endpoint, "imaps://imap.example.test:993");
}

#[cfg(feature = "proton")]
#[test]
fn proton_steps_show_the_risk_note_and_ask_for_the_code() {
    let (mut app, _) = empty_app();
    start_adding(&mut app);
    keys(&mut app, "zmail@proton.me");
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::ProtonSignIn);
    keys(&mut app, PASSWORD);
    let text = screen(&mut app, 80, 48);
    assert!(
        text.contains("signs in as Bridge"),
        "the GUI's note:\n{text}"
    );
    assert_snapshot("add-proton-80x24", &draw(&mut app, 80, 24));
    // Without a sync service there is no Proton connection to sign in on.
    key(&mut app, KeyCode::Enter);
    assert!(add(&app).proton.error.is_some());

    // Back to the address: a server account again.
    key(&mut app, KeyCode::Esc);
    assert_eq!(add(&app).step, Step::Address);
    let email = &mut add_mut(&mut app).form.email;
    email.clear();
    email.push_str("jane@example.test");
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).form.protocol, ProtocolKind::Imap);

    add_mut(&mut app).step = Step::ProtonTotp;
    add_mut(&mut app).focus = 0;
    add_mut(&mut app).proton.error = None;
    keys(&mut app, "123456");
    assert_snapshot("add-proton-totp-80x24", &draw(&mut app, 80, 24));
    add_mut(&mut app).step = Step::ProtonMailboxPassword;
    add_mut(&mut app).proton_input = PASSWORD.to_owned();
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("Mailbox password : [hidden]"), "{text}");
}

#[test]
fn the_field_being_edited_stays_in_view_in_a_small_terminal() {
    let (mut app, _) = empty_app();
    start_adding(&mut app);
    // 40x8 leaves four rows for the form, fewer than its introduction.
    let text = screen(&mut app, 40, 8);
    assert!(text.contains("Email address :"), "{text}");
    keys(&mut app, "jane@example.org");
    let text = screen(&mut app, 40, 8);
    assert!(text.contains("Email address : jane@example.org"), "{text}");
    // PageUp reads the introduction; typing brings the field back.
    key(&mut app, KeyCode::PageUp);
    let text = screen(&mut app, 40, 8);
    assert!(text.contains("Add an account"), "{text}");
    assert!(!text.contains("Email address"), "{text}");
    key(&mut app, KeyCode::Backspace);
    let text = screen(&mut app, 40, 8);
    assert!(text.contains("Email address : jane@example.or"), "{text}");
}

// ---------------------------------------------------------------------------
// Change → Edit server settings (#469)
// ---------------------------------------------------------------------------

/// What the fake connection test was asked: the half, the server and the
/// secret.
type Tested = Arc<std::sync::Mutex<Vec<(CheckPart, String, String)>>>;

/// Puts a fake connection test in the app's place: it records each half
/// and answers with `failure` for the incoming half, if any.
fn fake_check(app: &mut App, failure: Option<zmail_setup::check::CheckFailure>) -> Tested {
    let tested: Tested = Arc::default();
    let record = tested.clone();
    app.sign_in_check = crate::accounts::SignInCheck(Arc::new(move |account, secret, part| {
        let server = match part {
            CheckPart::Incoming => account.endpoint.clone(),
            CheckPart::Outgoing => account
                .outgoing
                .as_ref()
                .map(|outgoing| {
                    format!(
                        "{}:{}",
                        outgoing.host.as_deref().unwrap_or_default(),
                        outgoing.port.unwrap_or_default()
                    )
                })
                .unwrap_or_default(),
        };
        record
            .lock()
            .expect("lock")
            .push((part, server, secret.as_str().to_owned()));
        let answer = match (&failure, part) {
            (Some(failure), CheckPart::Incoming) => Err(failure.clone()),
            _ => Ok(()),
        };
        Box::pin(async move { answer })
    }));
    tested
}

/// The subjects of an account's conversations, in every folder.
fn subjects(store: &LocalStore, account_id: i64) -> Vec<String> {
    store
        .list_mailboxes(account_id)
        .expect("mailboxes")
        .into_iter()
        .flat_map(|mailbox| store.list_threads(mailbox.id, 0..100).expect("threads"))
        .map(|thread| thread.subject)
        .collect()
}

/// From the Accounts list to Work's server settings.
fn open_work_servers(app: &mut App) {
    keys(app, "sa");
    keys(app, "c");
    assert_eq!(app.screen, Screen::EditAccount);
    key(app, KeyCode::Down);
    key(app, KeyCode::Down);
    assert_eq!(
        app.edit.as_ref().expect("changing").cursor,
        crate::accounts::SERVERS_ROW
    );
    key(app, KeyCode::Enter);
    assert_eq!(app.screen, Screen::AddAccount);
    assert_eq!(add(app).step, Step::Servers);
}

/// Moves to `field` on the step's form and replaces its text.
fn retype(app: &mut App, field: zmail_setup::AccountField, text: &str) {
    let row = add(app)
        .rows()
        .iter()
        .position(|row| *row == crate::accounts::Row::Field(field))
        .expect("the field is on the form");
    add_mut(app).focus = row;
    control(app, 'u');
    keys(app, text);
}

/// Enter on the step's last row.
fn submit(app: &mut App) {
    while add(app).focus + 1 < add(app).rows().len() {
        key(app, KeyCode::Tab);
    }
    key(app, KeyCode::Enter);
}

#[test]
fn server_settings_test_a_new_port_then_save_it_keeping_the_account_and_its_mail() {
    let store = seeded_store();
    let (mut app, secrets) = setup_app(store.clone(), environment(), true);
    let work = app.accounts[0].id;
    secrets.set_account_secret(work, PASSWORD).expect("kept");
    let ids: Vec<i64> = app.accounts.iter().map(|account| account.id).collect();
    let mail = subjects(&store, work);
    assert!(!mail.is_empty());
    let tested = fake_check(&mut app, None);

    open_work_servers(&mut app);
    {
        let add = add(&app);
        assert!(add.editing.is_some());
        assert_eq!(add.form.imap_host, "mail.example.com");
        assert_eq!(add.form.imap_port, "993");
        assert!(
            !add.rows().contains(&crate::accounts::Row::Protocol),
            "the protocol stays"
        );
    }
    retype(&mut app, zmail_setup::AccountField::ImapPort, "1993");
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("Server settings for Work"), "{text}");
    assert!(
        !text.contains(zmail_setup::servers::RESET_TITLE),
        "the same server keeps its mail:\n{text}"
    );
    assert_snapshot("edit-servers-80x24", &draw(&mut app, 80, 24));
    submit(&mut app);
    wait_for(&mut app, "the connection test", |app| app.add.is_none());

    assert_eq!(app.screen, Screen::EditAccount, "back to Change");
    assert_eq!(
        tested.lock().expect("lock").as_slice(),
        [
            (
                CheckPart::Incoming,
                "imaps://mail.example.com:1993".to_owned(),
                PASSWORD.to_owned()
            ),
            (
                CheckPart::Outgoing,
                "mail.example.com:587".to_owned(),
                PASSWORD.to_owned()
            ),
        ],
        "both servers were tested with the saved password"
    );
    assert_eq!(
        store
            .account_servers(work)
            .expect("read")
            .expect("there")
            .settings
            .endpoint,
        "imaps://mail.example.com:1993"
    );
    let after: Vec<i64> = store
        .list_accounts()
        .expect("accounts")
        .iter()
        .map(|account| account.id)
        .collect();
    assert_eq!(after, ids, "the account keeps its id");
    assert_eq!(subjects(&store, work), mail, "and its mail");
    assert_eq!(
        secrets.get_account_secret(work).expect("kept").as_str(),
        PASSWORD
    );
    assert_eq!(
        app.status.as_deref(),
        Some("Server settings saved. Work is syncing.")
    );
}

/// The IMAP security choice offers STARTTLS between TLS and None, in
/// the server settings as in a new account; it moves the port to 143,
/// asks for no cleartext opt-in, and is saved as `imap+starttls://`
/// (#225).
#[test]
fn server_settings_move_an_account_to_starttls() {
    let store = seeded_store();
    let (mut app, secrets) = setup_app(store.clone(), environment(), true);
    let work = app.accounts[0].id;
    secrets.set_account_secret(work, PASSWORD).expect("kept");
    let mail = subjects(&store, work);
    let tested = fake_check(&mut app, None);

    open_work_servers(&mut app);
    let row = add(&app)
        .rows()
        .iter()
        .position(|row| *row == crate::accounts::Row::ImapSecurity)
        .expect("the IMAP security row");
    add_mut(&mut app).focus = row;
    keys(&mut app, " ");
    assert_eq!(
        add(&app).form.imap_security,
        zmail_autodiscover::Security::StartTls
    );
    assert_eq!(add(&app).form.imap_port, "143", "the usual port follows");
    assert!(
        !add(&app).rows().contains(&crate::accounts::Row::Cleartext),
        "STARTTLS is encrypted: no opt-in"
    );
    let text = screen(&mut app, 80, 24);
    let lines: Vec<&str> = text.lines().collect();
    let port = lines
        .iter()
        .position(|line| line.contains("Port : 143"))
        .unwrap_or_else(|| panic!("the IMAP port:\n{text}"));
    assert!(
        lines[port + 1].contains("Security : < STARTTLS >"),
        "{text}"
    );
    submit(&mut app);
    wait_for(&mut app, "the connection test", |app| app.add.is_none());

    assert_eq!(
        tested
            .lock()
            .expect("lock")
            .first()
            .map(|(_, server, _)| server.clone()),
        Some("imap+starttls://mail.example.com:143".to_owned())
    );
    assert_eq!(
        store
            .account_servers(work)
            .expect("read")
            .expect("there")
            .settings
            .endpoint,
        "imap+starttls://mail.example.com:143"
    );
    assert_eq!(
        subjects(&store, work),
        mail,
        "the same server keeps its mail"
    );
}

#[test]
fn a_failed_server_settings_test_changes_nothing() {
    let store = seeded_store();
    let (mut app, secrets) = setup_app(store.clone(), environment(), true);
    let work = app.accounts[0].id;
    secrets.set_account_secret(work, "saved").expect("kept");
    let before = store.account_servers(work).expect("read");
    let mail = subjects(&store, work);
    let tested = fake_check(
        &mut app,
        Some(zmail_setup::check::CheckFailure {
            part: CheckPart::Incoming,
            server: "mail.example.com:1993".to_owned(),
            message: "timed out while connecting to the IMAP server".to_owned(),
            refused: false,
        }),
    );

    open_work_servers(&mut app);
    retype(&mut app, zmail_setup::AccountField::ImapPort, "1993");
    retype(&mut app, zmail_setup::AccountField::Password, PASSWORD);
    submit(&mut app);
    wait_for(&mut app, "the connection test", |app| {
        app.add
            .as_ref()
            .is_some_and(|add| add.step != Step::Testing)
    });

    assert_eq!(
        tested.lock().expect("lock").len(),
        1,
        "only the incoming half"
    );
    let add = add(&app);
    assert_eq!(add.step, Step::Servers, "back to correct it");
    let error = add.error.clone().unwrap_or_default();
    assert!(error.starts_with("Nothing was changed. "), "{error}");
    assert!(
        add.errors
            .contains_key(&zmail_setup::AccountField::ImapHost)
    );
    assert_eq!(store.account_servers(work).expect("read"), before);
    assert_eq!(subjects(&store, work), mail);
    assert_eq!(
        secrets.get_account_secret(work).expect("kept").as_str(),
        "saved",
        "the password typed for the test is not kept"
    );
    screen(&mut app, 80, 24);

    // ^C leaves without saving, back to Change.
    control(&mut app, 'c');
    assert_eq!(app.screen, Screen::EditAccount);
    assert_eq!(app.status.as_deref(), Some("Server settings not changed"));
    assert_eq!(store.account_servers(work).expect("read"), before);
}

#[test]
fn a_new_server_needs_the_password_and_says_the_mail_downloads_again() {
    let store = seeded_store();
    let (mut app, secrets) = setup_app(store.clone(), environment(), true);
    let work = app.accounts[0].id;
    secrets.set_account_secret(work, "saved").expect("kept");
    let tested = fake_check(&mut app, None);

    open_work_servers(&mut app);
    retype(
        &mut app,
        zmail_setup::AccountField::ImapHost,
        "imap.elsewhere.example",
    );
    let text = screen(&mut app, 160, 48);
    assert!(text.contains(zmail_setup::servers::RESET_TITLE), "{text}");
    submit(&mut app);
    assert!(
        tested.lock().expect("lock").is_empty(),
        "nothing was tested"
    );
    assert_eq!(
        add(&app)
            .errors
            .get(&zmail_setup::AccountField::Password)
            .map(String::as_str),
        Some(zmail_setup::servers::PASSWORD_NEEDED)
    );

    keys(&mut app, PASSWORD);
    submit(&mut app);
    wait_for(&mut app, "the connection test", |app| app.add.is_none());
    assert_eq!(
        store
            .account_servers(work)
            .expect("read")
            .expect("there")
            .settings
            .endpoint,
        "imaps://imap.elsewhere.example:993"
    );
    assert!(
        subjects(&store, work).is_empty(),
        "the old server's mail is gone"
    );
    assert_eq!(
        secrets.get_account_secret(work).expect("kept").as_str(),
        PASSWORD
    );
    assert_eq!(
        app.status.as_deref(),
        Some("Server settings saved. Zmail is downloading Work's mail again from the new server.")
    );
}

#[test]
fn proton_accounts_keep_their_servers_and_say_why() {
    let store = seeded_store();
    let (_, proton) = seed_jmap_and_proton(&store);
    let (mut app, _) = setup_app(store.clone(), environment(), true);
    keys(&mut app, "sa");
    let position = app
        .accounts
        .iter()
        .position(|account| account.id == proton)
        .expect("listed");
    app.accounts_cursor = position;
    keys(&mut app, "c");
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    let text = screen(&mut app, 80, 24);
    assert!(
        text.contains("Edit server settings: not for this account"),
        "{text}"
    );
    key(&mut app, KeyCode::Enter);
    assert!(app.add.is_none());
    assert_eq!(app.screen, Screen::EditAccount);
    assert!(
        app.status.as_deref().is_some_and(
            |status| status.starts_with("Proton Mail accounts use Proton's own servers")
        ),
        "{:?}",
        app.status
    );
}

/// Leaves a send from `account_id` unconfirmed: it may have gone, and the
/// Outbox will settle it before sending again.
fn leave_a_send_unconfirmed(store: &LocalStore, account_id: i64) {
    let identity = store.list_identities(account_id).expect("identities")[0].id;
    let draft = store
        .create_draft(&zmail_core::NewDraft {
            account_id,
            identity_id: identity,
            to: vec!["kai@example.test".to_owned()],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Hello".to_owned(),
            body: String::new(),
            threading: Default::default(),
        })
        .expect("draft");
    let job_id = store.queue_draft(draft).expect("queued");
    store
        .claim_due_outbox_job(Some(account_id))
        .expect("claimed")
        .expect("due");
    store.mark_outbox_send_unconfirmed(job_id).expect("marked");
    store
        .record_outbox_retry(job_id, "timed out", Duration::from_secs(60))
        .expect("retrying");
}

#[test]
fn a_new_server_waits_for_the_outbox_to_settle_an_unconfirmed_send() {
    let store = seeded_store();
    let (mut app, secrets) = setup_app(store.clone(), environment(), true);
    let work = app.accounts[0].id;
    secrets.set_account_secret(work, "saved").expect("kept");
    leave_a_send_unconfirmed(&store, work);
    let before = store.account_servers(work).expect("read");
    let tested = fake_check(&mut app, None);

    open_work_servers(&mut app);
    retype(
        &mut app,
        zmail_setup::AccountField::ImapHost,
        "imap.elsewhere.example",
    );
    retype(&mut app, zmail_setup::AccountField::Password, PASSWORD);
    submit(&mut app);
    assert!(
        tested.lock().expect("lock").is_empty(),
        "nothing was tested"
    );
    assert_eq!(add(&app).step, Step::Servers);
    assert_eq!(
        add(&app).error.as_deref(),
        Some(zmail_setup::servers::UNSETTLED_SEND)
    );
    assert!(screen(&mut app, 80, 24).contains("may have been sent"));
    assert_eq!(store.account_servers(work).expect("read"), before);

    // A new port on the same server is fine.
    retype(
        &mut app,
        zmail_setup::AccountField::ImapHost,
        "mail.example.com",
    );
    retype(&mut app, zmail_setup::AccountField::ImapPort, "1993");
    submit(&mut app);
    wait_for(&mut app, "the connection test", |app| app.add.is_none());
    assert_eq!(
        store
            .account_servers(work)
            .expect("read")
            .expect("there")
            .settings
            .endpoint,
        "imaps://mail.example.com:1993"
    );
}

/// A refused sign-in, as the fake connection test answers it.
fn refused_sign_in(server: &str) -> zmail_setup::check::CheckFailure {
    zmail_setup::check::CheckFailure {
        part: CheckPart::Incoming,
        server: server.to_owned(),
        message: "IMAP authentication failed: [AUTHENTICATIONFAILED] Invalid credentials"
            .to_owned(),
        refused: true,
    }
}

#[test]
fn a_refused_app_password_says_what_the_provider_needs() {
    let (mut app, secrets) = empty_app();
    fake_check(&mut app, Some(refused_sign_in("imap.mail.me.com:993")));
    start_adding(&mut app);
    keys(&mut app, "jane@icloud.com");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Enter);
    assert_eq!(add(&app).step, Step::Credentials);
    keys(&mut app, "Jane Doe");
    key(&mut app, KeyCode::Tab);
    keys(&mut app, "my-apple-account-password");
    key(&mut app, KeyCode::Enter);
    if add(&app).step == Step::Servers {
        submit(&mut app);
    }
    wait_for(&mut app, "the connection test", |app| {
        app.add
            .as_ref()
            .is_some_and(|add| add.step != Step::Testing)
    });

    // Back to the password, with iCloud's help after the server's answer.
    assert_eq!(add(&app).step, Step::Credentials);
    let error = add(&app).error.clone().unwrap_or_default();
    assert!(
        error.starts_with("The incoming server refused the sign-in (imap.mail.me.com:993)"),
        "{error}"
    );
    assert!(
        error.contains("iCloud needs an app-specific password"),
        "{error}"
    );
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("iCloud needs an"), "on screen:\n{text}");
    assert!(app.store.list_accounts().expect("accounts").is_empty());
    assert!(secrets.get_account_secret(1).is_err(), "no secret kept");
}

#[test]
fn a_refused_password_on_microsofts_servers_says_to_use_oauth() {
    let (mut app, _) = empty_app();
    fake_check(&mut app, Some(refused_sign_in("outlook.office365.com:993")));
    start_adding(&mut app);
    keys(&mut app, "jane@example.test");
    {
        // Servers typed by hand: Microsoft 365's, signing in with a
        // password, which it refuses.
        let add = add_mut(&mut app);
        add.form.name = "Jane".to_owned();
        add.form.password = PASSWORD.to_owned();
        add.form.imap_host = "outlook.office365.com".to_owned();
        add.form.imap_port = "993".to_owned();
        add.form.smtp_host = "smtp.office365.com".to_owned();
        add.form.smtp_port = "587".to_owned();
        add.step = Step::Servers;
    }
    submit(&mut app);
    wait_for(&mut app, "the connection test", |app| {
        app.add
            .as_ref()
            .is_some_and(|add| add.step != Step::Testing)
    });
    let error = add(&app).error.clone().unwrap_or_default();
    assert!(
        error.contains("Microsoft 365 doesn't accept passwords") && error.contains("OAuth2"),
        "{error}"
    );
    assert!(app.store.list_accounts().expect("accounts").is_empty());
}

/// Adds a JMAP account, Fastmail, whose automatic replies are on until 31
/// October (the tests' clock reads 15 October); returns its id.
fn seed_auto_reply(store: &LocalStore) -> i64 {
    use zmail_core::{CachePolicySummary, NewAccount, NewIdentity, auto_reply::AutoReply};
    let jmap = store
        .insert_account(&NewAccount {
            display_name: "Fastmail".to_owned(),
            protocol: ProtocolKind::Jmap,
            auth: AuthKind::Password,
            endpoint: "https://api.fast.example/jmap/session".to_owned(),
            username: "me@fast.example".to_owned(),
            cache_policy: CachePolicySummary::performance_first(),
            outgoing: None,
            identities: vec![NewIdentity {
                display_name: "Me".to_owned(),
                email_address: "me@fast.example".to_owned(),
                signature: String::new(),
                is_primary: true,
            }],
        })
        .expect("stored");
    store
        .record_auto_reply(
            jmap,
            Some(&AutoReply {
                enabled: true,
                from_date: None,
                to_date: Some("2026-11-01T00:00:00Z".to_owned()),
                subject: Some("Away \x1b[2Jnow".to_owned()),
                text_body: Some("I'm away until November.\nMe".to_owned()),
                html_body: None,
            }),
        )
        .expect("kept");
    jmap
}

#[test]
fn change_shows_automatic_replies_and_their_form_checks_them() {
    let store = seeded_store();
    let jmap = seed_auto_reply(&store);
    let (mut app, _) = setup_app(store.clone(), environment(), true);
    keys(&mut app, "sa");

    // An IMAP account whose server Zmail found no ManageSieve on: why
    // there are none.
    keys(&mut app, "c");
    for _ in 0..crate::accounts::AUTO_REPLY_ROW {
        key(&mut app, KeyCode::Down);
    }
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("Automatic replies"), "{text}");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        app.status.as_deref(),
        Some("Not available for this account: its server doesn't offer automatic replies")
    );
    assert!(
        app.edit
            .as_ref()
            .is_some_and(|edit| edit.auto_reply_form.is_none())
    );
    key(&mut app, KeyCode::Esc);

    // The JMAP account: on until 31 October.
    let index = app
        .accounts
        .iter()
        .position(|account| account.id == jmap)
        .expect("listed");
    for _ in 0..index {
        key(&mut app, KeyCode::Down);
    }
    keys(&mut app, "c");
    for _ in 0..crate::accounts::AUTO_REPLY_ROW {
        key(&mut app, KeyCode::Down);
    }
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("On until 31 Oct"), "{text}");
    assert_snapshot("account-auto-reply-80x24", &draw(&mut app, 80, 24));

    // Ret opens the form, filtered for the terminal.
    key(&mut app, KeyCode::Enter);
    assert!(
        app.edit
            .as_ref()
            .is_some_and(|edit| edit.auto_reply_form.is_some())
    );
    for (width, height) in [(80, 24), (160, 48)] {
        let text = screen(&mut app, width, height);
        assert!(text.contains("AUTOMATIC REPLIES"), "{text}");
        assert!(text.contains("2026-10-31"), "{text}");
        assert!(text.contains("I'm away until November."), "{text}");
        assert_snapshot(
            &format!("auto-reply-form-{width}x{height}"),
            &draw(&mut app, width, height),
        );
    }

    // ^X with nothing changed sends nothing.
    control(&mut app, 'x');
    assert_eq!(app.status.as_deref(), Some("Nothing changed"));
    assert!(
        app.edit
            .as_ref()
            .is_some_and(|edit| edit.auto_reply_form.is_none())
    );

    // A date Zmail can't read keeps the form open, saying why.
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Tab);
    keys(&mut app, "next week");
    control(&mut app, 'x');
    assert_eq!(
        app.status.as_deref(),
        Some("First day: Enter a date like 2026-12-24, or leave it empty")
    );
    assert!(screen(&mut app, 80, 24).contains("Enter a date like"));
    assert!(
        app.edit
            .as_ref()
            .is_some_and(|edit| edit.auto_reply_form.is_some())
    );
    control(&mut app, 'c');
    assert!(
        app.edit
            .as_ref()
            .is_some_and(|edit| edit.auto_reply_form.is_none())
    );

    // Space on the switch turns them off; sending needs the sync service,
    // which tests lack, and the stored reply stays as it was.
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Char(' '));
    assert!(
        app.edit
            .as_ref()
            .and_then(|edit| edit.auto_reply_form.as_ref())
            .is_some_and(|form| !form.enabled())
    );
    control(&mut app, 'x');
    assert_eq!(
        app.status.as_deref(),
        Some("This Zmail can't reach the server right now")
    );
    assert!(
        store
            .auto_reply(jmap)
            .expect("reads")
            .is_some_and(|reply| reply.enabled)
    );

    // The Accounts list says so under the account.
    control(&mut app, 'c');
    key(&mut app, KeyCode::Esc);
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("Automatic replies on until 31 Oct"), "{text}");
}

/// A token endpoint on this machine that answers one refresh with a new
/// grant, and hands back the request it got.
fn token_endpoint() -> (String, std::thread::JoinHandle<String>) {
    use std::io::{Read as _, Write as _};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!(
        "http://127.0.0.1:{}/token",
        listener.local_addr().expect("address").port()
    );
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("the refresh");
        let mut request = [0_u8; 8192];
        let read = stream.read(&mut request).expect("read");
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n\
                  {\"access_token\":\"fresh-token\",\"refresh_token\":\"refresh-2\",\"expires_in\":3600}",
            )
            .expect("write");
        String::from_utf8_lossy(&request[..read]).into_owned()
    });
    (url, server)
}

/// A custom OAuth service's account (#648): Edit server settings is open
/// to it, asks for no password, and the test signs in through the
/// account's own OAuth service with its saved grant, then saves.
#[test]
fn server_settings_of_a_custom_oauth_account_sign_in_through_its_service() {
    let store = Arc::new(LocalStore::open_ephemeral().expect("a store"));
    let mut outgoing = zmail_core::OutgoingConfig::smtp_default("smtp.oauth.test");
    outgoing.username = Some("jane@oauth.test".to_owned());
    let work = store
        .insert_account(&zmail_core::NewAccount {
            display_name: "Custom".to_owned(),
            protocol: zmail_core::ProtocolKind::Imap,
            auth: zmail_core::AuthKind::OAuth2,
            endpoint: "imaps://imap.oauth.test:993".to_owned(),
            username: "jane@oauth.test".to_owned(),
            cache_policy: zmail_core::CachePolicySummary::performance_first(),
            outgoing: Some(outgoing),
            identities: vec![zmail_core::NewIdentity {
                display_name: "Jane".to_owned(),
                email_address: "jane@oauth.test".to_owned(),
                signature: String::new(),
                is_primary: true,
            }],
        })
        .expect("the account");
    let (url, server) = token_endpoint();
    store
        .save_account_oauth2_client(work, &url, "client-1")
        .expect("its client");
    let (mut app, secrets) = setup_app(store.clone(), environment(), true);
    secrets
        .set_account_secret_in_slot(work, zmail_security::SecretSlot::RefreshToken, "refresh-1")
        .expect("kept");
    let tested = fake_check(&mut app, None);

    open_work_servers(&mut app);
    assert!(
        !add(&app).rows().contains(&crate::accounts::Row::Field(
            zmail_setup::AccountField::Password
        )),
        "no password to ask for"
    );
    retype(
        &mut app,
        zmail_setup::AccountField::ImapHost,
        "imap.elsewhere.test",
    );
    submit(&mut app);
    wait_for(&mut app, "the connection test", |app| app.add.is_none());
    let request = server.join().expect("the token endpoint");
    assert!(request.contains("refresh_token=refresh-1"), "{request}");
    assert!(
        tested
            .lock()
            .expect("lock")
            .iter()
            .all(|(_, _, secret)| secret == "fresh-token"),
        "{:?}",
        tested.lock().expect("lock")
    );
    assert_eq!(tested.lock().expect("lock").len(), 2);
    assert_eq!(
        store
            .account_servers(work)
            .expect("read")
            .expect("there")
            .settings
            .endpoint,
        "imaps://imap.elsewhere.test:993"
    );
}
