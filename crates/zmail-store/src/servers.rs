//! An account's server settings (#469). Not written yet: the API the tests
//! drive, doing nothing.

use anyhow::Result;
use zmail_core::{AuthKind, OutgoingConfig, ProtocolKind};

use crate::LocalStore;

/// An account's server settings as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountServers {
    /// The account's protocol.
    pub protocol: ProtocolKind,
    /// How it signs in.
    pub auth: AuthKind,
    /// The incoming server and the outgoing one.
    pub settings: ServerSettings,
}

/// The server settings a change writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSettings {
    /// The incoming endpoint.
    pub endpoint: String,
    /// The user name.
    pub username: String,
    /// The outgoing settings.
    pub outgoing: OutgoingConfig,
}

/// What [`LocalStore::update_account_servers`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServersUpdated {
    /// The mail synced from the old server was removed.
    pub mail_reset: bool,
}

/// Whether two settings sign in to the same mailbox.
pub fn same_mailbox(_: ProtocolKind, _: &ServerSettings, _: &ServerSettings) -> bool {
    true
}

impl LocalStore {
    /// The account's server settings.
    pub fn account_servers(&self, account_id: i64) -> Result<Option<AccountServers>> {
        Ok(self.sync_target(account_id)?.map(|target| AccountServers {
            protocol: target.protocol,
            auth: target.auth,
            settings: ServerSettings {
                endpoint: target.endpoint,
                username: target.username,
                outgoing: OutgoingConfig::jmap_default(),
            },
        }))
    }

    /// Replaces the account's server settings.
    pub fn update_account_servers(
        &self,
        _account_id: i64,
        _settings: &ServerSettings,
    ) -> Result<ServersUpdated> {
        Ok(ServersUpdated { mail_reset: false })
    }
}

#[cfg(test)]
#[path = "servers_tests.rs"]
mod tests;
