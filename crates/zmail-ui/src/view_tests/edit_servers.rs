//! Settings → Accounts' Server Settings… (#469): the manual form on a
//! stored account, the connection test, and saving in place.

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use zmail_setup::check::CheckPart;

use super::onboarding::fake_sign_in_check;
use super::settings::settings_window;
use super::{Harness, Setup, click, open_workspace_with};
use crate::InitialView;
use crate::account_setup::{AccountField, AccountSetupView, Stage};
use crate::settings::{self, SettingsSection};

const SAVED_PASSWORD: &str = "saved-app-password";

/// The Accounts section open, the Work account's password in the
/// keychain, and the sign-in test faked.
fn open(
    cx: &mut TestAppContext,
) -> (
    Entity<crate::WorkspaceView>,
    &mut VisualTestContext,
    Harness,
    i64,
) {
    let (view, cx, harness) = open_workspace_with(
        cx,
        Setup::Mail,
        |_| InitialView::Settings(SettingsSection::Accounts),
        |_| {},
    );
    let account_id = harness.store.list_accounts().expect("accounts")[0].id;
    cx.update(|_, cx| {
        settings::SettingsHost::get(cx)
            .secrets
            .set_account_secret(account_id, SAVED_PASSWORD)
    })
    .expect("the password is kept");
    (view, cx, harness, account_id)
}

/// Clicks Server Settings… on the account's card, and returns the flow
/// it opens with a test context for its window.
fn edit_servers(
    account_id: i64,
    cx: &mut VisualTestContext,
) -> (Entity<AccountSetupView>, VisualTestContext) {
    let (_root, mut settings_cx) = settings_window(cx);
    // Tall enough for a second account's card.
    settings_cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1600.)));
    super::click_on(format!("edit-servers-{account_id}"), &mut settings_cx);
    let handle = settings_cx
        .update(|_, cx| crate::account_setup::open_window(cx))
        .expect("Server Settings… opens a window");
    let setup = handle
        .read_with(&settings_cx, |root, _| root.setup().clone())
        .expect("the window is open");
    let window_cx = VisualTestContext::from_window(handle.into(), &settings_cx);
    (setup, window_cx)
}

fn fill(
    setup: &Entity<AccountSetupView>,
    field: AccountField,
    value: &str,
    cx: &mut VisualTestContext,
) {
    setup.update(cx, |setup, cx| setup.form.set_text(field, value, cx));
    cx.run_until_parked();
}

fn secret(account_id: i64, cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| {
        settings::SettingsHost::get(cx)
            .secrets
            .get_account_secret(account_id)
            .ok()
            .map(|secret| secret.as_str().to_owned())
    })
}

fn window_open(cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| crate::account_setup::open_window(cx))
        .and_then(|handle| handle.read_with(cx, |_, _| ()).ok())
        .is_some()
}

/// The Inbox's conversations.
fn mail(harness: &Harness) -> Vec<i64> {
    harness
        .store
        .list_threads(harness.inbox_id.expect("an inbox"), 0..10)
        .expect("the threads load")
        .into_iter()
        .map(|thread| thread.id)
        .collect()
}

#[gpui::test]
fn a_new_port_is_tested_then_saved_keeping_the_account_and_its_mail(cx: &mut TestAppContext) {
    let (view, cx, harness, account_id) = open(cx);
    let mail_before = mail(&harness);
    assert_eq!(mail_before.len(), 3);
    let check = fake_sign_in_check(cx);

    let (setup, mut window_cx) = edit_servers(account_id, cx);
    setup.read_with(&window_cx, |setup, cx| {
        assert_eq!(setup.stage, Stage::Manual);
        let edit = setup
            .editing_servers()
            .expect("editing the account's servers");
        assert_eq!(edit.account_id, account_id);
        assert_eq!(
            setup.form.text(AccountField::ImapHost, cx),
            "mail.example.test"
        );
        assert_eq!(setup.form.text(AccountField::ImapPort, cx), "993");
        assert_eq!(setup.form.text(AccountField::Password, cx), "");
    });
    assert!(
        window_cx.debug_bounds("account-setup-back").is_none(),
        "nothing to go back to"
    );

    fill(&setup, AccountField::ImapPort, "1993", &mut window_cx);
    assert!(
        window_cx
            .debug_bounds("account-setup-resets-mail")
            .is_none(),
        "the same server keeps its mail"
    );
    click("account-setup-save-servers", &mut window_cx);
    window_cx.run_until_parked();

    // Both servers were tested with the new settings and the saved
    // password, before anything was saved.
    assert_eq!(check.parts(), [CheckPart::Incoming, CheckPart::Outgoing]);
    assert_eq!(
        check.servers.lock().expect("lock")[0],
        "imaps://mail.example.test:1993"
    );
    assert!(
        check
            .tested
            .lock()
            .expect("lock")
            .iter()
            .all(|(_, secret)| secret == SAVED_PASSWORD)
    );
    let servers = harness
        .store
        .account_servers(account_id)
        .expect("read")
        .expect("the account");
    assert_eq!(servers.settings.endpoint, "imaps://mail.example.test:1993");
    let accounts = harness.store.list_accounts().expect("accounts");
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].id, account_id, "the account keeps its id");
    assert_eq!(mail(&harness), mail_before, "and its mail");
    assert_eq!(secret(account_id, cx).as_deref(), Some(SAVED_PASSWORD));

    assert!(!window_open(cx), "the window closed");
    cx.run_until_parked();
    assert_eq!(
        cx.read_entity(&view, |view, _| view.status_message.clone())
            .as_deref(),
        Some("Server settings saved. Work is syncing.")
    );
}

