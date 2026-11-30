//! Editing a stored account's servers: the form it fills, what it asks
//! for, which accounts can't, and saving with the keychain.

use zmail_autodiscover::Security;
use zmail_core::{
    AuthKind, CachePolicySummary, NewAccount, NewDraft, NewIdentity, OutgoingConfig, ProtocolKind,
    SubmissionSecurity,
};
use zmail_security::{InMemorySecretStore, SecretSlot, SecretStore};
use zmail_store::LocalStore;

use super::{PASSWORD_NEEDED, ServerEdit, edit_blocker, oauth_sign_in, save, sign_in_secret};
use crate::form::AccountField;

fn account(protocol: ProtocolKind, auth: AuthKind, endpoint: &str) -> NewAccount {
    let mut outgoing = OutgoingConfig::smtp_default("smtp.example.test");
    outgoing.port = Some(465);
    outgoing.security = Some(SubmissionSecurity::ImplicitTls);
    outgoing.username = Some("jane@example.test".to_owned());
    outgoing.hello_name = "laptop.example.test".to_owned();
    NewAccount {
        display_name: "Jane at work".to_owned(),
        protocol,
        auth,
        endpoint: endpoint.to_owned(),
        username: "jane@example.test".to_owned(),
        cache_policy: CachePolicySummary::performance_first(),
        outgoing: Some(match protocol {
            ProtocolKind::Imap => outgoing,
            _ => OutgoingConfig::jmap_default(),
        }),
        identities: vec![NewIdentity {
            display_name: "Jane".to_owned(),
            email_address: "jane@example.test".to_owned(),
            signature: String::new(),
            is_primary: true,
        }],
    }
}

fn imap(store: &LocalStore) -> i64 {
    store
        .insert_account(&account(
            ProtocolKind::Imap,
            AuthKind::Password,
            "imaps://imap.example.test:993",
        ))
        .expect("stored")
}

fn fields(errors: &[(AccountField, String)]) -> Vec<AccountField> {
    errors.iter().map(|(field, _)| *field).collect()
}

#[test]
fn the_form_is_filled_from_the_account_and_saves_back_unchanged() {
    let store = LocalStore::open_ephemeral().expect("store");
    let account_id = imap(&store);
    let edit = ServerEdit::open(&store, account_id).expect("editable");
    assert_eq!(edit.name, "Jane at work");
    let form = edit.form();
    assert_eq!(form.protocol, ProtocolKind::Imap);
    assert_eq!(form.imap_host, "imap.example.test");
    assert_eq!(form.imap_port, "993");
    assert_eq!(form.imap_security, Security::Tls);
    assert_eq!(form.imap_username, "jane@example.test");
    assert_eq!(form.smtp_host, "smtp.example.test");
    assert_eq!(form.smtp_port, "465");
    assert_eq!(form.smtp_security, Security::Tls);
    assert_eq!(form.smtp_username, "jane@example.test");
    assert!(form.password.is_empty(), "the saved password stays saved");

    assert!(
        edit.validate(&form).is_empty(),
        "{:?}",
        edit.validate(&form)
    );
    assert!(!edit.resets_mail(&form));
    assert!(!edit.needs_password(&form));
    let settings = edit.settings(&form).expect("settings");
    assert_eq!(settings, edit.servers.settings, "nothing changed");
    assert_eq!(settings.outgoing.hello_name, "laptop.example.test");
}

