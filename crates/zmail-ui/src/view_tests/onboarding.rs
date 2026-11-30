//! Adding an account (UI plan Phase 6): the first-run onboarding, the Add
//! Account window, autodiscovery with its ISPDB consent, the manual form
//! and the cleartext opt-in.
//!
//! Discovery runs against a fake network ([`fake_network`]), the
//! sign-in test against a fake check ([`fake_sign_in_check`]) and the
//! OAuth2 browser sign-in against a fake browser ([`fake_browser`]), so
//! nothing here leaves the machine; the stored accounts use `example.test` hosts,
//! which never resolve, for the first sync the store starts.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use futures_util::FutureExt as _;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, px, size};
use url::Url;
use zmail_auth::{OAuth2Client, TokenSet};
use zmail_autodiscover::{
    DnsLookup, Fetch, FetchResponse, MxRecord, Network, PortProbe, Security, SrvRecord,
};
use zmail_core::{AccountColor, ProtocolKind};
use zmail_security::{SecretSlot, SecretStore};
use zmail_setup::check::{CheckFailure, CheckPart};
use zmail_setup::oauth::CancelSignIn;

use super::{Harness, Setup, click, drawn, keys, open_workspace, open_workspace_on, text};
use crate::account_setup::{
    AccountField, AccountSetupServices, AccountSetupView, BrowserAuthorize, PendingSignIn,
    SignInCheck, Stage, open_window,
};
use crate::pane::Pane;
use crate::{InitialView, OnboardingStep, WorkspaceView};

const AUTOCONFIG_URL: &str = "https://autoconfig.example.test/mail/config-v1.1.xml";

/// Serves canned HTTPS responses (404 for anything else) and records what
/// was asked for.
#[derive(Default)]
struct FakeWeb {
    pages: HashMap<String, String>,
    requested: Mutex<Vec<String>>,
}

impl Fetch for FakeWeb {
    fn get(&self, url: &Url) -> Result<FetchResponse, String> {
        self.requested
            .lock()
            .map_err(|_| "poisoned".to_owned())?
            .push(url.to_string());
        let (status, body) = match self.pages.get(url.as_str()) {
            Some(body) => (200, body.clone().into_bytes()),
            None => (404, Vec::new()),
        };
        Ok(FetchResponse {
            status,
            url: url.clone(),
            body,
        })
    }
}

/// Every port is closed.
struct NoPorts;

impl PortProbe for NoPorts {
    fn reachable(&self, _: &str, _: u16) -> bool {
        false
    }
}

/// Points discovery at `web`.
fn fake_network(web: &Arc<FakeWeb>, cx: &mut VisualTestContext) {
    fake_network_with_dns(web, None, cx);
}

