//! Editing a stored account's server settings (#469): the manual form,
//! filled from the account, saved back once the connection test passes,
//! the same for both frontends.
//!
//! - [`ServerEdit::open`] reads the account, or says why its servers
//!   can't be edited ([`edit_blocker`]): IMAP and JMAP accounts that sign
//!   in with a password or through a custom OAuth service can. Proton
//!   accounts use Proton's servers, and accounts that sign in with a
//!   preset's OAuth (Gmail, Microsoft 365) use the servers it fixes.
//! - An OAuth account ([`ServerEdit::uses_oauth`]) has no password to
//!   ask for: the connection test signs in through the account's own
//!   OAuth service with its saved grant ([`oauth_sign_in`]), and sends
//!   the new access token to the servers being tested. The refresh token
//!   and the client secret only ever go to the token endpoint.
//! - [`ServerEdit::form`] fills the manual form. The protocol stays what
//!   it is. The password field starts empty, which keeps the saved
//!   password; the cleartext opt-in starts off, so an unencrypted
//!   connection is confirmed again on every save that keeps one.
//! - [`ServerEdit::validate`] checks the server fields as adding an
//!   account does (`Check::Servers`), and asks for the password again
//!   when the saved one would go somewhere new ([`ServerEdit::needs_password`]).
//! - [`ServerEdit::reset_blocker`] holds back a change that resets the
//!   mail while a send from the account is unconfirmed.
//! - The frontend then runs the connection test (`crate::check`) with
//!   [`ServerEdit::check_account`] and [`sign_in_secret`] (or, for OAuth,
//!   [`oauth_sign_in`], off the UI thread), and only when it passes calls
//!   [`save`]. A failed test saves nothing: there is no
//!   Save anyway here, since the account already works or is being fixed.
//! - [`save`] writes the settings in one store transaction
//!   (`LocalStore::update_account_servers`, whose documentation has the
//!   rule for which sync state a change resets), puts a new password in
//!   the keychain, and reconnects the account.

use anyhow::{Context as _, Result};
use zmail_autodiscover::Security;
use zmail_core::{
    AuthKind, CachePolicySummary, NewAccount, OutboxJobState, ProtocolKind, SubmissionSecurity,
};
use zmail_security::{SecretSlot, SecretStore, Zeroizing};
pub use zmail_store::UNSETTLED_SEND;
use zmail_store::{AccountServers, LocalStore, ServerSettings, same_mailbox};
use zmail_sync::SyncService;

use crate::form::{
    AccountField, AccountFormValues, Check, imap_default_port, server_settings,
    validate_account_form,
};

/// The action's name: the GUI's button (with an ellipsis) and the
/// terminal UI's row.
pub const ACTION: &str = "Edit server settings";

/// The form's heading.
pub fn heading(name: &str) -> String {
    format!("Server settings for {name}")
}

/// The sentence under the heading.
pub const DETAIL: &str = "Change the servers this account connects to. Zmail tests the new settings before it saves them.";

/// Under the password field: what leaving it empty does.
pub const PASSWORD_NOTE: &str =
    "Leave the password empty to keep the saved one. A new server or user name needs it again.";

/// The error on the password when the saved one would go somewhere new.
pub const PASSWORD_NEEDED: &str = "Enter the password for the new server or user name. Zmail doesn't send the saved one anywhere new.";

/// The warning's title when the change downloads the mail again.
pub const RESET_TITLE: &str = "Zmail will download this account's mail again";

/// The warning when the change downloads the mail again.
pub const RESET_TEXT: &str = "A new server or user name may be another mailbox, so Zmail removes the mail it downloaded from the old one and downloads the mail again from the new one. Changes not yet sent to the old server are dropped. Drafts and the Outbox stay.";

/// What a failed connection test means here.
pub const NOTHING_CHANGED: &str = "Nothing was changed.";