#[test]
fn a_new_port_keeps_the_saved_password_and_a_new_server_asks_for_it() {
    let store = LocalStore::open_ephemeral().expect("store");
    let edit = ServerEdit::open(&store, imap(&store)).expect("editable");

    let mut port = edit.form();
    port.imap_port = "1993".to_owned();
    port.set_smtp_security(Security::StartTls);
    assert!(edit.validate(&port).is_empty());
    assert!(!edit.resets_mail(&port));
    let settings = edit.settings(&port).expect("settings");
    assert_eq!(settings.endpoint, "imaps://imap.example.test:1993");
    assert_eq!(settings.outgoing.port, Some(587), "the usual port follows");
    assert_eq!(
        settings.outgoing.security,
        Some(SubmissionSecurity::StartTls)
    );

    let mut host = edit.form();
    host.imap_host = "imap.elsewhere.test".to_owned();
    assert!(edit.resets_mail(&host));
    let errors = edit.validate(&host);
    assert_eq!(fields(&errors), [AccountField::Password]);
    assert_eq!(errors[0].1, PASSWORD_NEEDED);
    host.password = "new-password".to_owned();
    assert!(edit.validate(&host).is_empty());

    let mut user = edit.form();
    user.imap_username = "jane.doe".to_owned();
    assert!(
        edit.resets_mail(&user),
        "another user name may be another mailbox"
    );
    assert_eq!(fields(&edit.validate(&user)), [AccountField::Password]);

    // A new outgoing server keeps the mail but would get the password.
    let mut smtp = edit.form();
    smtp.smtp_host = "smtp.elsewhere.test".to_owned();
    assert!(!edit.resets_mail(&smtp));
    assert_eq!(fields(&edit.validate(&smtp)), [AccountField::Password]);

    let mut empty = edit.form();
    empty.imap_username.clear();
    assert_eq!(fields(&edit.validate(&empty)), [AccountField::ImapUsername]);
}

#[test]
fn an_unencrypted_server_is_confirmed_again() {
    let store = LocalStore::open_ephemeral().expect("store");
    let account_id = store
        .insert_account(&account(
            ProtocolKind::Imap,
            AuthKind::Password,
            "imap://127.0.0.1:1143",
        ))
        .expect("stored");
    let edit = ServerEdit::open(&store, account_id).expect("editable");
    let mut form = edit.form();
    assert_eq!(form.imap_security, Security::None);
    assert_eq!(form.imap_port, "1143");
    assert!(!form.allow_cleartext);
    assert_eq!(
        fields(&edit.validate(&form)),
        [AccountField::AllowCleartext]
    );
    form.allow_cleartext = true;
    assert!(edit.validate(&form).is_empty());
    assert_eq!(
        edit.settings(&form).expect("settings").endpoint,
        "imap://127.0.0.1:1143"
    );
}

/// An account on STARTTLS opens with STARTTLS chosen and saves back
/// unchanged; moving an account from TLS to STARTTLS on the same server
/// keeps its mail (#225).
#[test]
fn a_starttls_account_edits_like_any_other() {
    let store = LocalStore::open_ephemeral().expect("store");
    let account_id = store
        .insert_account(&account(
            ProtocolKind::Imap,
            AuthKind::Password,
            "imap+starttls://imap.example.test:143",
        ))
        .expect("stored");
    let edit = ServerEdit::open(&store, account_id).expect("editable");
    let form = edit.form();
    assert_eq!(form.imap_host, "imap.example.test");
    assert_eq!(form.imap_port, "143");
    assert_eq!(form.imap_security, Security::StartTls);
    assert!(!form.allow_cleartext);
    assert!(
        edit.validate(&form).is_empty(),
        "no cleartext opt-in: {:?}",
        edit.validate(&form)
    );
    assert_eq!(
        edit.settings(&form).expect("settings"),
        edit.servers.settings,
        "nothing changed"
    );

    let edit = ServerEdit::open(&store, imap(&store)).expect("editable");
    let mut form = edit.form();
    form.set_imap_security(Security::StartTls);
    assert!(edit.validate(&form).is_empty());
    assert!(!edit.resets_mail(&form), "the same server keeps its mail");
    assert_eq!(
        edit.settings(&form).expect("settings").endpoint,
        "imap+starttls://imap.example.test:143"
    );
}

