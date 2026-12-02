//! An account's server settings: reading them, and changing them in place
//! (#469), so a new server, port, security choice or user name doesn't
//! mean removing the account and adding it again.
//!
//! [`LocalStore::account_servers`] reads the incoming endpoint, the user
//! name and the outgoing (SMTP) settings; [`LocalStore::update_account_servers`]
//! writes new ones in one transaction, with whatever the change voids.
//!
//! # Which sync state a change resets
//!
//! Synced mail is matched to the server by mailbox name and remote id
//! (an IMAP UID, a JMAP id), which are only unique on one server for one
//! login. Mail from two mailboxes must never mix, so the rule is
//! [`same_mailbox`]:
//!
//! - **The same mailbox**: the incoming server's host (compared without
//!   case) and, for JMAP, the session URL's path, and the user name are
//!   unchanged. Only the port, the security (TLS, STARTTLS, none, or
//!   `http`/`https` for JMAP) or the outgoing server changed. Nothing is
//!   reset: the account keeps its mail, its sync checkpoint and its
//!   queued changes, and the next sync carries on from where it was.
//! - **Possibly another mailbox**: the host, the JMAP path or the user
//!   name changed (a protocol change is never offered). Everything synced
//!   from the old server goes, in the same transaction as the new
//!   settings: its folders, conversations, messages, downloaded bodies and
//!   attachments and their search index entries; the sync checkpoint and
//!   status; the changes still queued for the old server (they name its
//!   remote ids); the links from identities to the old JMAP server's
//!   identities, and the server identities hidden there; and each draft's
//!   pointer to the message it answers on the old server (its
//!   `In-Reply-To` and `References` stay). The next sync downloads the
//!   new server's mail from scratch. What exists only on this computer
//!   stays: the identities themselves, drafts, the Outbox, address
//!   history and remote content choices.
//!
//! A change that resets the mail waits while a send from the account is
//! unconfirmed (it may have gone, [`LocalStore::has_unsettled_send`]):
//! the Outbox settles such a send by asking the account's server whether
//! it went, and a new server, which never saw it, would answer no and the
//! message would go twice. A new port or security choice keeps the same
//! server, so it is allowed. Refused with [`UNSETTLED_SEND`].
//!
//! A host that merely moved (`imap.old.example` renamed to
//! `imap.new.example` for the same mailbox) is downloaded again. That
//! costs time, never correctness; keeping the mail would bet on two
//! servers numbering their messages the same way.
//!
//! A sync that started before the change and finishes after it would
//! write the old server's mail into the account; it writes its snapshot
//! with [`LocalStore::replace_account_snapshot_from`], which refuses once
//! the account's server is no longer the one the sync read.

use std::{fs, path::Path};

use anyhow::{Context as _, Result, bail};
use rusqlite::{OptionalExtension as _, Transaction, TransactionBehavior, params};
use zmail_core::{
    AuthKind, MailboxSelection, OutboxJobState, OutgoingConfig, ProtocolKind, SubmissionSecurity,
    SyncPhase,
};

use crate::{
    LocalStore, OutgoingRow, auth_kind_from_db, flush_search_index, load_ui_preferences,
    outgoing_from_row, protocol_from_db, store_ui_preferences,
};

/// Why a change that resets the mail waits: a send from the account may
/// have gone, and only the old server can tell (#469).
pub const UNSETTLED_SEND: &str = "A message from this account may have been sent but Zmail hasn't confirmed it yet. Try again once the Outbox has settled it.";

/// An account's server settings as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountServers {
    /// The account's protocol, which a change keeps.
    pub protocol: ProtocolKind,
    /// How it signs in, which a change keeps.
    pub auth: AuthKind,
    /// The incoming server and the outgoing one.
    pub settings: ServerSettings,
}

/// The server settings a change writes: the incoming endpoint (an IMAP
/// URL such as `imaps://imap.example.com:993`, or the JMAP session URL),
/// the user name, and the outgoing settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSettings {
    /// The incoming endpoint.
    pub endpoint: String,
    /// The user name the incoming server signs in with.
    pub username: String,
    /// The outgoing settings (SMTP for IMAP accounts; JMAP accounts send
    /// through their session).
    pub outgoing: OutgoingConfig,
}