/// Points discovery at `web` and, when given, `dns`.
fn fake_network_with_dns(
    web: &Arc<FakeWeb>,
    dns: Option<Arc<dyn DnsLookup>>,
    cx: &mut VisualTestContext,
) {
    let network = Network {
        fetch: web.clone(),
        dns,
        probe: Arc::new(NoPorts),
    };
    cx.update(|_, cx| cx.global_mut::<AccountSetupServices>().network = network);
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

/// From the first-run onboarding to discovery's result for
/// me@example.test, with `dns` and no HTTPS answers.
fn discover_with_srv(
    dns: SrvTo,
    view: &Entity<WorkspaceView>,
    cx: &mut VisualTestContext,
) -> Entity<AccountSetupView> {
    fake_network_with_dns(&Arc::new(FakeWeb::default()), Some(Arc::new(dns)), cx);
    let setup = onboarding(view, cx);
    keys("secondary-enter", cx);
    click("account-setup-provider-other", cx);
    fill(&setup, AccountField::Email, "me@example.test", cx);
    fill(&setup, AccountField::Password, "secret", cx);
    keys("enter", cx);
    assert_eq!(stage(&setup, cx), Stage::Result);
    setup
}

/// What the fake sign-in test answers, and what it was asked.
#[derive(Default)]
pub(super) struct FakeCheck {
    /// The answer for each half: a failure for that half, else success.
    pub(super) failures: Mutex<Vec<CheckFailure>>,
    /// The halves tested, with the secret each was tested with.
    pub(super) tested: Mutex<Vec<(CheckPart, String)>>,
    /// The server each test signed in to: the incoming endpoint, or the
    /// outgoing `host:port`.
    pub(super) servers: Mutex<Vec<String>>,
}

impl FakeCheck {
    /// The halves tested so far.
    pub(super) fn parts(&self) -> Vec<CheckPart> {
        self.tested
            .lock()
            .expect("lock")
            .iter()
            .map(|(part, _)| *part)
            .collect()
    }

    /// Makes the next tests of `part` fail: the server refused the
    /// sign-in, or could not be reached.
    pub(super) fn fail(&self, part: CheckPart, refused: bool) {
        self.failures.lock().expect("lock").push(CheckFailure {
            part,
            server: "imap.example.test:993".to_owned(),
            message: if refused {
                "IMAP authentication failed: [AUTHENTICATIONFAILED] Invalid credentials".to_owned()
            } else {
                "timed out while connecting to the IMAP server".to_owned()
            },
            refused,
        });
    }

    /// Makes every test pass from now on.
    pub(super) fn pass(&self) {
        self.failures.lock().expect("lock").clear();
    }
}

/// Points the sign-in test at a fake that passes until told otherwise.
pub(super) fn fake_sign_in_check(cx: &mut VisualTestContext) -> Arc<FakeCheck> {
    let fake = Arc::new(FakeCheck::default());
    let answers = fake.clone();
    cx.update(|_, cx| {
        cx.set_global(SignInCheck(Arc::new(move |account, secret, part| {
            answers
                .tested
                .lock()
                .expect("lock")
                .push((part, secret.to_owned()));
            answers.servers.lock().expect("lock").push(match part {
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
            });
            match answers
                .failures
                .lock()
                .expect("lock")
                .iter()
                .find(|failure| failure.part == part)
            {
                Some(failure) => Err(failure.clone()),
                None => Ok(()),
            }
        })));
    });
    fake
}

/// What the fake browser sign-in answers when the test says so, and what
/// it was asked.
#[derive(Default)]
pub(super) struct FakeBrowser {
    /// The clients a sign-in started for, in order.
    started: Mutex<Vec<OAuth2Client>>,
    /// Each sign-in's cancel handle, in order.
    cancels: Mutex<Vec<CancelSignIn>>,
    /// Where the answer to the sign-in waiting now goes.
    answer: Mutex<Option<BrowserAnswer>>,
}

type BrowserAnswer = futures_channel::oneshot::Sender<Result<(OAuth2Client, TokenSet), String>>;

impl FakeBrowser {
    /// How many browser sign-ins started.
    fn started(&self) -> usize {
        self.started.lock().expect("lock").len()
    }

    /// The last sign-in's cancel handle.
    fn last_cancel(&self) -> CancelSignIn {
        self.cancels
            .lock()
            .expect("lock")
            .last()
            .cloned()
            .expect("a sign-in started")
    }

    /// The user approves access: the provider grants `access_token`.
    /// Returns whether anything was still waiting for it.
    fn approve(&self, access_token: &str, cx: &mut VisualTestContext) -> bool {
        let client = self
            .started
            .lock()
            .expect("lock")
            .last()
            .cloned()
            .expect("a sign-in started");
        let tokens = TokenSet {
            access_token: access_token.to_owned().into(),
            refresh_token: Some(format!("refresh-for-{access_token}").into()),
            expires_in: Some(3600),
        };
        self.answer_with(Ok((client, tokens)), cx)
    }

    /// The sign-in fails (denied, timed out, closed).
    fn fail(&self, error: &str, cx: &mut VisualTestContext) -> bool {
        self.answer_with(Err(error.to_owned()), cx)
    }

    fn answer_with(
        &self,
        answer: Result<(OAuth2Client, TokenSet), String>,
        cx: &mut VisualTestContext,
    ) -> bool {
        let sender = self.answer.lock().expect("lock").take();
        let delivered = sender.is_some_and(|sender| sender.send(answer).is_ok());
        cx.run_until_parked();
        delivered
    }
}

/// Puts a fake browser sign-in in place of the real one: it waits until
/// the test approves or fails it.
fn fake_browser(cx: &mut VisualTestContext) -> Arc<FakeBrowser> {
    let fake = Arc::new(FakeBrowser::default());
    let browser = fake.clone();
    cx.update(|_, cx| {
        cx.set_global(BrowserAuthorize(Arc::new(move |client| {
            let cancel = CancelSignIn::default();
            let (sender, receiver) = futures_channel::oneshot::channel();
            browser.started.lock().expect("lock").push(client);
            browser.cancels.lock().expect("lock").push(cancel.clone());
            *browser.answer.lock().expect("lock") = Some(sender);
            PendingSignIn {
                url: "https://login.example.test/authorize?client_id=test".to_owned(),
                cancel,
                finished: receiver
                    .map(|answer| answer.unwrap_or_else(|_| Err("never answered".to_owned())))
                    .boxed(),
            }
        })));
    });
    fake
}

/// The keychain the flow stores secrets in.
fn secrets(cx: &mut VisualTestContext) -> Arc<dyn SecretStore> {
    cx.update(|_, cx| cx.global::<AccountSetupServices>().secrets.clone())
}

/// Whether the keychain holds no secret for the first few account ids,
/// in any slot: nothing was stored.
fn keychain_is_empty(cx: &mut VisualTestContext) -> bool {
    let secrets = secrets(cx);
    (1..=4).all(|account_id| {
        SecretSlot::ALL.into_iter().all(|slot| {
            secrets
                .get_account_secret_from_slot(account_id, slot)
                .is_err()
        })
    })
}

/// Microsoft 365's sign-in step, filled in with an OAuth client, in a
/// window tall enough for the banners.
fn microsoft_filled(
    view: &Entity<WorkspaceView>,
    cx: &mut VisualTestContext,
) -> Entity<AccountSetupView> {
    cx.simulate_resize(size(px(1200.), px(1600.)));
    let setup = onboarding(view, cx);
    keys("secondary-enter", cx);
    click("account-setup-provider-microsoft365", cx);
    fill(&setup, AccountField::Email, "me@example.test", cx);
    fill(
        &setup,
        AccountField::OauthClientId,
        "00000000-0000-4000-8000-000000000001",
        cx,
    );
    setup
}

/// An autoconfig file for example.test.
fn autoconfig() -> String {
    r#"<?xml version="1.0"?>
<clientConfig version="1.1"><emailProvider id="example.test">
  <incomingServer type="imap"><hostname>imap.example.test</hostname><port>993</port>
    <socketType>SSL</socketType><authentication>password-cleartext</authentication>
    <username>%EMAILADDRESS%</username></incomingServer>
  <outgoingServer type="smtp"><hostname>smtp.example.test</hostname><port>465</port>
    <socketType>SSL</socketType><authentication>password-cleartext</authentication>
    <username>%EMAILADDRESS%</username></outgoingServer>
</emailProvider></clientConfig>"#
        .to_owned()
}

/// The main window's first-run onboarding.
fn onboarding(
    view: &Entity<WorkspaceView>,
    cx: &mut VisualTestContext,
) -> Entity<AccountSetupView> {
    cx.read_entity(view, |view, _| {
        view.onboarding
            .as_ref()
            .map(|(onboarding, _)| onboarding.clone())
            .expect("the onboarding shows")
    })
}

fn stage(setup: &Entity<AccountSetupView>, cx: &mut VisualTestContext) -> Stage {
    cx.read_entity(setup, |setup, _| setup.stage)
}

/// Types into one of the flow's fields.
fn fill(
    setup: &Entity<AccountSetupView>,
    field: AccountField,
    value: &str,
    cx: &mut VisualTestContext,
) {
    let input = cx.read_entity(setup, |setup, _| setup.form.input(field).clone());
    cx.update(|_, cx| input.update(cx, |input, cx| input.set_text(value, cx)));
    cx.run_until_parked();
}

fn errors(setup: &Entity<AccountSetupView>, cx: &mut VisualTestContext) -> Vec<AccountField> {
    cx.read_entity(setup, |setup, _| {
        setup.form.errors.keys().copied().collect()
    })
}

/// The only account in the store.
fn only_account(harness: &Harness) -> zmail_core::AccountSummary {
    let mut accounts = harness.store.list_accounts().expect("accounts load");
    assert_eq!(accounts.len(), 1, "one account was added");
    accounts.remove(0)
}

/// The open Add Account window's flow and a context for it.
fn add_account_window(cx: &mut VisualTestContext) -> (Entity<AccountSetupView>, VisualTestContext) {
    let handle = cx
        .update(|_, cx| open_window(cx))
        .expect("the Add Account window is open");
    let setup = handle
        .read_with(cx, |root, _| root.setup().clone())
        .expect("the window is open");
    (setup, VisualTestContext::from_window(handle.into(), cx))
}

/// Whether the Add Account window is open.
fn add_account_window_open(cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| open_window(cx).is_some_and(|handle| handle.read_with(cx, |_, _| ()).is_ok()))
}