/// Accounts stored before STARTTLS existed open with the choices they
/// always had and save back byte for byte: `imap://` is still clear text
/// (never STARTTLS), `imaps://` and a bare `host:port` are still TLS.
#[test]
fn accounts_stored_before_starttls_keep_their_settings() {
    for (endpoint, host, port, security) in [
        (
            "imaps://imap.example.test:993",
            "imap.example.test",
            "993",
            Security::Tls,
        ),
        (
            "imaps://imap.example.test",
            "imap.example.test",
            "993",
            Security::Tls,
        ),
        (
            "imap.example.test:993",
            "imap.example.test",
            "993",
            Security::Tls,
        ),
        ("imap://127.0.0.1:143", "127.0.0.1", "143", Security::None),
        ("imap://127.0.0.1", "127.0.0.1", "143", Security::None),
    ] {
        let store = LocalStore::open_ephemeral().expect("store");
        let account_id = store
            .insert_account(&account(ProtocolKind::Imap, AuthKind::Password, endpoint))
            .expect("stored");
        let edit = ServerEdit::open(&store, account_id).expect("editable");
        assert_eq!(
            edit.servers.settings.endpoint, endpoint,
            "read back as stored"
        );
        let mut form = edit.form();
        assert_eq!(
            (
                form.imap_host.as_str(),
                form.imap_port.as_str(),
                form.imap_security
            ),
            (host, port, security),
            "{endpoint}"
        );
        form.allow_cleartext = security == Security::None;
        assert!(edit.validate(&form).is_empty(), "{endpoint}");
        assert!(!edit.resets_mail(&form), "{endpoint}");
    }
}

#[test]
fn a_jmap_account_edits_its_session_url_and_keeps_its_login() {
    let store = LocalStore::open_ephemeral().expect("store");
    let account_id = store
        .insert_account(&account(
            ProtocolKind::Jmap,
            AuthKind::Password,
            "https://jmap.example.test/.well-known/jmap",
        ))
        .expect("stored");
    let edit = ServerEdit::open(&store, account_id).expect("editable");
    let mut form = edit.form();
    assert_eq!(form.protocol, ProtocolKind::Jmap);
    assert_eq!(form.jmap_url, "https://jmap.example.test/.well-known/jmap");
    form.jmap_url = "https://jmap.example.test:8443/.well-known/jmap".to_owned();
    assert!(edit.validate(&form).is_empty());
    assert!(!edit.resets_mail(&form));
    let settings = edit.settings(&form).expect("settings");
    assert_eq!(settings.username, "jane@example.test");
    assert_eq!(settings.outgoing, edit.servers.settings.outgoing);
    form.jmap_url = "https://api.elsewhere.test/jmap/session".to_owned();
    assert!(edit.resets_mail(&form));
}

#[test]
fn proton_and_oauth_preset_accounts_keep_their_servers() {
    let store = LocalStore::open_ephemeral().expect("store");
    let proton = store
        .create_demo_account(ProtocolKind::Proton)
        .expect("Proton");
    let gmail = store
        .insert_account(&account(
            ProtocolKind::Imap,
            AuthKind::OAuth2,
            "imaps://imap.gmail.com:993",
        ))
        .expect("Gmail");
    store
        .save_account_oauth2_client(gmail, "https://oauth2.googleapis.com/token", "client")
        .expect("client");
    let custom = store
        .insert_account(&account(
            ProtocolKind::Jmap,
            AuthKind::OAuth2,
            "https://jmap.example.test/.well-known/jmap",
        ))
        .expect("custom OAuth");
    store
        .save_account_oauth2_client(custom, "https://auth.example.test/token", "client")
        .expect("client");

    let blocker = |account_id| edit_blocker(&store, account_id).unwrap_or_default();
    assert!(blocker(proton).starts_with("Proton Mail accounts use Proton's own servers"));
    assert!(
        blocker(gmail).contains("signs in to Gmail with OAuth"),
        "{}",
        blocker(gmail)
    );
    // A custom OAuth service's servers are the user's own: they can be
    // changed, signing in through that service for the test.
    assert_eq!(edit_blocker(&store, custom), None);
    assert!(ServerEdit::open(&store, proton).is_err());
    assert_eq!(edit_blocker(&store, imap(&store)), None);
}