/// Why the account's servers can't be edited, if they can't: a Proton
/// account, one that signs in with a preset's OAuth, one with a message
/// being sent, or one that is gone.
pub fn edit_blocker(store: &LocalStore, account_id: i64) -> Option<String> {
    let Ok(Some(servers)) = store.account_servers(account_id) else {
        return Some("This account is no longer on this computer.".to_owned());
    };
    match (servers.protocol, servers.auth) {
        (ProtocolKind::Proton, _) | (_, AuthKind::ProtonSession) => {
            return Some(
                "Proton Mail accounts use Proton's own servers, so there are none to change."
                    .to_owned(),
            );
        }
        (_, AuthKind::OAuth2) => {
            let preset = store
                .sync_target(account_id)
                .ok()
                .flatten()
                .and_then(|target| target.oauth2)
                .and_then(|config| {
                    zmail_auth::OAuth2Preset::for_token_endpoint(&config.token_endpoint)
                });
            // A custom OAuth service's servers are the user's own.
            if let Some(preset) = preset {
                return Some(format!(
                    "This account signs in to {} with OAuth, which sets its servers, so they can't be changed.",
                    preset.name()
                ));
            }
        }
        (ProtocolKind::Imap | ProtocolKind::Jmap, AuthKind::Password) => {}
    }
    let sending = store
        .list_outbox_jobs(Some(account_id))
        .unwrap_or_default()
        .iter()
        .any(|job| job.state == OutboxJobState::Sending);
    sending.then(|| {
        "A message from this account is being sent. Try again once it has gone.".to_owned()
    })
}

/// A stored account whose server settings are being edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEdit {
    /// The account.
    pub account_id: i64,
    /// Its name, for the heading and the status message (it may come
    /// from a server: a terminal filters it before drawing it).
    pub name: String,
    /// Its settings as stored when the edit began.
    pub servers: AccountServers,
}

impl ServerEdit {
    /// Starts editing `account_id`'s servers, or says why it can't be
    /// done ([`edit_blocker`]).
    pub fn open(store: &LocalStore, account_id: i64) -> Result<Self, String> {
        if let Some(blocker) = edit_blocker(store, account_id) {
            return Err(blocker);
        }
        let servers = store
            .account_servers(account_id)
            .ok()
            .flatten()
            .ok_or_else(|| "This account is no longer on this computer.".to_owned())?;
        let name = store
            .list_accounts()
            .ok()
            .and_then(|accounts| {
                accounts
                    .into_iter()
                    .find(|account| account.id == account_id)
            })
            .map(|account| account.display_name)
            .unwrap_or_default();
        Ok(Self {
            account_id,
            name,
            servers,
        })
    }

    /// The manual form filled with the stored settings: empty password,
    /// cleartext not confirmed yet.
    pub fn form(&self) -> AccountFormValues {
        let settings = &self.servers.settings;
        let mut form = AccountFormValues {
            protocol: self.servers.protocol,
            // Only the server fields are edited; the address is not, and
            // nothing checks it here.
            email: settings.username.clone(),
            ..AccountFormValues::default()
        };
        match self.servers.protocol {
            ProtocolKind::Jmap => settings.endpoint.clone_into(&mut form.jmap_url),
            ProtocolKind::Imap | ProtocolKind::Proton => {
                let (host, port, security) = imap_endpoint(&settings.endpoint);
                form.imap_host = host;
                form.imap_port = port.to_string();
                form.imap_security = security;
                settings.username.clone_into(&mut form.imap_username);
                let outgoing = &settings.outgoing;
                form.smtp_host = outgoing.host.clone().unwrap_or_default();
                form.smtp_security = match outgoing.security {
                    Some(SubmissionSecurity::ImplicitTls) | None => Security::Tls,
                    Some(SubmissionSecurity::StartTls) => Security::StartTls,
                    Some(SubmissionSecurity::Plain) => Security::None,
                };
                form.smtp_port = outgoing
                    .port
                    .unwrap_or_else(|| crate::form::smtp_default_port(form.smtp_security))
                    .to_string();
                form.smtp_username = outgoing
                    .username
                    .clone()
                    .unwrap_or_else(|| settings.username.clone());
            }
        }
        form
    }

    /// The settings the form describes, keeping what it doesn't show (the
    /// outgoing hello name; a JMAP account's user name and sending).
    pub fn settings(&self, form: &AccountFormValues) -> Result<ServerSettings> {
        let stored = &self.servers.settings;
        let mut form = form.clone();
        form.protocol = self.servers.protocol;
        let (endpoint, username, mut outgoing) = server_settings(&form, &stored.username)?;
        match self.servers.protocol {
            ProtocolKind::Imap => outgoing.hello_name.clone_from(&stored.outgoing.hello_name),
            ProtocolKind::Jmap | ProtocolKind::Proton => outgoing = stored.outgoing.clone(),
        }
        Ok(ServerSettings {
            endpoint,
            username,
            outgoing,
        })
    }

    /// Whether the account signs in with OAuth2 (through a custom OAuth
    /// service; the presets' accounts can't be edited): the connection
    /// test signs in through that service ([`oauth_sign_in`]) instead of
    /// with a password, and the form asks for none.
    pub fn uses_oauth(&self) -> bool {
        self.servers.auth == AuthKind::OAuth2
    }

