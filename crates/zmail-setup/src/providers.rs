//! What Zmail knows about the providers it has presets for: which one an
//! address belongs to, and the help each one's sign-in needs.
//!
//! The servers themselves are `zmail_autodiscover::Provider::settings`;
//! this module adds the rules around them that both frontends show.

use zmail_autodiscover::{EmailAddress, Provider};
use zmail_core::{NewAccount, ProtocolKind};

use crate::google;

/// What a provider that only takes OAuth2 (Microsoft 365) says when a
/// password is refused.
pub const OAUTH_ONLY_HELP: &str = "Microsoft 365 doesn't accept passwords from mail apps. Sign in with OAuth2 instead, with an OAuth client ID from your organisation.";

/// What Microsoft 365 says when it refuses an OAuth2 token for sending.
/// SMTP AUTH is turned off for new tenants, and an administrator can turn
/// it off for the organisation or one mailbox; the mail server then
/// refuses every app's token, whatever its scopes.
pub const SMTP_AUTH_HELP: &str = "Microsoft 365 refuses sending when SMTP AUTH is turned off for your organisation or this mailbox, as it is for new tenants. Ask your administrator to turn on Authenticated SMTP for the mailbox.";

/// Where to learn how to make an app password, for a provider that needs
/// one: what to say, and the provider's help page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppPasswordHelp {
    /// The hint, shown above the password field.
    pub text: &'static str,
    /// The provider's help page.
    pub url: &'static str,
}

/// The app password hint for `provider`, if it needs one. Microsoft 365
/// refuses passwords altogether, so it has none.
pub fn app_password_help(provider: Provider) -> Option<AppPasswordHelp> {
    let (text, url) = match provider {
        Provider::Google => (
            "Google needs an app password, not your Google password. App passwords need 2-Step Verification turned on for your Google account; then create one for Zmail.",
            google::APP_PASSWORDS_HELP_URL,
        ),
        Provider::ICloud => (
            "iCloud needs an app-specific password, not your Apple Account password. Create one for Zmail in your Apple Account settings.",
            "https://support.apple.com/en-us/102654",
        ),
        Provider::Fastmail => (
            "Fastmail needs an app password, not your Fastmail password. Create one with mail access in Fastmail's settings.",
            "https://www.fastmail.help/hc/en-us/articles/360058752854",
        ),
        Provider::Microsoft365 => return None,
    };
    Some(AppPasswordHelp { text, url })
}

/// The provider's one-line description, as the provider step lists it.
pub fn provider_hint(provider: Provider) -> &'static str {
    match provider {
        Provider::Google => "Gmail and Google Workspace",
        // The next step needs an OAuth client ID from an organisation,
        // which a personal Outlook.com user doesn't have (#269).
        Provider::Microsoft365 => {
            "Work or school accounts, with your organisation's OAuth client ID; not personal Outlook.com yet"
        }
        Provider::Fastmail => "Fastmail, over JMAP",
        Provider::ICloud => "iCloud Mail",
    }
}

/// The provider whose own consumer domain `email` is at, if any: the
/// preset applies without asking the network. Addresses at other domains
/// (Google Workspace or Microsoft 365 on a company's domain, say) go
/// through autodiscovery, whose MX step recognises the same providers.
pub fn provider_for_address(email: &EmailAddress) -> Option<Provider> {
    let domain = email.domain().trim_end_matches('.').to_ascii_lowercase();
    match domain.as_str() {
        "gmail.com" | "googlemail.com" => Some(Provider::Google),
        "outlook.com" | "hotmail.com" | "live.com" | "msn.com" | "outlook.ie" | "hotmail.co.uk"
        | "live.co.uk" => Some(Provider::Microsoft365),
        "fastmail.com" | "fastmail.fm" | "fastmail.net" | "fastmail.org" => {
            Some(Provider::Fastmail)
        }
        "icloud.com" | "me.com" | "mac.com" => Some(Provider::ICloud),
        _ => None,
    }
}

/// The provider an account belongs to, read from its servers
/// (`imap.gmail.com` is Google's), or else from the consumer domain of its
/// user name. A Google Workspace address on a company's own domain is
/// found by its servers; one at a domain hosted elsewhere is not anyone's.
pub fn provider_for_account(account: &NewAccount) -> Option<Provider> {
    let incoming = match account.protocol {
        ProtocolKind::Imap | ProtocolKind::Jmap => url::Url::parse(&account.endpoint)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned)),
        ProtocolKind::Proton => None,
    };
    let outgoing = account
        .outgoing
        .as_ref()
        .and_then(|outgoing| outgoing.host.clone());
    incoming
        .into_iter()
        .chain(outgoing)
        .find_map(|host| Provider::for_host(&host))
        .or_else(|| {
            EmailAddress::parse(&account.username)
                .ok()
                .as_ref()
                .and_then(provider_for_address)
        })
}