#[test]
fn saving_keeps_a_new_password_and_a_refusal_puts_the_old_one_back() {
    let store = LocalStore::open_ephemeral().expect("store");
    let secrets = InMemorySecretStore::default();
    let account_id = imap(&store);
    secrets
        .set_account_secret(account_id, "old-password")
        .expect("kept");
    let edit = ServerEdit::open(&store, account_id).expect("editable");

    // The test signs in with the saved password unless one is typed.
    let mut form = edit.form();
    form.imap_port = "1993".to_owned();
    assert_eq!(
        sign_in_secret(&secrets, account_id, &form)
            .expect("read")
            .as_str(),
        "old-password"
    );
    let message = save(&store, &secrets, None, &edit, &form).expect("saved");
    assert_eq!(message, "Server settings saved. Jane at work is syncing.");
    assert_eq!(
        secrets
            .get_account_secret(account_id)
            .expect("kept")
            .as_str(),
        "old-password"
    );

    // A new user name, with its password.
    let edit = ServerEdit::open(&store, account_id).expect("editable");
    let mut form = edit.form();
    form.imap_username = "jane.doe".to_owned();
    form.password = "new-password".to_owned();
    assert_eq!(
        sign_in_secret(&secrets, account_id, &form)
            .expect("typed")
            .as_str(),
        "new-password"
    );
    let message = save(&store, &secrets, None, &edit, &form).expect("saved");
    assert_eq!(
        message,
        "Server settings saved. Zmail is downloading Jane at work's mail again from the new server."
    );
    assert_eq!(
        secrets
            .get_account_secret(account_id)
            .expect("kept")
            .as_str(),
        "new-password"
    );
    let stored = store
        .account_servers(account_id)
        .expect("read")
        .expect("there");
    assert_eq!(stored.settings.username, "jane.doe");
    assert_eq!(stored.settings.endpoint, "imaps://imap.example.test:1993");

    // The store refuses while a message is being sent: the password typed
    // for the change doesn't stay either.
    let identity = store.list_identities(account_id).expect("identities")[0].id;
    let draft = store
        .create_draft(&NewDraft {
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
    store.queue_draft(draft).expect("queued");
    store
        .claim_due_outbox_job(Some(account_id))
        .expect("claimed")
        .expect("due");
    assert!(edit_blocker(&store, account_id).is_some_and(|blocker| blocker.contains("being sent")));
    let edit = ServerEdit {
        servers: store
            .account_servers(account_id)
            .expect("read")
            .expect("there"),
        ..edit
    };
    let mut form = edit.form();
    form.imap_host = "imap.elsewhere.test".to_owned();
    form.password = "third-password".to_owned();
    assert!(save(&store, &secrets, None, &edit, &form).is_err());
    assert_eq!(
        secrets
            .get_account_secret(account_id)
            .expect("kept")
            .as_str(),
        "new-password",
        "the old password is back"
    );
    let stored = store
        .account_servers(account_id)
        .expect("read")
        .expect("there");
    assert_eq!(stored.settings.endpoint, "imaps://imap.example.test:1993");
}

#[test]
fn a_new_server_waits_until_the_outbox_has_settled_an_unconfirmed_send() {
    let store = LocalStore::open_ephemeral().expect("store");
    let account_id = imap(&store);
    let edit = ServerEdit::open(&store, account_id).expect("editable");
    let identity = store.list_identities(account_id).expect("identities")[0].id;
    let draft = store
        .create_draft(&NewDraft {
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
        .record_outbox_failure(job_id, "the connection dropped")
        .expect("failed");

    let mut port = edit.form();
    port.imap_port = "1993".to_owned();
    assert_eq!(
        edit.reset_blocker(&store, &port),
        None,
        "a new port is fine"
    );
    let mut host = edit.form();
    host.imap_host = "imap.elsewhere.test".to_owned();
    assert_eq!(
        edit.reset_blocker(&store, &host).as_deref(),
        Some(super::UNSETTLED_SEND)
    );
    assert_eq!(
        super::UNSETTLED_SEND,
        "A message from this account may have been sent but Zmail hasn't confirmed it yet. Try again once the Outbox has settled it."
    );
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

/// A JMAP account signing in through a custom OAuth service at
/// `token_endpoint`, with a saved grant.
fn custom_oauth(store: &LocalStore, secrets: &dyn SecretStore, token_endpoint: &str) -> i64 {
    let account_id = store
        .insert_account(&account(
            ProtocolKind::Jmap,
            AuthKind::OAuth2,
            "https://jmap.example.test/.well-known/jmap",
        ))
        .expect("custom OAuth");
    store
        .save_account_oauth2_client(account_id, token_endpoint, "client-1")
        .expect("client");
    for (slot, value) in [
        (SecretSlot::AccessToken, "stale-token"),
        (SecretSlot::RefreshToken, "refresh-1"),
        (SecretSlot::ClientSecret, "client-secret"),
    ] {
        secrets
            .set_account_secret_in_slot(account_id, slot, value)
            .expect("kept");
    }
    account_id
}

#[test]
fn a_custom_oauth_account_signs_in_through_its_service_for_the_test() {
    let store = LocalStore::open_ephemeral().expect("store");
    let secrets = InMemorySecretStore::default();
    let (url, server) = token_endpoint();
    let account_id = custom_oauth(&store, &secrets, &url);
    let edit = ServerEdit::open(&store, account_id).expect("editable");
    assert!(edit.uses_oauth());

    // No password is asked for, even for a new server: the test signs in
    // through the account's OAuth service instead.
    let mut form = edit.form();
    form.jmap_url = "https://jmap.elsewhere.test/.well-known/jmap".to_owned();
    assert!(edit.resets_mail(&form));
    assert!(!edit.needs_password(&form));
    assert_eq!(edit.validate(&form), Vec::new());

    let token = oauth_sign_in(&store, &secrets, account_id).expect("signed in");
    assert_eq!(token.as_str(), "fresh-token");
    let request = server.join().expect("the token endpoint");
    assert!(request.contains("grant_type=refresh_token"), "{request}");
    assert!(request.contains("refresh_token=refresh-1"), "{request}");
    assert!(request.contains("client_id=client-1"), "{request}");
    assert!(request.contains("client_secret=client-secret"), "{request}");
    // The renewed grant is kept at once: a service that rotates refresh
    // tokens has spent the old one.
    let slot = |slot| {
        secrets
            .get_account_secret_from_slot(account_id, slot)
            .expect("kept")
            .as_str()
            .to_owned()
    };
    assert_eq!(slot(SecretSlot::AccessToken), "fresh-token");
    assert_eq!(slot(SecretSlot::RefreshToken), "refresh-2");

    let message = save(&store, &secrets, None, &edit, &form).expect("saved");
    assert!(
        message.contains("downloading Jane at work's mail again"),
        "{message}"
    );
    let stored = store
        .account_servers(account_id)
        .expect("read")
        .expect("there");
    assert_eq!(
        stored.settings.endpoint,
        "https://jmap.elsewhere.test/.well-known/jmap"
    );
    assert_eq!(stored.auth, AuthKind::OAuth2);
    assert_eq!(
        slot(SecretSlot::RefreshToken),
        "refresh-2",
        "the grant stays"
    );
}

#[test]
fn a_custom_oauth_account_without_a_saved_grant_says_so() {
    let store = LocalStore::open_ephemeral().expect("store");
    let secrets = InMemorySecretStore::default();
    let account_id = custom_oauth(&store, &secrets, "https://auth.example.test/token");
    secrets
        .delete_account_secret_in_slot(account_id, SecretSlot::RefreshToken)
        .expect("forgotten");
    let error = oauth_sign_in(&store, &secrets, account_id).expect_err("no grant");
    let message = format!("{error:#}");
    assert!(message.contains("sign in again"), "{message}");
}
