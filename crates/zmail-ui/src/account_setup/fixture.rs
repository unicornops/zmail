//! Canned states of the flow for the UI screenshot matrix. Each fills the
//! view as if the user had got there, with made-up values on the reserved
//! `example.com` domain and without touching the network.

use gpui::{Context, Task, Window};
use zmail_autodiscover::{
    AuthMethod, Discovery, EmailAddress, Found, Provider, Security, ServerSettings, Source, Step,
    StepFindings,
};
use zmail_core::AccountColor;
use zmail_setup::check::{CheckFailure, CheckPart};
use zmail_setup::oauth::CancelSignIn;

use super::{
    AccountField, AccountSetupServices, AccountSetupView, BrowserWait, Check, OnboardingStep,
    Stage, validate_account_form,
};

/// A made-up Google client, shaped like a real one.
const FIXTURE_CLIENT_ID: &str = "123456789012-fixture0example.apps.googleusercontent.com";
const FIXTURE_SECRET: &str = "GOCSPX-fixture-not-a-secret";
/// A made-up Microsoft Entra application ID.
const FIXTURE_MICROSOFT_CLIENT_ID: &str = "00000000-0000-4000-8000-00000000f1c7";

const NAME: &str = "Sam Taylor";
const EMAIL: &str = "sam.taylor@example.com";

/// A TLS server for the fixture's address, found by `source`.
fn server(host: &str, port: u16, source: Source) -> Option<Found<ServerSettings>> {
    Some(Found::new(
        ServerSettings {
            host: host.to_owned(),
            port,
            security: Security::Tls,
            username: EMAIL.to_owned(),
            auth: AuthMethod::Password,
        },
        source,
    ))
}

