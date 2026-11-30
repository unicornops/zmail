//! Testing a new account's connection before it is stored: sign in to the
//! incoming server (IMAP, or the JMAP session), then the outgoing one
//! (SMTP), and say plainly which one failed and why.
//!
//! The test sends no mail and changes nothing on the server: IMAP logs in
//! and out, SMTP signs in and quits, JMAP fetches the session. The secret
//! is the password, or an OAuth2 access token from a finished browser
//! sign-in. Server replies quoted in the failure are untrusted text.

use anyhow::Result;
use zmail_autodiscover::Provider;
use zmail_core::{AuthKind, NewAccount, OutgoingConfig, ProtocolKind, SubmissionKind, SyncTarget};

use crate::form::AccountField;
use crate::providers;

/// Which half of the account a test step signs in to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckPart {
    /// IMAP, or JMAP (which sends through the same session).
    Incoming,
    /// SMTP submission.
    Outgoing,
}

/// A failed connection test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckFailure {
    /// The half that failed.
    pub part: CheckPart,
    /// The server it tried, such as `imap.example.com:993`.
    pub server: String,
    /// Why, the whole error chain (untrusted: it quotes the server).
    pub message: String,
    /// Whether the server refused the sign-in itself (the password or
    /// token), rather than the connection failing.
    pub refused: bool,
}

impl CheckFailure {
    /// The field to fix first: the password for a refused sign-in, else
    /// the server's host.
    pub fn field(&self) -> AccountField {
        match (self.refused, self.part) {
            (true, _) => AccountField::Password,
            (false, CheckPart::Incoming) => AccountField::ImapHost,
            (false, CheckPart::Outgoing) => AccountField::SmtpHost,
        }
    }

    /// One line for the user: what failed, where, and why.
    pub fn summary(&self) -> String {
        let what = match (self.part, self.refused) {
            (CheckPart::Incoming, true) => "The incoming server refused the sign-in",
            (CheckPart::Incoming, false) => "Zmail couldn't connect to the incoming server",
            (CheckPart::Outgoing, true) => "The outgoing server refused the sign-in",
            (CheckPart::Outgoing, false) => "Zmail couldn't connect to the outgoing server",
        };
        format!("{what} ({}): {}", self.server, self.message)
    }

    /// What the provider needs, when a refused sign-in is likely to be
    /// that: Google, iCloud and Fastmail refuse the account's own password
    /// and need an app password; Microsoft 365 refuses passwords and needs
    /// OAuth2, and refuses an OAuth2 token for sending while SMTP AUTH is
    /// turned off. `provider` is the one chosen in the form, if any;
    /// otherwise it is read from the account's servers and address
    /// ([`providers::provider_for_account`]). Every frontend shows it under
    /// [`Self::summary`].
    pub fn provider_help(
        &self,
        account: &NewAccount,
        provider: Option<Provider>,
    ) -> Option<&'static str> {
        if !self.refused {
            return None;
        }
        let provider = || provider.or_else(|| providers::provider_for_account(account));
        if account.auth == AuthKind::OAuth2 {
            return (self.part == CheckPart::Outgoing
                && provider().is_some_and(Provider::needs_oauth2))
            .then_some(providers::SMTP_AUTH_HELP);
        }
        if account.auth != AuthKind::Password {
            return None;
        }
        let provider = provider()?;
        if provider.needs_oauth2() {
            return Some(providers::OAUTH_ONLY_HELP);
        }
        providers::app_password_help(provider).map(|help| help.text)
    }

    /// [`Self::summary`], then [`Self::provider_help`] when there is any:
    /// the text a frontend without room for two shows.
    pub fn summary_with_help(&self, account: &NewAccount, provider: Option<Provider>) -> String {
        match self.provider_help(account, provider) {
            Some(help) => format!("{} {help}", sentence_end(&self.summary())),
            None => self.summary(),
        }
    }
}

/// `text` ending in a full stop, so a second sentence can follow it.
fn sentence_end(text: &str) -> String {
    let text = text.trim_end();
    if text.ends_with(['.', '!', '?']) {
        text.to_owned()
    } else {
        format!("{text}.")
    }
}