#[gpui::test]
fn first_launch_shows_the_onboarding_instead_of_the_panes(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_workspace(cx, Setup::NoAccount);
    let setup = onboarding(&view, cx);
    assert_eq!(stage(&setup, cx), Stage::Welcome);
    assert!(drawn("account-setup-get-started".into(), cx));
    assert!(!drawn("sidebar-scrim".into(), cx));

    // Secondary+Enter gets started; there is nothing to go back to from
    // Welcome, and Escape does not close the first-run flow.
    keys("escape", cx);
    assert_eq!(stage(&setup, cx), Stage::Welcome);
    keys("secondary-enter", cx);
    assert_eq!(stage(&setup, cx), Stage::Provider);

    // Add Account (from the menu) goes to the onboarding rather than a
    // second flow in a window.
    keys("secondary-shift-a", cx);
    assert!(!add_account_window_open(cx));

    // Google's sign-in step says it needs an app password.
    click("account-setup-provider-google", cx);
    assert_eq!(stage(&setup, cx), Stage::Credentials);
    assert!(drawn("account-setup-app-password".into(), cx));
    assert!(!drawn("account-setup-oauth-only".into(), cx));

    // Continuing with nothing filled in reports the fields, with the first
    // one focused, and typing clears its error.
    click("account-setup-continue", cx);
    assert_eq!(
        errors(&setup, cx),
        [AccountField::Email, AccountField::Password]
    );
    cx.simulate_input("me@example.test");
    let email = cx.read_entity(&setup, |setup, _| {
        setup.form.input(AccountField::Email).clone()
    });
    assert_eq!(text(&email, cx), "me@example.test");
    assert_eq!(errors(&setup, cx), [AccountField::Password]);

    // Back returns to the provider step.
    click("account-setup-back", cx);
    assert_eq!(stage(&setup, cx), Stage::Provider);
}

#[gpui::test]
fn microsoft_365_starts_on_oauth_under_advanced(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_workspace(cx, Setup::NoAccount);
    let setup = onboarding(&view, cx);
    keys("secondary-enter", cx);
    click("account-setup-provider-microsoft365", cx);
    assert!(drawn("account-setup-oauth-only".into(), cx));
    cx.read_entity(&setup, |setup, _| {
        assert!(setup.form.use_oauth);
        assert!(setup.advanced_open, "the client fields show");
    });

    // The client ID is required; no password is asked for.
    fill(&setup, AccountField::Email, "me@example.test", cx);
    click("account-setup-continue", cx);
    assert_eq!(errors(&setup, cx), [AccountField::OauthClientId]);
    assert_eq!(stage(&setup, cx), Stage::Credentials);
}

#[gpui::test]
fn google_oauth_needs_the_client_secret_and_microsoft_does_not(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_workspace(cx, Setup::NoAccount);
    let setup = onboarding(&view, cx);
    let secret_label = |setup: &Entity<AccountSetupView>, cx: &mut VisualTestContext| {
        cx.read_entity(setup, |setup, _| {
            setup.form.label(AccountField::OauthClientSecret)
        })
    };
    keys("secondary-enter", cx);

    // Google: OAuth under Advanced asks for the ID and the secret.
    click("account-setup-provider-google", cx);
    cx.update(|_, cx| {
        setup.update(cx, |setup, cx| {
            setup.toggle_advanced(cx);
            setup.set_use_oauth(true, cx);
        })
    });
    cx.run_until_parked();
    assert_eq!(secret_label(&setup, cx), "OAuth client secret");
    fill(&setup, AccountField::Email, "me@example.test", cx);
    fill(
        &setup,
        AccountField::OauthClientId,
        "1234-abc.apps.googleusercontent.com",
        cx,
    );
    click("account-setup-continue", cx);
    assert_eq!(errors(&setup, cx), [AccountField::OauthClientSecret]);

    // Microsoft 365's public clients have no secret.
    click("account-setup-back", cx);
    click("account-setup-provider-microsoft365", cx);
    assert_eq!(secret_label(&setup, cx), "OAuth client secret (optional)");
    fill(&setup, AccountField::OauthClientSecret, "", cx);
    let values = cx.read_entity(&setup, |setup, cx| setup.form.values(cx));
    assert!(
        crate::account_setup::validate_account_form(
            &values,
            crate::account_setup::Check::Credentials
        )
        .is_empty(),
        "an empty secret is fine for Microsoft 365"
    );
}

#[gpui::test]
fn gmail_offers_a_guide_to_an_oauth_client_of_your_own(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let setup = onboarding(&view, cx);
    keys("secondary-enter", cx);
    click("account-setup-provider-google", cx);

    // App passwords stay the default: the banner links to creating one,
    // and the password field shows.
    assert!(drawn("account-setup-app-password".into(), cx));
    assert!(drawn("account-setup-app-password-create".into(), cx));
    cx.read_entity(&setup, |setup, _| assert!(!setup.form.use_oauth));

    // The guide is the alternative.
    fill(&setup, AccountField::Email, "me@example.test", cx);
    click("account-setup-google-guide", cx);
    assert_eq!(stage(&setup, cx), Stage::GoogleGuide);
    cx.read_entity(&setup, |setup, _| assert!(setup.form.use_oauth));
    for step in ["project", "branding", "audience", "scopes", "client"] {
        assert!(
            drawn(format!("account-setup-google-step-{step}-open"), cx),
            "step {step} links to the console"
        );
    }
    assert!(drawn("account-setup-google-step-paste".into(), cx));
    assert!(drawn("account-setup-google-testing".into(), cx));
    assert!(drawn("account-setup-google-guide-docs".into(), cx));

    // Copy scope puts the one scope on the clipboard.
    click("account-setup-google-copy-scope", cx);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("https://mail.google.com/")
    );

    // A client pasted the wrong way round is caught before the browser
    // opens, and nothing is stored.
    fill(&setup, AccountField::OauthClientId, "GOCSPX-not-the-id", cx);
    fill(
        &setup,
        AccountField::OauthClientSecret,
        "42-abc.apps.googleusercontent.com",
        cx,
    );
    click("account-setup-continue", cx);
    assert_eq!(stage(&setup, cx), Stage::GoogleGuide);
    assert_eq!(
        errors(&setup, cx),
        [AccountField::OauthClientId, AccountField::OauthClientSecret]
    );
    assert!(harness.store.list_accounts().expect("accounts").is_empty());

    // Back returns to the app password.
    click("account-setup-back", cx);
    assert_eq!(stage(&setup, cx), Stage::Credentials);
    cx.read_entity(&setup, |setup, _| {
        assert!(!setup.form.use_oauth);
        assert!(setup.form.errors.is_empty());
    });
}