    /// Whether saving the form downloads the account's mail again: the
    /// server or the user name is new ([`same_mailbox`]). `false` while
    /// the form doesn't describe settings yet.
    pub fn resets_mail(&self, form: &AccountFormValues) -> bool {
        self.settings(form).is_ok_and(|settings| {
            !same_mailbox(self.servers.protocol, &self.servers.settings, &settings)
        })
    }

    /// Whether the saved password would go somewhere it hasn't been: a new
    /// incoming server or user name, or a new outgoing server or user
    /// name. Then the password has to be typed again, so a mistyped
    /// server never receives it.
    pub fn needs_password(&self, form: &AccountFormValues) -> bool {
        if self.uses_oauth() {
            return false;
        }
        let Ok(settings) = self.settings(form) else {
            return false;
        };
        let stored = &self.servers.settings;
        let host = |host: &Option<String>| {
            host.as_deref()
                .unwrap_or_default()
                .trim_end_matches('.')
                .to_ascii_lowercase()
        };
        !same_mailbox(self.servers.protocol, stored, &settings)
            || host(&stored.outgoing.host) != host(&settings.outgoing.host)
            || stored.outgoing.username != settings.outgoing.username
    }

    /// The form's errors, beside their fields: the server fields' (as
    /// adding an account checks them), an empty user name, and the
    /// password when [`ServerEdit::needs_password`] and none was typed.
    pub fn validate(&self, form: &AccountFormValues) -> Vec<(AccountField, String)> {
        let mut form = form.clone();
        form.protocol = self.servers.protocol;
        let mut errors = validate_account_form(&form, Check::Servers);
        if form.protocol == ProtocolKind::Imap && form.imap_username.trim().is_empty() {
            errors.push((
                AccountField::ImapUsername,
                "Enter the user name the server signs you in with.".to_owned(),
            ));
        }
        if errors.is_empty() && form.password.is_empty() && self.needs_password(&form) {
            errors.push((AccountField::Password, PASSWORD_NEEDED.to_owned()));
        }
        errors
    }

    /// Why saving the form must wait, if it must: it resets the mail
    /// while a send from the account is unconfirmed ([`UNSETTLED_SEND`]),
    /// which the Outbox settles by asking the old server. Checked before
    /// the connection test; the store checks again when it saves.
    pub fn reset_blocker(&self, store: &LocalStore, form: &AccountFormValues) -> Option<String> {
        (self.resets_mail(form) && store.has_unsettled_send(self.account_id).unwrap_or(false))
            .then(|| UNSETTLED_SEND.to_owned())
    }

    /// The account as the connection test takes it, with `settings`.
    pub fn check_account(&self, settings: &ServerSettings) -> NewAccount {
        NewAccount {
            display_name: self.name.clone(),
            protocol: self.servers.protocol,
            auth: self.servers.auth,
            endpoint: settings.endpoint.clone(),
            username: settings.username.clone(),
            cache_policy: CachePolicySummary::performance_first(),
            outgoing: Some(settings.outgoing.clone()),
            identities: Vec::new(),
        }
    }
}

/// The host, port and security of a stored IMAP endpoint: an
/// `imaps://`, `imap+starttls://` or `imap://` URL, or a bare `host:port`
/// (TLS).
fn imap_endpoint(endpoint: &str) -> (String, u16, Security) {
    if let Ok(url) = url::Url::parse(endpoint)
        && let Some(host) = url.host_str()
        && let Some(security) = match url.scheme() {
            "imaps" => Some(Security::Tls),
            "imap+starttls" => Some(Security::StartTls),
            "imap" => Some(Security::None),
            _ => None,
        }
    {
        return (
            host.to_owned(),
            url.port().unwrap_or_else(|| imap_default_port(security)),
            security,
        );
    }
    match endpoint.rsplit_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok() => {
            (host.to_owned(), port.parse().unwrap_or(993), Security::Tls)
        }
        _ => (endpoint.to_owned(), 993, Security::Tls),
    }
}

/// The secret the connection test signs in with: the password typed in
/// the form, else the saved one from the keychain, in a buffer that wipes
/// it when dropped.
pub fn sign_in_secret(
    secrets: &dyn SecretStore,
    account_id: i64,
    form: &AccountFormValues,
) -> Result<Zeroizing<String>> {
    if !form.password.is_empty() {
        return Ok(Zeroizing::new(form.password.clone()));
    }
    secrets
        .get_account_secret(account_id)
        .context("Zmail could not read the saved password from the keychain. Enter the password.")
}