impl AccountSetupView {
    /// Puts the flow into `step`'s screenshot state.
    pub(crate) fn show_fixture(
        &mut self,
        step: OnboardingStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(email) = EmailAddress::parse(EMAIL) else {
            return;
        };
        let fill = |view: &mut Self, provider: Option<Provider>, cx: &mut Context<Self>| {
            view.form.set_provider(provider, cx);
            view.form.set_text(AccountField::Name, NAME, cx);
            view.form.set_text(AccountField::Email, EMAIL, cx);
            view.form
                .set_text(AccountField::Password, "app-password-1234", cx);
        };
        let mut path = vec![Stage::Provider, Stage::Credentials];
        if self.first_run {
            path.insert(0, Stage::Welcome);
        }
        let stage = match step {
            OnboardingStep::Welcome => Stage::Welcome,
            OnboardingStep::Provider => Stage::Provider,
            OnboardingStep::Credentials => {
                fill(self, Some(Provider::Google), cx);
                Stage::Credentials
            }
            OnboardingStep::SignInRefused => {
                fill(self, Some(Provider::Google), cx);
                let failure = CheckFailure {
                    part: CheckPart::Incoming,
                    server: "imap.gmail.com:993".to_owned(),
                    message: "IMAP authentication failed: [AUTHENTICATIONFAILED] Invalid credentials (Failure)".to_owned(),
                    refused: true,
                };
                self.form
                    .errors
                    .insert(AccountField::Password, failure.summary());
                // What `CheckFailure::provider_help` says for Google.
                self.check_help = zmail_setup::providers::app_password_help(Provider::Google)
                    .map(|help| help.text);
                self.check_failure = Some(failure);
                Stage::Credentials
            }
            OnboardingStep::BrowserSignIn => {
                fill(self, Some(Provider::Microsoft365), cx);
                self.form.set_text(AccountField::Password, "", cx);
                self.form.use_oauth = true;
                self.advanced_open = true;
                self.form
                    .set_text(AccountField::OauthClientId, FIXTURE_MICROSOFT_CLIENT_ID, cx);
                // Waiting for a browser that never answers.
                self.browser = Some(BrowserWait {
                    url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize"
                        .to_owned(),
                    cancel: CancelSignIn::default(),
                    _task: Task::ready(()),
                });
                Stage::Credentials
            }
            OnboardingStep::GoogleGuide | OnboardingStep::GoogleGuideInvalid => {
                fill(self, Some(Provider::Google), cx);
                self.form.set_text(AccountField::Password, "", cx);
                self.form.use_oauth = true;
                path.push(Stage::Credentials);
                if step == OnboardingStep::GoogleGuideInvalid {
                    // The secret pasted as the ID, and the ID as the secret.
                    self.form
                        .set_text(AccountField::OauthClientId, FIXTURE_SECRET, cx);
                    self.form
                        .set_text(AccountField::OauthClientSecret, FIXTURE_CLIENT_ID, cx);
                    let values = self.form.values(cx);
                    self.form.errors = validate_account_form(&values, Check::Credentials)
                        .into_iter()
                        .collect();
                } else {
                    self.form
                        .set_text(AccountField::OauthClientId, FIXTURE_CLIENT_ID, cx);
                }
                Stage::GoogleGuide
            }
            OnboardingStep::Discovering => {
                fill(self, None, cx);
                let mut discovery = Discovery::new(email, false);
                discovery.record(Step::DomainAutoconfig, Ok(StepFindings::default()));
                self.discovery = Some(discovery);
                self.running_step = Some(Step::WellKnownJmap);
                Stage::Discovering
            }
            OnboardingStep::Consent => {
                fill(self, None, cx);
                let mut discovery = Discovery::new(email, false);
                discovery.record(Step::DomainAutoconfig, Ok(StepFindings::default()));
                discovery.record(
                    Step::WellKnownJmap,
                    Err("error sending request: dns error: no record found".to_owned()),
                );
                self.discovery = Some(discovery);
                Stage::Consent
            }
            OnboardingStep::Result => {
                fill(self, None, cx);
                let source = Source::DomainAutoconfig {
                    url: "https://autoconfig.example.com/mail/config-v1.1.xml".to_owned(),
                };
                let mut discovery = Discovery::new(email, false);
                discovery.record(
                    Step::DomainAutoconfig,
                    Ok(StepFindings {
                        imap: server("imap.example.com", 993, source.clone()),
                        smtp: server("smtp.example.com", 465, source),
                        ..StepFindings::default()
                    }),
                );
                self.discovery = Some(discovery);
                self.finish_discovery(window, cx);
                path.push(Stage::Discovering);
                Stage::Result
            }
            OnboardingStep::ResultOutsideDomain => {
                fill(self, None, cx);
                // A hosting provider's servers, which only DNS names: the
                // domain's own HTTPS sources had nothing.
                let srv = |record: &str| Source::DnsSrv {
                    record: format!("{record}.example.com"),
                    outside_domain: true,
                };
                let mut discovery = Discovery::new(email, true);
                discovery.record(
                    Step::DnsSrv,
                    Ok(StepFindings {
                        imap: server("mail.example.net", 993, srv("_imaps._tcp")),
                        smtp: server("mail.example.net", 465, srv("_submissions._tcp")),
                        ..StepFindings::default()
                    }),
                );
                for step in [Step::DomainAutoconfig, Step::WellKnownJmap] {
                    discovery.record(step, Ok(StepFindings::default()));
                }
                self.discovery = Some(discovery);
                self.finish_discovery(window, cx);
                path.push(Stage::Discovering);
                Stage::Result
            }
            OnboardingStep::Manual | OnboardingStep::ManualCleartext => {
                fill(self, None, cx);
                let mut discovery = Discovery::new(email, false);
                for step in [Step::DomainAutoconfig, Step::WellKnownJmap] {
                    discovery.record(step, Ok(StepFindings::default()));
                }
                discovery.set_ispdb_consent(false);
                discovery.record(Step::HostnameGuess, Ok(StepFindings::default()));
                self.discovery = Some(discovery);
                self.finish_discovery(window, cx);
                if step == OnboardingStep::ManualCleartext {
                    self.form.set_smtp_security(Security::None, cx);
                    self.sync_selects(cx);
                }
                path.push(Stage::Discovering);
                Stage::Manual
            }
            OnboardingStep::EditServers => {
                let store = cx.global::<AccountSetupServices>().store.clone();
                let Some(account) = store
                    .list_accounts()
                    .ok()
                    .and_then(|accounts| accounts.into_iter().next())
                else {
                    return;
                };
                self.edit_servers(account.id, window, cx);
                self.form
                    .set_text(AccountField::ImapHost, "mail.example.net", cx);
                cx.notify();
                return;
            }
            OnboardingStep::Colour | OnboardingStep::Syncing => {
                let store = cx.global::<AccountSetupServices>().store.clone();
                let Some(account) = store
                    .list_accounts()
                    .ok()
                    .and_then(|accounts| accounts.into_iter().next())
                else {
                    return;
                };
                fill(self, None, cx);
                self.form
                    .set_text(AccountField::Email, &account.username, cx);
                self.account_id = Some(account.id);
                self.color = AccountColor::derived(account.id);
                path.clear();
                if step == OnboardingStep::Syncing {
                    self.refresh_sync(cx);
                    Stage::Syncing
                } else {
                    // Show a choice other than the default.
                    self.color = AccountColor::Violet;
                    Stage::Colour
                }
            }
        };
        if let Some(index) = path.iter().position(|earlier| *earlier == stage) {
            path.truncate(index);
        }
        self.history = path;
        self.stage = stage;
        self.focus_stage(window, cx);
        cx.notify();
    }
}