#[gpui::test]
fn discovery_asks_before_ispdb_and_falls_back_to_the_manual_form(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let web = Arc::new(FakeWeb::default());
    fake_network(&web, cx);
    fake_sign_in_check(cx);
    let setup = onboarding(&view, cx);
    keys("secondary-enter", cx);
    click("account-setup-provider-other", cx);
    fill(&setup, AccountField::Name, "Me", cx);
    fill(&setup, AccountField::Email, "me@example.test", cx);
    fill(&setup, AccountField::Password, "secret", cx);
    click("account-setup-continue", cx);

    // The domain's own files came up empty: ask before contacting Mozilla.
    assert_eq!(stage(&setup, cx), Stage::Consent);
    assert!(
        !web.requested
            .lock()
            .expect("lock")
            .iter()
            .any(|url| url.contains("thunderbird.net")),
        "nothing was sent to Mozilla before consent"
    );
    click("account-setup-consent-no", cx);

    // Nothing else answers: the manual form, pre-filled with the usual
    // names and TLS.
    assert_eq!(stage(&setup, cx), Stage::Manual);
    assert!(drawn("account-setup-not-found".into(), cx));
    let values = cx.read_entity(&setup, |setup, cx| setup.form.values(cx));
    assert_eq!(values.imap_host, "imap.example.test");
    assert_eq!(values.smtp_host, "smtp.example.test");
    assert_eq!(
        (values.imap_security, values.smtp_security),
        (Security::Tls, Security::Tls)
    );
    assert!(
        !web.requested
            .lock()
            .expect("lock")
            .iter()
            .any(|url| url.contains("thunderbird.net")),
        "declining kept the domain from Mozilla"
    );

    // An unencrypted SMTP server needs the explicit opt-in.
    cx.update(|_, cx| {
        setup.update(cx, |setup, cx| {
            setup.form.set_smtp_security(Security::None, cx);
            cx.notify();
        });
    });
    // Tall enough for the whole form, so clicks land on what they aim at.
    cx.simulate_resize(size(px(1200.), px(1600.)));
    cx.run_until_parked();
    assert!(drawn("account-setup-cleartext".into(), cx));
    let values = cx.read_entity(&setup, |setup, cx| setup.form.values(cx));
    assert_eq!(
        values.smtp_port, "587",
        "the port followed the security choice"
    );
    click("account-setup-add", cx);
    assert_eq!(errors(&setup, cx), [AccountField::AllowCleartext]);
    assert!(harness.store.list_accounts().expect("accounts").is_empty());

    click("account-setup-allow-cleartext", cx);
    click("account-setup-add", cx);
    assert_eq!(stage(&setup, cx), Stage::Colour);
    let account = only_account(&harness);
    assert_eq!(account.endpoint, "imaps://imap.example.test:993");
    assert_eq!(account.display_name, "me@example.test");
}

#[gpui::test]
fn discovered_settings_are_shown_with_their_source_then_stored(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let web = Arc::new(FakeWeb {
        pages: HashMap::from([(AUTOCONFIG_URL.to_owned(), autoconfig())]),
        ..FakeWeb::default()
    });
    fake_network(&web, cx);
    let check = fake_sign_in_check(cx);
    let setup = onboarding(&view, cx);
    keys("secondary-enter", cx);
    click("account-setup-provider-other", cx);
    fill(&setup, AccountField::Email, "me@example.test", cx);
    fill(&setup, AccountField::Password, "secret", cx);
    // Enter in a field continues.
    keys("enter", cx);

    assert_eq!(stage(&setup, cx), Stage::Result);
    assert_eq!(
        web.requested.lock().expect("lock").as_slice(),
        [AUTOCONFIG_URL],
        "discovery stopped at the domain's own file"
    );
    assert!(
        !drawn("account-setup-outside-domain".into(), cx),
        "the domain's own file needs no confirming"
    );
    click("account-setup-add", cx);
    // The sign-in was tested on both servers, with the password, before
    // the account was stored.
    assert_eq!(
        check.tested.lock().expect("lock").as_slice(),
        [
            (CheckPart::Incoming, "secret".to_owned()),
            (CheckPart::Outgoing, "secret".to_owned())
        ]
    );
    assert_eq!(stage(&setup, cx), Stage::Colour);
    let account = only_account(&harness);
    assert_eq!(account.protocol, ProtocolKind::Imap);
    assert_eq!(account.endpoint, "imaps://imap.example.test:993");

    // The colour step stores a choice other than the derived colour, and
    // the main window shows the account behind the onboarding.
    click("account-setup-colour-violet", cx);
    click("account-setup-continue", cx);
    assert_eq!(stage(&setup, cx), Stage::Syncing);
    assert_eq!(only_account(&harness).color(), AccountColor::Violet);
    assert_eq!(
        cx.read_entity(&view, |view, _| view.selected_account_id),
        Some(account.id)
    );

    // Done ends the onboarding: the panes come back with the list focused.
    click("account-setup-done", cx);
    assert!(cx.read_entity(&view, |view, _| view.onboarding.is_none()));
    assert_eq!(super::focused_pane(&view, cx), Some(Pane::MessageList));
}

#[gpui::test]
fn servers_dns_points_outside_the_domain_are_used_only_once_confirmed(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let check = fake_sign_in_check(cx);
    let setup = discover_with_srv(SrvTo("mail.provider.test"), &view, cx);
    assert!(
        drawn("account-setup-outside-domain".into(), cx),
        "the question about the servers shows"
    );

    // Add account, by click or by Secondary+Enter, does nothing yet: no
    // sign-in is tested and nothing is stored.
    click("account-setup-add", cx);
    keys("secondary-enter", cx);
    assert_eq!(stage(&setup, cx), Stage::Result);
    assert!(check.parts().is_empty(), "nothing was signed in to");
    assert!(
        harness
            .store
            .list_accounts()
            .expect("accounts load")
            .is_empty()
    );
    // Editing the settings by hand stays available.
    assert!(drawn("account-setup-edit".into(), cx));

    // Once confirmed, Add account tests the sign-in and stores the account.
    click("account-setup-use-servers", cx);
    click("account-setup-add", cx);
    assert_eq!(check.parts(), [CheckPart::Incoming, CheckPart::Outgoing]);
    assert_eq!(stage(&setup, cx), Stage::Colour);
    assert_eq!(
        only_account(&harness).endpoint,
        "imaps://mail.provider.test:993"
    );
}