/// The access token the connection test signs in with for an OAuth2
/// account ([`ServerEdit::uses_oauth`]): a new one from the account's own
/// OAuth service, for its saved grant.
pub fn oauth_sign_in(
    store: &LocalStore,
    secrets: &dyn SecretStore,
    account_id: i64,
) -> Result<Zeroizing<String>> {
    let config = store
        .sync_target(account_id)
        .ok()
        .flatten()
        .and_then(|target| target.oauth2)
        .context("Zmail has no OAuth service saved for this account. Remove the account and add it again.")?;
    let refresh_token = secrets
        .get_account_secret_from_slot(account_id, SecretSlot::RefreshToken)
        .ok()
        .filter(|token| !token.is_empty())
        .context("Zmail has no saved sign-in for this account's OAuth service, so it can't sign in again to test new servers. Remove the account and add it again.")?;
    let client_secret = secrets
        .get_account_secret_from_slot(account_id, SecretSlot::ClientSecret)
        .ok()
        .filter(|secret| !secret.is_empty());
    let tokens = zmail_auth::refresh_access_token(
        &config.token_endpoint,
        &config.client_id,
        client_secret.as_ref().map(|secret| secret.as_str()),
        &refresh_token,
    )
    .context("The account's OAuth service didn't sign in again")?;
    // A service that rotates refresh tokens has spent the old one: the
    // renewed grant is kept now, whatever the test finds. It is the same
    // service and client, so nothing else changes.
    let access_token = Zeroizing::new(tokens.access_token);
    secrets
        .set_account_secret_in_slot(account_id, SecretSlot::AccessToken, &access_token)
        .context("Zmail could not keep the new access token in the keychain")?;
    if let Some(refresh_token) = tokens
        .refresh_token
        .map(Zeroizing::new)
        .filter(|token| !token.is_empty())
    {
        secrets
            .set_account_secret_in_slot(account_id, SecretSlot::RefreshToken, &refresh_token)
            .context("Zmail could not keep the new refresh token in the keychain")?;
    }
    let expires_at = tokens.expires_in.map(|lifetime| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        i64::try_from(now.saturating_add(lifetime)).unwrap_or(i64::MAX)
    });
    store
        .set_account_oauth2_expiry(account_id, expires_at)
        .context("Zmail could not record when the new access token expires")?;
    Ok(access_token)
}

/// Saves the edited settings, after the connection test passed: a new
/// password first goes to the keychain (in the account's one password
/// slot, which also covers a new user name), then the settings go to the
/// store in one transaction. When the store refuses, the old password is
/// put back, so nothing changed. Then the account reconnects: its
/// watcher drops the old connection (`SyncService::signal_wake`) and a
/// sync runs against the new server. Returns the status message.
pub fn save(
    store: &LocalStore,
    secrets: &dyn SecretStore,
    sync_service: Option<&SyncService>,
    edit: &ServerEdit,
    form: &AccountFormValues,
) -> Result<String> {
    let settings = edit.settings(form)?;
    let account_id = edit.account_id;
    let new_password = !form.password.is_empty();
    let old_password = if new_password {
        let old = secrets.get_account_secret(account_id).ok();
        secrets
            .set_account_secret(account_id, &form.password)
            .context("Zmail could not keep the new password in the keychain")?;
        old
    } else {
        None
    };
    let updated = match store.update_account_servers(account_id, &settings) {
        Ok(updated) => updated,
        Err(error) => {
            if new_password {
                let _ = match &old_password {
                    Some(old) => secrets.set_account_secret(account_id, old.as_str()),
                    None => secrets.delete_account_secret(account_id),
                };
            }
            return Err(error.context("Zmail could not save the server settings"));
        }
    };
    if let Some(sync_service) = sync_service {
        // Every watcher reconnects, this account's to the new server.
        sync_service.signal_wake();
        sync_service.request_sync(account_id);
        let _ = sync_service.sync_watchers();
        if new_password {
            let _ = sync_service.retry_refused_sends(account_id);
        }
    }
    Ok(if updated.mail_reset {
        format!(
            "Server settings saved. Zmail is downloading {}'s mail again from the new server.",
            edit.name
        )
    } else {
        format!("Server settings saved. {} is syncing.", edit.name)
    })
}

#[cfg(test)]
#[path = "servers_tests.rs"]
mod tests;