/// What a test step is doing, for progress.
pub fn check_label(account: &NewAccount, part: CheckPart) -> String {
    match part {
        CheckPart::Incoming => format!("Signing in to {}", incoming_server(account)),
        CheckPart::Outgoing => format!(
            "Signing in to {}",
            account
                .outgoing
                .as_ref()
                .map(outgoing_server)
                .unwrap_or_default()
        ),
    }
}

/// Tests the account's sign-in on both halves, the incoming one first.
/// Proton accounts are tested by signing in to Proton, never here.
pub async fn check_connection(account: &NewAccount, secret: &str) -> Result<(), CheckFailure> {
    check_part(account, secret, CheckPart::Incoming).await?;
    check_part(account, secret, CheckPart::Outgoing).await
}

/// Tests one half of the account's sign-in.
pub async fn check_part(
    account: &NewAccount,
    secret: &str,
    part: CheckPart,
) -> Result<(), CheckFailure> {
    let failure = |server: String, error: anyhow::Error| CheckFailure {
        part,
        server,
        refused: refused(&error),
        message: format!("{error:#}"),
    };
    match (part, account.protocol) {
        (_, ProtocolKind::Proton) => Err(CheckFailure {
            part,
            server: "Proton".to_owned(),
            message: "Proton accounts are tested by signing in to Proton".to_owned(),
            refused: false,
        }),
        (CheckPart::Incoming, ProtocolKind::Imap) => {
            zmail_imap::check_sign_in(&account.endpoint, &account.username, secret, account.auth)
                .await
                .map_err(|error| failure(incoming_server(account), error))
        }
        (CheckPart::Incoming, ProtocolKind::Jmap) => {
            zmail_jmap::check_sign_in(&account.endpoint, &account.username, secret, account.auth)
                .await
                .map_err(|error| failure(incoming_server(account), error))
        }
        (CheckPart::Outgoing, _) => {
            let Some(outgoing) = &account.outgoing else {
                return Ok(());
            };
            if outgoing.kind != SubmissionKind::Smtp {
                // JMAP sends through the session tested above.
                return Ok(());
            }
            let config = match submission_config(outgoing, account, secret) {
                Ok(config) => config,
                Err(error) => return Err(failure(outgoing_server(outgoing), error)),
            };
            zmail_smtp::check_sign_in(&config)
                .await
                .map_err(|error| failure(outgoing_server(outgoing), error))
        }
    }
}

/// [`check_part`] for a frontend without an async runtime of its own (the
/// GUI): runs it on a runtime made for this one test. It blocks until the
/// server answers or the connection times out, so call it off the UI
/// thread.
pub fn check_part_blocking(
    account: &NewAccount,
    secret: &str,
    part: CheckPart,
) -> Result<(), CheckFailure> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| CheckFailure {
            part,
            server: match part {
                CheckPart::Incoming => incoming_server(account),
                CheckPart::Outgoing => account
                    .outgoing
                    .as_ref()
                    .map(outgoing_server)
                    .unwrap_or_default(),
            },
            message: format!("Zmail could not start the connection test: {error}"),
            refused: false,
        })?;
    runtime.block_on(check_part(account, secret, part))
}

/// A stored account as the connection test takes it, to test a new
/// password before it replaces the saved one. Only its incoming half:
/// the stored account's outgoing server is not part of its sync target.
pub fn stored_account(target: &SyncTarget) -> NewAccount {
    NewAccount {
        display_name: target.display_name.clone(),
        protocol: target.protocol,
        auth: target.auth,
        endpoint: target.endpoint.clone(),
        username: target.username.clone(),
        cache_policy: target.cache_policy.clone(),
        outgoing: None,
        identities: Vec::new(),
    }
}

/// The SMTP settings to sign in with, as the outbox builds them.
fn submission_config(
    outgoing: &OutgoingConfig,
    account: &NewAccount,
    secret: &str,
) -> Result<zmail_smtp::SubmissionConfig> {
    let host = outgoing
        .host
        .clone()
        .ok_or_else(|| anyhow::anyhow!("there is no SMTP server"))?;
    let port = outgoing
        .port
        .ok_or_else(|| anyhow::anyhow!("there is no SMTP port"))?;
    let security = outgoing
        .security
        .ok_or_else(|| anyhow::anyhow!("there is no SMTP security choice"))?;
    let username = outgoing.username.clone();
    Ok(zmail_smtp::SubmissionConfig {
        host,
        port,
        secret: username.as_ref().map(|_| secret.to_owned().into()),
        username,
        auth: account.auth,
        security,
        hello_name: outgoing.hello_name.clone(),
    })
}