/// Edit settings takes the servers into the form, and the question with
/// them: Add account waits for it there too, until the servers from DNS
/// are confirmed or typed over.
#[gpui::test]
fn edit_settings_still_asks_about_servers_outside_the_domain(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let check = fake_sign_in_check(cx);
    let setup = discover_with_srv(SrvTo("mail.provider.test"), &view, cx);
    click("account-setup-edit", cx);
    assert_eq!(stage(&setup, cx), Stage::Manual);
    assert!(
        drawn("account-setup-outside-domain".into(), cx),
        "the question follows the servers into the form"
    );
    click("account-setup-add", cx);
    keys("secondary-enter", cx);
    assert_eq!(stage(&setup, cx), Stage::Manual);
    assert!(check.parts().is_empty(), "nothing was signed in to");
    assert!(harness.store.list_accounts().expect("accounts").is_empty());

    // The incoming server typed over: the outgoing one is still DNS's.
    fill(&setup, AccountField::ImapHost, "imap.example.test", cx);
    assert!(drawn("account-setup-outside-domain".into(), cx));
    // Both typed over: nothing left to ask, and Add account goes on.
    fill(&setup, AccountField::SmtpHost, "smtp.example.test", cx);
    assert!(!drawn("account-setup-outside-domain".into(), cx));
    click("account-setup-add", cx);
    assert_eq!(check.parts(), [CheckPart::Incoming, CheckPart::Outgoing]);
    assert_eq!(
        only_account(&harness).endpoint,
        "imaps://imap.example.test:993"
    );
}

/// Use these servers in the form, after Edit settings, as on the result
/// step.
#[gpui::test]
fn servers_outside_the_domain_can_be_confirmed_in_the_form(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let check = fake_sign_in_check(cx);
    let setup = discover_with_srv(SrvTo("mail.provider.test"), &view, cx);
    click("account-setup-edit", cx);
    fill(&setup, AccountField::ImapPort, "1993", cx);
    click("account-setup-add", cx);
    assert!(check.parts().is_empty(), "nothing was signed in to");
    click("account-setup-use-servers", cx);
    click("account-setup-add", cx);
    assert_eq!(check.parts(), [CheckPart::Incoming, CheckPart::Outgoing]);
    assert_eq!(
        only_account(&harness).endpoint,
        "imaps://mail.provider.test:1993"
    );
}

#[gpui::test]
fn servers_dns_points_inside_the_domain_need_no_confirming(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let check = fake_sign_in_check(cx);
    let setup = discover_with_srv(SrvTo("mail.example.test"), &view, cx);
    assert!(!drawn("account-setup-outside-domain".into(), cx));
    assert!(!drawn("account-setup-use-servers".into(), cx));
    click("account-setup-add", cx);
    assert_eq!(check.parts(), [CheckPart::Incoming, CheckPart::Outgoing]);
    assert_eq!(stage(&setup, cx), Stage::Colour);
    assert_eq!(
        only_account(&harness).endpoint,
        "imaps://mail.example.test:993"
    );
}

#[gpui::test]
fn a_refused_sign_in_marks_the_password_and_stores_nothing(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let check = fake_sign_in_check(cx);
    check.fail(CheckPart::Incoming, true);
    let setup = onboarding(&view, cx);
    keys("secondary-enter", cx);
    click("account-setup-provider-icloud", cx);
    fill(&setup, AccountField::Email, "me@example.test", cx);
    fill(&setup, AccountField::Password, "wrong", cx);
    click("account-setup-continue", cx);

    // The preset's servers were tried: the incoming one refused, so the
    // outgoing one was not tried, and the password says why where it was
    // typed. Nothing is stored, and the form stays editable.
    assert_eq!(check.parts(), [CheckPart::Incoming]);
    assert_eq!(stage(&setup, cx), Stage::Credentials);
    assert_eq!(errors(&setup, cx), [AccountField::Password]);
    let error = cx.read_entity(&setup, |setup, _| {
        setup.form.errors[&AccountField::Password].clone()
    });
    assert!(
        error.starts_with("The incoming server refused the sign-in (imap.example.test:993)"),
        "{error}"
    );
    assert!(drawn("account-setup-check-failed".into(), cx));
    assert!(drawn("account-setup-save-anyway".into(), cx));
    assert!(harness.store.list_accounts().expect("accounts").is_empty());

    // The right password passes the test and stores the account.
    check.pass();
    // The password field has the focus: typing replaces the wrong one
    // and clears its error.
    keys("secondary-a", cx);
    cx.simulate_input("right");
    assert!(errors(&setup, cx).is_empty(), "typing clears the error");
    click("account-setup-continue", cx);
    assert_eq!(stage(&setup, cx), Stage::Colour);
    assert_eq!(
        check.tested.lock().expect("lock").last(),
        Some(&(CheckPart::Outgoing, "right".to_owned()))
    );
    assert_eq!(only_account(&harness).username, "me@example.test");
}

#[gpui::test]
fn a_server_that_cannot_be_reached_can_be_saved_anyway(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let web = Arc::new(FakeWeb {
        pages: HashMap::from([(AUTOCONFIG_URL.to_owned(), autoconfig())]),
        ..FakeWeb::default()
    });
    fake_network(&web, cx);
    let check = fake_sign_in_check(cx);
    check.fail(CheckPart::Incoming, false);
    let setup = onboarding(&view, cx);
    keys("secondary-enter", cx);
    click("account-setup-provider-other", cx);
    fill(&setup, AccountField::Email, "me@example.test", cx);
    fill(&setup, AccountField::Password, "secret", cx);
    click("account-setup-continue", cx);
    assert_eq!(stage(&setup, cx), Stage::Result);
    click("account-setup-add", cx);

    // A connection failure is fixed in the server settings: the manual
    // form, with the incoming host marked.
    assert_eq!(stage(&setup, cx), Stage::Manual);
    assert_eq!(errors(&setup, cx), [AccountField::ImapHost]);
    assert!(harness.store.list_accounts().expect("accounts").is_empty());

    // Offline, Save anyway stores the account untested.
    cx.simulate_resize(size(px(1200.), px(1600.)));
    cx.run_until_parked();
    let tested = check.parts().len();
    click("account-setup-save-anyway", cx);
    assert_eq!(check.parts().len(), tested, "nothing more was tested");
    assert_eq!(stage(&setup, cx), Stage::Colour);
    assert_eq!(
        only_account(&harness).endpoint,
        "imaps://imap.example.test:993"
    );
}