/// What [`LocalStore::update_account_servers`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServersUpdated {
    /// The change may point at another mailbox, so the mail synced from
    /// the old server was removed and downloads again (see the module
    /// documentation).
    pub mail_reset: bool,
}

/// Whether `before` and `after` sign in to the same mailbox, so the mail
/// synced with `before` stays (the module documentation has the rule).
///
/// The same host (without case, and without a trailing dot), the same
/// JMAP path and query, and the same user name (exactly: a server may
/// tell `Jane` and `jane` apart) mean the same mailbox; the port and the
/// security don't count, nor do the outgoing settings. An endpoint that
/// can't be read is compared whole, so any change to it counts.
pub fn same_mailbox(
    protocol: ProtocolKind,
    before: &ServerSettings,
    after: &ServerSettings,
) -> bool {
    same_login(
        protocol,
        (&before.endpoint, &before.username),
        (&after.endpoint, &after.username),
    )
}

/// [`same_mailbox`] for two `(endpoint, username)` pairs.
pub(crate) fn same_login(
    protocol: ProtocolKind,
    (before_endpoint, before_username): (&str, &str),
    (after_endpoint, after_username): (&str, &str),
) -> bool {
    before_username == after_username
        && mailbox_location(protocol, before_endpoint) == mailbox_location(protocol, after_endpoint)
}

/// Where an endpoint's mailbox is: its host, and for JMAP the session
/// URL's path and query, or the whole endpoint when it can't be read.
fn mailbox_location(protocol: ProtocolKind, endpoint: &str) -> String {
    let endpoint = endpoint.trim();
    // A bare `host:port` (older accounts) parses as a URL whose scheme is
    // the host, so it is read again as an IMAP URL.
    let url = url::Url::parse(endpoint)
        .ok()
        .filter(|url| url.host_str().is_some())
        .or_else(|| url::Url::parse(&format!("imaps://{endpoint}")).ok())
        .filter(|url| url.host_str().is_some());
    let Some(url) = url else {
        return endpoint.to_owned();
    };
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    match protocol {
        ProtocolKind::Jmap => format!(
            "{host}{}{}",
            url.path(),
            url.query()
                .map(|query| format!("?{query}"))
                .unwrap_or_default()
        ),
        ProtocolKind::Imap | ProtocolKind::Proton => host,
    }
}

impl LocalStore {
    /// Whether a send from the account may have gone without Zmail
    /// knowing (an Outbox job marked unconfirmed, not yet settled as
    /// sent): the Outbox settles it by asking the account's server.
    pub fn has_unsettled_send(&self, account_id: i64) -> Result<bool> {
        let conn = self.connection()?;
        unsettled_send(&conn, account_id)
    }

    /// The account's server settings, or `None` when there is no such
    /// account.
    pub fn account_servers(&self, account_id: i64) -> Result<Option<AccountServers>> {
        let conn = self.connection()?;
        let row = conn
            .query_row(
                r#"
                SELECT protocol_kind, auth_kind, endpoint, username,
                       submission_kind, submission_host, submission_port,
                       submission_security, submission_username, submission_hello_name
                FROM accounts WHERE id = ?1
                "#,
                params![account_id],
                |row| {
                    Ok((
                        protocol_from_db(row.get::<_, String>(0)?)?,
                        auth_kind_from_db(row.get::<_, String>(1)?)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        OutgoingRow {
                            kind: row.get(4)?,
                            host: row.get(5)?,
                            port: row.get(6)?,
                            security: row.get(7)?,
                            submission_username: row.get(8)?,
                            hello_name: row.get(9)?,
                        },
                    ))
                },
            )
            .optional()
            .context("failed to read the account's server settings")?;
        let Some((protocol, auth, endpoint, username, outgoing)) = row else {
            return Ok(None);
        };
        let outgoing = outgoing_from_row(protocol, &endpoint, &username, outgoing)?;
        Ok(Some(AccountServers {
            protocol,
            auth,
            settings: ServerSettings {
                endpoint,
                username,
                outgoing,
            },
        }))
    }