/// The IMAP security Select offers STARTTLS (#225): picking it moves the
/// port to 143, asks for no cleartext opt-in, and saves the account as
/// `imap+starttls://` on the same server, keeping its mail.
#[gpui::test]
fn starttls_is_offered_for_imap_and_saved(cx: &mut TestAppContext) {
    let (_view, cx, harness, account_id) = open(cx);
    let mail_before = mail(&harness);
    let check = fake_sign_in_check(cx);

    let (setup, mut window_cx) = edit_servers(account_id, cx);
    let select = setup.read_with(&window_cx, |setup, _| setup.imap_security_select.clone());
    select.update(&mut window_cx, |select, cx| select.pick(1, cx));
    window_cx.run_until_parked();
    setup.read_with(&window_cx, |setup, cx| {
        assert_eq!(
            setup
                .imap_security_select
                .read(cx)
                .selected_label()
                .map(ToString::to_string)
                .as_deref(),
            Some("STARTTLS")
        );
        assert_eq!(setup.form.text(AccountField::ImapPort, cx), "143");
    });
    assert!(
        window_cx.debug_bounds("account-setup-cleartext").is_none(),
        "STARTTLS is encrypted: no opt-in"
    );
    click("account-setup-save-servers", &mut window_cx);
    window_cx.run_until_parked();

    assert_eq!(
        check.servers.lock().expect("lock")[0],
        "imap+starttls://mail.example.test:143"
    );
    let servers = harness
        .store
        .account_servers(account_id)
        .expect("read")
        .expect("the account");
    assert_eq!(
        servers.settings.endpoint,
        "imap+starttls://mail.example.test:143"
    );
    assert_eq!(
        mail(&harness),
        mail_before,
        "the same server keeps its mail"
    );
}

#[gpui::test]
fn a_failed_test_changes_nothing(cx: &mut TestAppContext) {
    let (_view, cx, harness, account_id) = open(cx);
    let mail_before = mail(&harness);
    let before = harness.store.account_servers(account_id).expect("read");
    let check = fake_sign_in_check(cx);
    check.fail(CheckPart::Incoming, false);

    let (setup, mut window_cx) = edit_servers(account_id, cx);
    fill(&setup, AccountField::ImapPort, "1993", &mut window_cx);
    fill(
        &setup,
        AccountField::Password,
        "new-password",
        &mut window_cx,
    );
    click("account-setup-save-servers", &mut window_cx);
    window_cx.run_until_parked();

    assert_eq!(check.parts(), [CheckPart::Incoming]);
    assert!(window_open(cx), "the form stays open to correct");
    assert!(
        window_cx
            .debug_bounds("account-setup-check-failed")
            .is_some()
    );
    assert!(
        window_cx
            .debug_bounds("account-setup-save-anyway")
            .is_none(),
        "no Save anyway for a stored account"
    );
    setup.read_with(&window_cx, |setup, _| {
        assert!(setup.form.errors.contains_key(&AccountField::ImapHost));
    });
    assert_eq!(
        harness.store.account_servers(account_id).expect("read"),
        before
    );
    assert_eq!(mail(&harness), mail_before);
    assert_eq!(
        secret(account_id, cx).as_deref(),
        Some(SAVED_PASSWORD),
        "the password typed for the test is not kept"
    );
}