#[gpui::test]
fn a_password_refused_on_the_server_step_is_fixed_there(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let web = Arc::new(FakeWeb {
        pages: HashMap::from([(AUTOCONFIG_URL.to_owned(), autoconfig())]),
        ..FakeWeb::default()
    });
    fake_network(&web, cx);
    let check = fake_sign_in_check(cx);
    check.fail(CheckPart::Outgoing, true);
    let setup = onboarding(&view, cx);
    keys("secondary-enter", cx);
    click("account-setup-provider-other", cx);
    fill(&setup, AccountField::Email, "me@example.test", cx);
    fill(&setup, AccountField::Password, "secret", cx);
    click("account-setup-continue", cx);
    click("account-setup-add", cx);

    // The outgoing server refused: the result step stays, and shows the
    // password to correct, without discovering again.
    assert_eq!(check.parts(), [CheckPart::Incoming, CheckPart::Outgoing]);
    assert_eq!(stage(&setup, cx), Stage::Result);
    assert_eq!(errors(&setup, cx), [AccountField::Password]);
    assert!(harness.store.list_accounts().expect("accounts").is_empty());
    check.pass();
    fill(&setup, AccountField::Password, "smtp-secret", cx);
    click("account-setup-add", cx);
    assert_eq!(stage(&setup, cx), Stage::Colour);
    assert_eq!(web.requested.lock().expect("lock").len(), 1);
    only_account(&harness);
}

#[gpui::test]
fn add_account_opens_a_window_that_escape_closes(cx: &mut TestAppContext) {
    let (_view, cx, _harness) = open_workspace(cx, Setup::Mail);
    keys("secondary-shift-a", cx);
    let (setup, mut window_cx) = add_account_window(cx);
    assert_eq!(stage(&setup, &mut window_cx), Stage::Provider);

    // Escape on the first step cancels.
    window_cx.simulate_keystrokes("escape");
    window_cx.run_until_parked();
    assert!(!add_account_window_open(cx));
}

#[gpui::test]
fn the_window_can_open_on_the_add_account_window(cx: &mut TestAppContext) {
    let (_view, cx, _harness) = open_workspace_on(cx, Setup::Mail, |_| InitialView::AddAccount);
    cx.run_until_parked();
    let (setup, mut window_cx) = add_account_window(cx);
    assert_eq!(stage(&setup, &mut window_cx), Stage::Provider);
}

#[gpui::test]
fn every_onboarding_fixture_step_renders(cx: &mut TestAppContext) {
    for step in [
        OnboardingStep::Welcome,
        OnboardingStep::Provider,
        OnboardingStep::Credentials,
        OnboardingStep::GoogleGuide,
        OnboardingStep::GoogleGuideInvalid,
        OnboardingStep::Discovering,
        OnboardingStep::Consent,
        OnboardingStep::Result,
        OnboardingStep::ResultOutsideDomain,
        OnboardingStep::Manual,
        OnboardingStep::ManualCleartext,
        OnboardingStep::SignInRefused,
        OnboardingStep::BrowserSignIn,
        OnboardingStep::Colour,
        OnboardingStep::Syncing,
        OnboardingStep::EditServers,
    ] {
        let mut app = cx.new_app();
        let (view, window_cx, _harness) = open_workspace_on(&mut app, Setup::Mail, move |_| {
            InitialView::Onboarding(step)
        });
        let setup = onboarding(&view, window_cx);
        let expected = match step {
            OnboardingStep::Welcome => Stage::Welcome,
            OnboardingStep::Provider => Stage::Provider,
            OnboardingStep::Credentials => Stage::Credentials,
            OnboardingStep::GoogleGuide | OnboardingStep::GoogleGuideInvalid => Stage::GoogleGuide,
            OnboardingStep::Discovering => Stage::Discovering,
            OnboardingStep::Consent => Stage::Consent,
            OnboardingStep::Result | OnboardingStep::ResultOutsideDomain => Stage::Result,
            OnboardingStep::Manual | OnboardingStep::ManualCleartext => Stage::Manual,
            OnboardingStep::SignInRefused | OnboardingStep::BrowserSignIn => Stage::Credentials,
            OnboardingStep::Colour => Stage::Colour,
            OnboardingStep::Syncing => Stage::Syncing,
            OnboardingStep::EditServers => Stage::Manual,
        };
        assert_eq!(stage(&setup, window_cx), expected, "{step:?}");
        if step == OnboardingStep::ManualCleartext {
            assert!(drawn("account-setup-cleartext".into(), window_cx));
        }
        if step == OnboardingStep::EditServers {
            assert!(window_cx.read_entity(&setup, |setup, _| setup.editing_servers().is_some()));
            assert!(drawn("account-setup-resets-mail".into(), window_cx));
            assert!(drawn("account-setup-save-servers".into(), window_cx));
        }
        // Only servers outside the mail domain ask before Add account.
        let outside = step == OnboardingStep::ResultOutsideDomain;
        assert_eq!(
            drawn("account-setup-outside-domain".into(), window_cx),
            outside,
            "{step:?}"
        );
        if outside {
            assert!(window_cx.read_entity(&setup, |setup, cx| setup.awaiting_confirmation(cx)));
        }
        if step == OnboardingStep::SignInRefused {
            assert_eq!(errors(&setup, window_cx), [AccountField::Password]);
            assert!(drawn("account-setup-save-anyway".into(), window_cx));
            assert!(
                window_cx
                    .read_entity(&setup, |setup, _| setup.check_help)
                    .is_some_and(|help| help.starts_with("Google needs an app password"))
            );
        }
        assert_eq!(
            drawn("account-setup-browser-wait".into(), window_cx),
            step == OnboardingStep::BrowserSignIn,
            "{step:?}"
        );
        if step == OnboardingStep::GoogleGuideInvalid {
            assert_eq!(
                errors(&setup, window_cx),
                [AccountField::OauthClientId, AccountField::OauthClientSecret]
            );
        }
    }
}

