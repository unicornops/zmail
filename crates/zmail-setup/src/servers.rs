//! Editing a stored account's server settings (#469). Not written yet:
//! the API the tests drive, doing nothing.

use anyhow::{Result, bail};
use zmail_core::{CachePolicySummary, NewAccount};
use zmail_security::{SecretStore, Zeroizing};
use zmail_store::{AccountServers, LocalStore, ServerSettings};
use zmail_sync::SyncService;

use crate::form::{AccountField, AccountFormValues};

/// The action's name.
pub const ACTION: &str = "Edit server settings";
/// The error on the password when the saved one would go somewhere new.
pub const PASSWORD_NEEDED: &str = "";
/// The warning's title when the change downloads the mail again.
pub const RESET_TITLE: &str = "";

/// Why the account's servers can't be edited, if they can't.
pub fn edit_blocker(_store: &LocalStore, _account_id: i64) -> Option<String> {
    None
}

/// A stored account whose server settings are being edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEdit {
    /// The account.
    pub account_id: i64,
    /// Its name.
    pub name: String,
    /// Its settings as stored.
    pub servers: AccountServers,
}

impl ServerEdit {
    /// Starts editing `account_id`'s servers.
    pub fn open(_store: &LocalStore, _account_id: i64) -> Result<Self, String> {
        Err("not written yet".to_owned())
    }

    /// The manual form filled with the stored settings.
    pub fn form(&self) -> AccountFormValues {
        AccountFormValues::default()
    }

    /// The settings the form describes.
    pub fn settings(&self, _form: &AccountFormValues) -> Result<ServerSettings> {
        bail!("not written yet")
    }

    /// Whether saving the form downloads the account's mail again.
    pub fn resets_mail(&self, _form: &AccountFormValues) -> bool {
        false
    }

    /// Whether the saved password would go somewhere it hasn't been.
    pub fn needs_password(&self, _form: &AccountFormValues) -> bool {
        false
    }

    /// The form's errors.
    pub fn validate(&self, _form: &AccountFormValues) -> Vec<(AccountField, String)> {
        Vec::new()
    }

    /// The account as the connection test takes it.
    pub fn check_account(&self, settings: &ServerSettings) -> NewAccount {
        NewAccount {
            display_name: self.name.clone(),
            protocol: self.servers.protocol,
            auth: self.servers.auth,
            endpoint: settings.endpoint.clone(),
            username: settings.username.clone(),
            cache_policy: CachePolicySummary::performance_first(),
            outgoing: None,
            identities: Vec::new(),
        }
    }
}

/// The secret the connection test signs in with.
pub fn sign_in_secret(
    _secrets: &dyn SecretStore,
    _account_id: i64,
    _form: &AccountFormValues,
) -> Result<Zeroizing<String>> {
    bail!("not written yet")
}

/// Saves the edited settings.
pub fn save(
    _store: &LocalStore,
    _secrets: &dyn SecretStore,
    _sync_service: Option<&SyncService>,
    _edit: &ServerEdit,
    _form: &AccountFormValues,
) -> Result<String> {
    Ok(String::new())
}

#[cfg(test)]
#[path = "servers_tests.rs"]
mod tests;