/// Whether `email` is at one of Proton's own domains, where the account
/// is added by signing in to Proton rather than with server settings.
/// Proton addresses on a custom domain can't be told apart this way; the
/// frontends also offer Proton Mail as a choice of its own.
pub fn is_proton_address(email: &EmailAddress) -> bool {
    let domain = email.domain().trim_end_matches('.').to_ascii_lowercase();
    matches!(
        domain.as_str(),
        "proton.me" | "protonmail.com" | "protonmail.ch" | "pm.me"
    )
}

#[cfg(test)]
mod tests {
    use zmail_autodiscover::{EmailAddress, Provider};

    use zmail_core::{AuthKind, CachePolicySummary, NewAccount, OutgoingConfig, ProtocolKind};

    use super::{app_password_help, is_proton_address, provider_for_account, provider_for_address};

    fn account(endpoint: &str, smtp: &str, username: &str) -> NewAccount {
        NewAccount {
            display_name: username.to_owned(),
            protocol: if endpoint.starts_with("https://") {
                ProtocolKind::Jmap
            } else {
                ProtocolKind::Imap
            },
            auth: AuthKind::Password,
            endpoint: endpoint.to_owned(),
            username: username.to_owned(),
            cache_policy: CachePolicySummary::performance_first(),
            outgoing: Some(OutgoingConfig::smtp_default(smtp)),
            identities: Vec::new(),
        }
    }

    fn address(text: &str) -> EmailAddress {
        EmailAddress::parse(text).expect("a valid address")
    }

    #[test]
    fn consumer_domains_pick_their_preset() {
        assert_eq!(
            provider_for_address(&address("jane@gmail.com")),
            Some(Provider::Google)
        );
        assert_eq!(
            provider_for_address(&address("Jane@GoogleMail.com")),
            Some(Provider::Google)
        );
        assert_eq!(
            provider_for_address(&address("jane@outlook.com")),
            Some(Provider::Microsoft365)
        );
        assert_eq!(
            provider_for_address(&address("jane@fastmail.com")),
            Some(Provider::Fastmail)
        );
        assert_eq!(
            provider_for_address(&address("jane@me.com")),
            Some(Provider::ICloud)
        );
        // Everything else is discovered, including look-alikes.
        for other in [
            "jane@example.com",
            "jane@gmail.com.evil.example",
            "jane@mail.gmail.com",
        ] {
            assert_eq!(provider_for_address(&address(other)), None, "{other}");
        }
    }

    #[test]
    fn proton_domains_are_recognised() {
        assert!(is_proton_address(&address("jane@proton.me")));
        assert!(is_proton_address(&address("jane@pm.me")));
        assert!(!is_proton_address(&address("jane@notproton.me")));
    }

    #[test]
    fn an_account_belongs_to_the_provider_its_servers_are() {
        // A Workspace address on its own domain, by its servers.
        assert_eq!(
            provider_for_account(&account(
                "imaps://imap.gmail.com:993",
                "smtp.gmail.com",
                "jane@example.com"
            )),
            Some(Provider::Google)
        );
        // The outgoing server is enough.
        assert_eq!(
            provider_for_account(&account(
                "imaps://mail.example.com:993",
                "smtp.office365.com",
                "jane@example.com"
            )),
            Some(Provider::Microsoft365)
        );
        assert_eq!(
            provider_for_account(&account(
                "https://api.fastmail.com/jmap/session",
                "",
                "jane@example.com"
            )),
            Some(Provider::Fastmail)
        );
        // Else the consumer domain of the user name.
        assert_eq!(
            provider_for_account(&account(
                "imaps://127.0.0.1:993",
                "127.0.0.1",
                "jane@icloud.com"
            )),
            Some(Provider::ICloud)
        );
        assert_eq!(
            provider_for_account(&account(
                "imaps://mail.example.com:993",
                "mail.example.com",
                "jane@example.com"
            )),
            None
        );
    }

    #[test]
    fn app_password_hints_link_to_the_provider() {
        for provider in [Provider::Google, Provider::ICloud, Provider::Fastmail] {
            let help = app_password_help(provider).expect("a hint");
            assert!(help.url.starts_with("https://"), "{provider}");
            assert!(help.text.contains("password"), "{provider}");
        }
        assert!(
            app_password_help(Provider::Microsoft365).is_none(),
            "Microsoft 365 refuses passwords"
        );
    }
}