#[gpui::test]
fn a_provider_preset_fills_the_server_fields(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_workspace(cx, Setup::NoAccount);
    let setup = onboarding(&view, cx);
    let email = zmail_autodiscover::EmailAddress::parse("me@example.test").expect("address");
    cx.update(|_, cx| {
        setup.update(cx, |setup, cx| {
            let settings = zmail_autodiscover::Provider::ICloud.settings(&email);
            setup.form.apply_settings(&settings, cx);
        });
    });
    let values = cx.read_entity(&setup, |setup, cx| setup.form.values(cx));
    assert_eq!(values.protocol, ProtocolKind::Imap);
    assert_eq!(
        (values.imap_host.as_str(), values.imap_port.as_str()),
        ("imap.mail.me.com", "993")
    );
    assert_eq!(
        (
            values.smtp_host.as_str(),
            values.smtp_port.as_str(),
            values.smtp_security
        ),
        ("smtp.mail.me.com", "587", Security::StartTls)
    );
    assert_eq!(values.imap_username, "me@example.test");
}

/// Release builds have no Proton provider until the local store is
/// encrypted at rest (#139).
#[cfg(not(feature = "proton"))]
#[gpui::test]
fn the_proton_provider_is_absent_without_the_feature(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_workspace(cx, Setup::NoAccount);
    let setup = onboarding(&view, cx);
    keys("secondary-enter", cx);
    assert_eq!(stage(&setup, cx), Stage::Provider);
    assert!(drawn("account-setup-provider-google".into(), cx));
    assert!(!drawn("account-setup-provider-proton".into(), cx));
}

#[cfg(feature = "proton")]
#[gpui::test]
fn proton_sign_in_shows_the_risk_note_and_checks_its_fields(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let setup = onboarding(&view, cx);
    keys("secondary-enter", cx);
    click("account-setup-provider-proton", cx);
    assert_eq!(stage(&setup, cx), Stage::ProtonSignIn);
    assert!(drawn("account-setup-proton-risk".into(), cx));

    // Both fields are required.
    click("account-setup-proton-sign-in", cx);
    assert_eq!(
        errors(&setup, cx),
        [AccountField::Email, AccountField::Password]
    );

    // This harness has no Proton connection configured, so signing in
    // fails with a message and stays on the step, storing nothing.
    fill(&setup, AccountField::Email, "me@proton.test", cx);
    fill(&setup, AccountField::Password, "secret", cx);
    click("account-setup-proton-sign-in", cx);
    assert_eq!(stage(&setup, cx), Stage::ProtonSignIn);
    assert!(drawn("account-setup-proton-error".into(), cx));
    assert!(harness.store.list_accounts().expect("accounts").is_empty());

    // Back returns to the provider step.
    click("account-setup-back", cx);
    assert_eq!(stage(&setup, cx), Stage::Provider);
}

#[gpui::test]
fn an_oauth_account_signs_in_in_the_browser_and_is_tested_before_it_is_stored(
    cx: &mut TestAppContext,
) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let check = fake_sign_in_check(cx);
    let browser = fake_browser(cx);
    let setup = microsoft_filled(&view, cx);
    click("account-setup-continue", cx);

    // The browser sign-in comes first, and nothing is stored or tested
    // while it waits; Continue does nothing meanwhile.
    assert_eq!(browser.started(), 1);
    assert!(drawn("account-setup-browser-wait".into(), cx));
    assert!(drawn("account-setup-browser-reopen".into(), cx));
    click("account-setup-continue", cx);
    assert_eq!(browser.started(), 1, "one sign-in at a time");
    assert!(check.parts().is_empty());
    assert!(harness.store.list_accounts().expect("accounts").is_empty());
    assert!(keychain_is_empty(cx));

    // Approved: the access token is tested on both servers, then the
    // account is stored with its grant.
    assert!(browser.approve("token-1", cx));
    assert_eq!(
        check.tested.lock().expect("lock").as_slice(),
        [
            (CheckPart::Incoming, "token-1".to_owned()),
            (CheckPart::Outgoing, "token-1".to_owned()),
        ]
    );
    assert_eq!(
        check
            .servers
            .lock()
            .expect("lock")
            .first()
            .map(String::as_str),
        Some("imaps://outlook.office365.com:993")
    );
    assert_eq!(stage(&setup, cx), Stage::Colour);
    let account = only_account(&harness);
    let secrets = secrets(cx);
    assert_eq!(
        secrets
            .get_account_secret_from_slot(account.id, SecretSlot::AccessToken)
            .expect("the access token is kept")
            .as_str(),
        "token-1"
    );
    assert_eq!(
        secrets
            .get_account_secret_from_slot(account.id, SecretSlot::RefreshToken)
            .expect("the refresh token is kept")
            .as_str(),
        "refresh-for-token-1"
    );
    assert!(
        secrets
            .get_account_secret_from_slot(account.id, SecretSlot::Password)
            .is_err(),
        "no password"
    );
}

#[gpui::test]
fn a_cancelled_browser_sign_in_stores_nothing(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let check = fake_sign_in_check(cx);
    let browser = fake_browser(cx);
    let setup = microsoft_filled(&view, cx);
    click("account-setup-continue", cx);
    assert!(drawn("account-setup-browser-wait".into(), cx));

    // Back stops the wait (freeing the loopback port) and stays on the
    // step, to try again.
    click("account-setup-back", cx);
    assert!(browser.last_cancel().is_cancelled());
    assert_eq!(stage(&setup, cx), Stage::Credentials);
    assert!(!drawn("account-setup-browser-wait".into(), cx));
    assert!(!drawn("account-setup-save-anyway".into(), cx));

    // An approval arriving after that is not waited for, and changes
    // nothing.
    assert!(!browser.approve("late-token", cx));
    assert!(check.parts().is_empty());
    assert_eq!(stage(&setup, cx), Stage::Credentials);
    assert!(harness.store.list_accounts().expect("accounts").is_empty());
    assert!(keychain_is_empty(cx));
}

#[gpui::test]
fn a_failed_browser_sign_in_stores_nothing_and_can_be_tried_again(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let check = fake_sign_in_check(cx);
    let browser = fake_browser(cx);
    let setup = microsoft_filled(&view, cx);
    click("account-setup-continue", cx);
    assert!(browser.fail(
        "the browser sign-in didn't finish: the provider answered access_denied",
        cx
    ));

    // Why, with nothing stored and no grant to save anyway.
    assert_eq!(stage(&setup, cx), Stage::Credentials);
    assert!(drawn("account-setup-browser-failed".into(), cx));
    assert!(!drawn("account-setup-save-anyway".into(), cx));
    let failure = cx.read_entity(&setup, |setup, _| setup.browser_failure.clone());
    assert_eq!(
        failure.as_deref(),
        Some("The browser sign-in didn't finish: the provider answered access_denied.")
    );
    assert!(check.parts().is_empty());
    assert!(harness.store.list_accounts().expect("accounts").is_empty());
    assert!(keychain_is_empty(cx));

    // Continue signs in again.
    click("account-setup-continue", cx);
    assert_eq!(browser.started(), 2);
    assert!(!drawn("account-setup-browser-failed".into(), cx));
    assert!(browser.approve("token-2", cx));
    assert_eq!(stage(&setup, cx), Stage::Colour);
    only_account(&harness);
}