/// Whether an error is the server refusing the credentials.
fn refused(error: &anyhow::Error) -> bool {
    if error.chain().any(|cause| {
        cause
            .downcast_ref::<zmail_core::reauth::ReauthRequired>()
            .is_some()
    }) {
        return true;
    }
    refused_text(&format!("{error:#}"))
}

/// Whether an error's text says the server refused the credentials.
pub fn refused_text(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "authenticationfailed",
        "authentication failed",
        "invalid credentials",
        "login failed",
        "[auth",
        "unauthorized",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// The incoming server as `host:port`, or the JMAP URL.
fn incoming_server(account: &NewAccount) -> String {
    match account.protocol {
        ProtocolKind::Imap => url::Url::parse(&account.endpoint)
            .ok()
            .and_then(|url| {
                url.host_str()
                    .map(|host| format!("{host}:{}", url.port().unwrap_or(993)))
            })
            .unwrap_or_else(|| account.endpoint.clone()),
        ProtocolKind::Jmap | ProtocolKind::Proton => account.endpoint.clone(),
    }
}

/// The outgoing server as `host:port`.
fn outgoing_server(outgoing: &OutgoingConfig) -> String {
    format!(
        "{}:{}",
        outgoing.host.as_deref().unwrap_or_default(),
        outgoing.port.unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use zmail_core::{AuthKind, CachePolicySummary, NewAccount, OutgoingConfig, ProtocolKind};

    use zmail_autodiscover::Provider;

    use super::{CheckFailure, CheckPart, check_connection, check_label, check_part_blocking};
    use crate::form::AccountField;

    /// An account on `imap_host`, signing in as `username` with `auth`.
    fn account_on(imap_host: &str, username: &str, auth: AuthKind) -> NewAccount {
        NewAccount {
            display_name: username.to_owned(),
            protocol: ProtocolKind::Imap,
            auth,
            endpoint: format!("imaps://{imap_host}:993"),
            username: username.to_owned(),
            cache_policy: CachePolicySummary::performance_first(),
            outgoing: None,
            identities: Vec::new(),
        }
    }

    fn failure(refused: bool) -> CheckFailure {
        CheckFailure {
            part: CheckPart::Incoming,
            server: "imap.example.test:993".to_owned(),
            message: "IMAP authentication failed: [AUTHENTICATIONFAILED] Invalid credentials"
                .to_owned(),
            refused,
        }
    }

    /// An IMAP account whose servers are a closed port on this machine.
    fn closed_account() -> NewAccount {
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .map(|address| address.port())
            .expect("a free port");
        let mut outgoing = OutgoingConfig::smtp_default("127.0.0.1");
        outgoing.port = Some(port);
        NewAccount {
            display_name: "jane@example.test".to_owned(),
            protocol: ProtocolKind::Imap,
            auth: AuthKind::Password,
            endpoint: format!("imap://127.0.0.1:{port}"),
            username: "jane@example.test".to_owned(),
            cache_policy: CachePolicySummary::performance_first(),
            outgoing: Some(outgoing),
            identities: Vec::new(),
        }
    }

    #[test]
    fn a_closed_port_fails_the_incoming_half_by_name() {
        let account = closed_account();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let failure = runtime
            .block_on(check_connection(&account, "secret"))
            .expect_err("nothing listens there");
        assert_eq!(failure.part, CheckPart::Incoming);
        assert!(!failure.refused);
        assert_eq!(failure.field(), AccountField::ImapHost);
        assert!(
            failure
                .summary()
                .starts_with("Zmail couldn't connect to the incoming server (127.0.0.1:")
        );
        assert!(
            !failure.summary().contains("secret"),
            "the secret never shows"
        );
        assert!(check_label(&account, CheckPart::Incoming).starts_with("Signing in to 127.0.0.1:"));
    }

    #[test]
    fn the_blocking_test_runs_without_a_runtime_of_the_callers() {
        let account = closed_account();
        let failure = check_part_blocking(&account, "secret", CheckPart::Outgoing)
            .expect_err("nothing listens there");
        assert_eq!(failure.part, CheckPart::Outgoing);
        assert_eq!(failure.field(), AccountField::SmtpHost);
        assert!(
            failure
                .summary()
                .starts_with("Zmail couldn't connect to the outgoing server (127.0.0.1:")
        );
    }

    #[test]
    fn a_refused_password_says_what_the_provider_needs() {
        let refused = failure(true);
        // Google and iCloud, by their servers or the address: an app
        // password.
        let gmail = account_on("imap.gmail.com", "jane@example.com", AuthKind::Password);
        let help = refused.provider_help(&gmail, None).expect("Google's help");
        assert!(help.starts_with("Google needs an app password"), "{help}");
        let icloud = account_on("127.0.0.1", "jane@icloud.com", AuthKind::Password);
        let help = refused.provider_help(&icloud, None).expect("iCloud's help");
        assert!(
            help.starts_with("iCloud needs an app-specific password"),
            "{help}"
        );
        // Microsoft 365 takes no passwords at all: OAuth2.
        let outlook = account_on(
            "outlook.office365.com",
            "jane@example.com",
            AuthKind::Password,
        );
        let help = refused
            .provider_help(&outlook, None)
            .expect("Microsoft's help");
        assert!(help.contains("OAuth2"), "{help}");
        // The provider chosen in the form wins over the servers.
        let other = account_on("mail.example.test", "jane@example.test", AuthKind::Password);
        assert_eq!(refused.provider_help(&other, None), None);
        assert_eq!(
            refused.provider_help(&other, Some(Provider::ICloud)),
            refused.provider_help(&icloud, None)
        );

        // The summary comes first, then the help, as one text.
        let text = refused.summary_with_help(&gmail, None);
        assert!(
            text.starts_with("The incoming server refused the sign-in (imap.example.test:993): ")
                && text.contains("Invalid credentials. Google needs an app password"),
            "{text}"
        );
        assert_eq!(refused.summary_with_help(&other, None), refused.summary());
    }

    #[test]
    fn only_a_refused_password_gets_provider_help() {
        let gmail = account_on("imap.gmail.com", "jane@gmail.com", AuthKind::Password);
        // A server that can't be reached is not about the password.
        assert_eq!(failure(false).provider_help(&gmail, None), None);
        // A refused OAuth2 token is not about app passwords.
        let oauth = account_on("imap.gmail.com", "jane@gmail.com", AuthKind::OAuth2);
        assert_eq!(failure(true).provider_help(&oauth, None), None);
        let outlook = account_on(
            "outlook.office365.com",
            "jane@outlook.com",
            AuthKind::OAuth2,
        );
        assert_eq!(failure(true).provider_help(&outlook, None), None);
    }

    /// Microsoft 365 refuses an OAuth2 token for sending while SMTP AUTH
    /// is turned off for the organisation or the mailbox, which is the
    /// default for new tenants: the help names it.
    #[test]
    fn a_refused_token_for_sending_on_microsoft_365_names_smtp_auth() {
        let outgoing = CheckFailure {
            part: CheckPart::Outgoing,
            server: "smtp.office365.com:587".to_owned(),
            message: "535 5.7.139 Authentication unsuccessful, SmtpClientAuthentication is disabled for the Tenant.".to_owned(),
            refused: true,
        };
        let outlook = account_on(
            "outlook.office365.com",
            "jane@example.com",
            AuthKind::OAuth2,
        );
        let help = outgoing
            .provider_help(&outlook, None)
            .expect("Microsoft's help");
        assert!(help.contains("SMTP AUTH"), "{help}");
        assert!(help.starts_with("Microsoft 365"), "{help}");
        // By the provider chosen in the form, too.
        let own_domain = account_on("mail.example.test", "jane@example.test", AuthKind::OAuth2);
        assert_eq!(
            outgoing.provider_help(&own_domain, Some(Provider::Microsoft365)),
            Some(help)
        );
        // Not for another provider's refused token.
        let gmail = account_on("imap.gmail.com", "jane@gmail.com", AuthKind::OAuth2);
        assert_eq!(outgoing.provider_help(&gmail, None), None);
        // The summary comes first, then the help.
        assert!(
            outgoing
                .summary_with_help(&outlook, None)
                .ends_with(&format!(". {help}")),
            "{}",
            outgoing.summary_with_help(&outlook, None)
        );
    }
}