#[gpui::test]
fn a_new_server_warns_that_the_mail_downloads_again_and_asks_for_the_password(
    cx: &mut TestAppContext,
) {
    let (_view, cx, harness, account_id) = open(cx);
    let check = fake_sign_in_check(cx);
    let (setup, mut window_cx) = edit_servers(account_id, cx);

    fill(
        &setup,
        AccountField::ImapHost,
        "imap.elsewhere.test",
        &mut window_cx,
    );
    assert!(
        window_cx
            .debug_bounds("account-setup-resets-mail")
            .is_some()
    );
    click("account-setup-save-servers", &mut window_cx);
    window_cx.run_until_parked();
    // The saved password never goes to a server it wasn't saved for.
    assert!(check.parts().is_empty(), "nothing was tested");
    setup.read_with(&window_cx, |setup, _| {
        assert_eq!(
            setup
                .form
                .errors
                .get(&AccountField::Password)
                .map(String::as_str),
            Some(zmail_setup::servers::PASSWORD_NEEDED)
        );
    });

    fill(
        &setup,
        AccountField::Password,
        "new-password",
        &mut window_cx,
    );
    click("account-setup-save-servers", &mut window_cx);
    window_cx.run_until_parked();
    assert_eq!(check.parts(), [CheckPart::Incoming, CheckPart::Outgoing]);
    let servers = harness
        .store
        .account_servers(account_id)
        .expect("read")
        .expect("the account");
    assert_eq!(servers.settings.endpoint, "imaps://imap.elsewhere.test:993");
    assert!(mail(&harness).is_empty(), "the old server's mail is gone");
    assert_eq!(secret(account_id, cx).as_deref(), Some("new-password"));
}

#[gpui::test]
fn a_new_server_waits_for_the_outbox_to_settle_an_unconfirmed_send(cx: &mut TestAppContext) {
    let (_view, cx, harness, account_id) = open(cx);
    let store = harness.store.clone();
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
        .record_outbox_retry(job_id, "timed out", std::time::Duration::from_secs(60))
        .expect("retrying");
    let before = store.account_servers(account_id).expect("read");
    let check = fake_sign_in_check(cx);

    let (setup, mut window_cx) = edit_servers(account_id, cx);
    fill(
        &setup,
        AccountField::ImapHost,
        "imap.elsewhere.test",
        &mut window_cx,
    );
    fill(
        &setup,
        AccountField::Password,
        "new-password",
        &mut window_cx,
    );
    click("account-setup-save-servers", &mut window_cx);
    window_cx.run_until_parked();

    assert!(check.parts().is_empty(), "nothing was tested");
    assert!(window_open(cx), "the form stays open");
    setup.read_with(&window_cx, |setup, _| {
        assert_eq!(
            setup.servers_blocked.as_deref(),
            Some(zmail_setup::servers::UNSETTLED_SEND)
        );
    });
    assert!(window_cx.debug_bounds("account-setup-blocked").is_some());
    assert_eq!(store.account_servers(account_id).expect("read"), before);
    assert_eq!(secret(account_id, cx).as_deref(), Some(SAVED_PASSWORD));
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

/// A custom OAuth service's account (#648): Server Settings… is open to
/// it, asks for no password, and the test signs in through the account's
/// own OAuth service with its saved grant, then saves.
#[gpui::test]
fn a_custom_oauth_account_signs_in_through_its_service_then_saves(cx: &mut TestAppContext) {
    let (url, server) = token_endpoint();
    let account_id = std::cell::Cell::new(0);
    let (_view, cx, harness) = open_workspace_with(
        cx,
        Setup::Mail,
        |_| InitialView::Settings(SettingsSection::Accounts),
        |store| {
            let mut outgoing = zmail_core::OutgoingConfig::smtp_default("smtp.oauth.test");
            outgoing.username = Some("jane@oauth.test".to_owned());
            let id = store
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
            store
                .save_account_oauth2_client(id, &url, "client-1")
                .expect("its client");
            account_id.set(id);
        },
    );
    let account_id = account_id.get();
    cx.update(|_, cx| {
        let secrets = &settings::SettingsHost::get(cx).secrets;
        secrets.set_account_secret_in_slot(
            account_id,
            zmail_security::SecretSlot::RefreshToken,
            "refresh-1",
        )
    })
    .expect("the grant is kept");
    let check = fake_sign_in_check(cx);

    let (setup, mut window_cx) = edit_servers(account_id, cx);
    setup.read_with(&window_cx, |setup, _| {
        assert!(setup.editing_servers().is_some(), "it can be edited");
        assert!(!setup.password_with_servers, "no password to ask for");
    });
    fill(
        &setup,
        AccountField::ImapHost,
        "imap.elsewhere.test",
        &mut window_cx,
    );
    click("account-setup-save-servers", &mut window_cx);
    window_cx.run_until_parked();
    let request = server.join().expect("the token endpoint");
    assert!(request.contains("refresh_token=refresh-1"), "{request}");

    // Both servers were tested with the new access token, then saved.
    assert_eq!(check.parts(), [CheckPart::Incoming, CheckPart::Outgoing]);
    assert!(
        check
            .tested
            .lock()
            .expect("lock")
            .iter()
            .all(|(_, secret)| secret == "fresh-token")
    );
    let servers = harness
        .store
        .account_servers(account_id)
        .expect("read")
        .expect("the account");
    assert_eq!(servers.settings.endpoint, "imaps://imap.elsewhere.test:993");
    assert!(!window_open(cx), "the window closed");
}