    /// Replaces the account's server settings, in one transaction with
    /// what the change voids: when [`same_mailbox`] says the new settings
    /// may sign in to another mailbox, the mail synced from the old one
    /// goes too (the module documentation lists what goes and what
    /// stays). Any failure leaves the account as it was.
    ///
    /// Refused for a Proton account (its servers are Proton's), while
    /// one of the account's messages is being sent, and, for a change
    /// that resets the mail, while a send is unconfirmed
    /// ([`UNSETTLED_SEND`]). The caller tests the
    /// new settings first (`zmail_setup::check`).
    pub fn update_account_servers(
        &self,
        account_id: i64,
        settings: &ServerSettings,
    ) -> Result<ServersUpdated> {
        let mut conn = self.connection()?;
        let transaction = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("failed to begin changing the account's servers")?;
        let current = transaction
            .query_row(
                "SELECT protocol_kind, endpoint, username FROM accounts WHERE id = ?1",
                params![account_id],
                |row| {
                    Ok((
                        protocol_from_db(row.get::<_, String>(0)?)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .context("failed to read the account's server settings")?;
        let Some((protocol, endpoint, username)) = current else {
            bail!("account {account_id} does not exist");
        };
        if protocol == ProtocolKind::Proton {
            bail!("A Proton Mail account connects to Proton's own servers, which can't be changed");
        }
        let sending: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM outbox_jobs WHERE account_id = ?1 AND state = ?2)",
            params![account_id, OutboxJobState::Sending.as_str()],
            |row| row.get(0),
        )?;
        if sending {
            bail!("A message from this account is being sent. Try again once it has gone.");
        }
        let before = ServerSettings {
            endpoint,
            username,
            outgoing: settings.outgoing.clone(),
        };
        let mail_reset = !same_mailbox(protocol, &before, settings);
        if mail_reset && unsettled_send(&transaction, account_id)? {
            bail!(UNSETTLED_SEND);
        }

        let outgoing = &settings.outgoing;
        transaction
            .execute(
                r#"
                UPDATE accounts SET
                    endpoint = ?2,
                    username = ?3,
                    submission_kind = ?4,
                    submission_host = ?5,
                    submission_port = ?6,
                    submission_security = ?7,
                    submission_username = ?8,
                    submission_hello_name = ?9,
                    updated_at = CURRENT_TIMESTAMP
                WHERE id = ?1
                "#,
                params![
                    account_id,
                    settings.endpoint,
                    settings.username,
                    outgoing.kind.as_str(),
                    outgoing.host,
                    outgoing.port.map(i64::from),
                    outgoing.security.map(SubmissionSecurity::as_str),
                    outgoing.username,
                    outgoing.hello_name,
                ],
            )
            .context("failed to save the account's server settings")?;

        let attachments = if mail_reset {
            forget_synced_mail(&transaction, account_id)?
        } else {
            Vec::new()
        };
        transaction
            .commit()
            .context("failed to commit the account's server settings")?;

        // The rows are gone; a file that can't be removed now is only disk
        // space, so it doesn't fail the change.
        self.remove_unused_attachment_files(&attachments);
        Ok(ServersUpdated { mail_reset })
    }

    /// Removes the attachment files of `paths` (relative to the store's
    /// attachment folder) that no stored message uses any more. `paths`
    /// pairs each with whether it was still used when its rows went.
    pub(crate) fn remove_unused_attachment_files(&self, paths: &[(String, bool)]) {
        let storage = self.attachment_storage_dir();
        for (path, used) in paths {
            let relative = Path::new(path);
            let contained = relative
                .components()
                .all(|component| matches!(component, std::path::Component::Normal(_)));
            if !used && contained {
                let _ = fs::remove_file(storage.join(relative));
            }
        }
    }
}

/// Whether one of the account's Outbox jobs may have been sent without
/// Zmail knowing, and isn't settled yet.
fn unsettled_send(conn: &rusqlite::Connection, account_id: i64) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM outbox_jobs WHERE account_id = ?1 \
         AND send_unconfirmed = 1 AND state != ?2)",
        params![account_id, OutboxJobState::Sent.as_str()],
        |row| row.get(0),
    )
    .context("failed to look for unconfirmed sends")
}