#[gpui::test]
fn a_refused_token_marks_the_oauth_client_and_can_be_saved_anyway(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let check = fake_sign_in_check(cx);
    check.fail(CheckPart::Incoming, true);
    let browser = fake_browser(cx);
    let setup = microsoft_filled(&view, cx);
    click("account-setup-continue", cx);
    assert!(browser.approve("token-1", cx));

    // The server refused the token: the client is marked where it was
    // typed, and nothing is stored, the grant included.
    assert_eq!(check.parts(), [CheckPart::Incoming]);
    assert_eq!(stage(&setup, cx), Stage::Credentials);
    assert_eq!(errors(&setup, cx), [AccountField::OauthClientId]);
    assert!(drawn("account-setup-check-failed".into(), cx));
    assert!(harness.store.list_accounts().expect("accounts").is_empty());
    assert!(keychain_is_empty(cx));
    // A token is not an app password: no provider help.
    assert_eq!(cx.read_entity(&setup, |setup, _| setup.check_help), None);

    // Save anyway stores the account with the grant it was tested with,
    // without signing in or testing again.
    click("account-setup-save-anyway", cx);
    assert_eq!(browser.started(), 1);
    assert_eq!(check.parts(), [CheckPart::Incoming]);
    assert_eq!(stage(&setup, cx), Stage::Colour);
    let account = only_account(&harness);
    assert_eq!(
        secrets(cx)
            .get_account_secret_from_slot(account.id, SecretSlot::AccessToken)
            .expect("the access token is kept")
            .as_str(),
        "token-1"
    );
}

/// Microsoft 365 refuses a token for sending while SMTP AUTH is turned
/// off for the organisation, as it is for new tenants: the banner names
/// that before what else to check.
#[gpui::test]
fn a_token_refused_for_sending_on_microsoft_365_names_smtp_auth(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let check = fake_sign_in_check(cx);
    check.fail(CheckPart::Outgoing, true);
    let browser = fake_browser(cx);
    let setup = microsoft_filled(&view, cx);
    click("account-setup-continue", cx);
    assert!(browser.approve("token-1", cx));

    assert_eq!(check.parts(), [CheckPart::Incoming, CheckPart::Outgoing]);
    assert!(drawn("account-setup-check-failed".into(), cx));
    assert!(harness.store.list_accounts().expect("accounts").is_empty());
    let (title, text) = cx
        .read_entity(&setup, |setup, _| setup.check_failure_text())
        .expect("the banner");
    assert_eq!(title, "The server refused the sign-in");
    assert!(
        text.starts_with(
            "The browser sign-in finished, but the mail server refused its token. Microsoft 365"
        ),
        "{text}"
    );
    assert!(text.contains("SMTP AUTH"), "{text}");
    assert!(text.ends_with("save it anyway."), "{text}");
}

#[gpui::test]
fn save_anyway_with_a_changed_client_signs_in_again_first(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let check = fake_sign_in_check(cx);
    check.fail(CheckPart::Incoming, false);
    let browser = fake_browser(cx);
    let setup = microsoft_filled(&view, cx);
    click("account-setup-continue", cx);
    assert!(browser.approve("token-1", cx));
    assert_eq!(stage(&setup, cx), Stage::Manual, "fix the server");

    // The grant was for the old client, so Save anyway signs in with the
    // new one before storing it untested.
    fill(
        &setup,
        AccountField::OauthClientId,
        "00000000-0000-4000-8000-000000000002",
        cx,
    );
    click("account-setup-save-anyway", cx);
    assert_eq!(browser.started(), 2);
    assert!(drawn("account-setup-browser-wait".into(), cx));
    assert!(harness.store.list_accounts().expect("accounts").is_empty());
    assert!(browser.approve("token-2", cx));
    assert_eq!(check.parts(), [CheckPart::Incoming], "not tested again");
    assert_eq!(stage(&setup, cx), Stage::Colour);
    let account = only_account(&harness);
    assert_eq!(
        secrets(cx)
            .get_account_secret_from_slot(account.id, SecretSlot::AccessToken)
            .expect("the access token is kept")
            .as_str(),
        "token-2"
    );
}

#[gpui::test]
fn a_refused_password_says_what_the_provider_needs(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let check = fake_sign_in_check(cx);
    check.fail(CheckPart::Incoming, true);
    cx.simulate_resize(size(px(1200.), px(1600.)));
    let setup = onboarding(&view, cx);
    let help = |setup: &Entity<AccountSetupView>, cx: &mut VisualTestContext| {
        cx.read_entity(setup, |setup, _| setup.check_help.unwrap_or_default())
    };
    keys("secondary-enter", cx);

    // Google and iCloud: an app password, not the account's own.
    for (tile, starts) in [
        (
            "account-setup-provider-google",
            "Google needs an app password",
        ),
        (
            "account-setup-provider-icloud",
            "iCloud needs an app-specific password",
        ),
    ] {
        click(tile, cx);
        fill(&setup, AccountField::Email, "me@example.test", cx);
        fill(&setup, AccountField::Password, "my-account-password", cx);
        click("account-setup-continue", cx);
        assert!(drawn("account-setup-check-failed".into(), cx), "{tile}");
        let text = help(&setup, cx);
        assert!(text.starts_with(starts), "{tile}: {text}");
        click("account-setup-back", cx);
    }

    // Microsoft 365 with a password: OAuth2.
    click("account-setup-provider-microsoft365", cx);
    cx.update(|_, cx| setup.update(cx, |setup, cx| setup.set_use_oauth(false, cx)));
    fill(&setup, AccountField::Email, "me@example.test", cx);
    fill(&setup, AccountField::Password, "my-account-password", cx);
    click("account-setup-continue", cx);
    let text = help(&setup, cx);
    assert!(text.contains("OAuth2"), "{text}");

    // A server that can't be reached is not about the password.
    check.pass();
    check.fail(CheckPart::Incoming, false);
    click("account-setup-continue", cx);
    assert_eq!(stage(&setup, cx), Stage::Manual);
    assert_eq!(help(&setup, cx), "");
    assert!(harness.store.list_accounts().expect("accounts").is_empty());
}