/// Removes what an account synced from its old server (the module
/// documentation lists it), inside the transaction that changes the
/// server. Returns the attachment files the removed messages had, each
/// with whether another message still uses it, for removing after the
/// commit.
fn forget_synced_mail(
    transaction: &Transaction<'_>,
    account_id: i64,
) -> Result<Vec<(String, bool)>> {
    let attachments = {
        let mut statement = transaction.prepare(
            r#"
            SELECT DISTINCT a.storage_path
            FROM message_attachments a
            JOIN messages m ON m.id = a.message_id
            JOIN threads t ON t.id = m.thread_id
            JOIN mailboxes b ON b.id = t.mailbox_id
            WHERE b.account_id = ?1
            "#,
        )?;
        let rows = statement.query_map(params![account_id], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("failed to list the account's stored attachments")?
    };
    // Folders take their conversations, messages, attachment rows and
    // server search hits with them.
    transaction
        .execute(
            "DELETE FROM mailboxes WHERE account_id = ?1",
            params![account_id],
        )
        .context("failed to remove the mail synced from the old server")?;
    // The address history counted that mail: the first sync from the new
    // server rebuilds it.
    crate::address_history::mark_stale(transaction, account_id)?;
    transaction
        .execute(
            "DELETE FROM pending_ops WHERE account_id = ?1",
            params![account_id],
        )
        .context("failed to drop the changes queued for the old server")?;
    transaction
        .execute(
            r#"
            UPDATE sync_state SET
                phase = ?2,
                detail = 'Server settings changed; downloading the mail again',
                checkpoint = NULL,
                last_attempt_at = NULL,
                last_success_at = NULL,
                last_error_at = NULL,
                last_error_message = NULL,
                failure_count = 0
            WHERE account_id = ?1
            "#,
            params![account_id, SyncPhase::Idle.as_str()],
        )
        .context("failed to reset the account's sync status")?;
    transaction
        .execute(
            r#"
            UPDATE identities SET
                server_id = NULL,
                server_name = NULL,
                server_reply_to = NULL,
                server_signature = NULL,
                server_state = '',
                server_may_delete = 0
            WHERE account_id = ?1
            "#,
            params![account_id],
        )
        .context("failed to unlink the identities from the old server")?;
    transaction
        .execute(
            "DELETE FROM hidden_identities WHERE account_id = ?1",
            params![account_id],
        )
        .context("failed to forget the identities hidden on the old server")?;
    transaction
        .execute(
            "DELETE FROM account_auto_replies WHERE account_id = ?1",
            params![account_id],
        )
        .context("failed to forget the old server's automatic reply")?;
    transaction
        .execute(
            "UPDATE drafts SET parent_mailbox = NULL, parent_remote_id = NULL, \
             threading_pending = 0 WHERE account_id = ?1",
            params![account_id],
        )
        .context("failed to unlink the drafts from the old server's messages")?;
    flush_search_index(transaction)?;
    // The last open folder was one of the old server's.
    let mut preferences = load_ui_preferences(transaction)?;
    if let Some(MailboxSelection::Mailbox {
        account_id: last, ..
    }) = preferences.last_mailbox
        && last == account_id
    {
        preferences.last_mailbox = None;
        store_ui_preferences(transaction, &preferences)?;
    }
    let mut checked = Vec::with_capacity(attachments.len());
    for path in attachments {
        let used: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM message_attachments WHERE storage_path = ?1)",
            params![path],
            |row| row.get(0),
        )?;
        checked.push((path, used));
    }
    Ok(checked)
}

#[cfg(test)]
#[path = "servers_tests.rs"]
mod tests;
