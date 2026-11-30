//! Each account's automatic reply as its server last gave it (#138): the
//! JMAP `VacationResponse` a sync reads, and what the server holds after
//! the user changes it in Zmail. Settings, the sidebar and the terminal
//! UI read it from here, so they show it without asking the server. For
//! an IMAP account it is Zmail's own Sieve script as the account's
//! ManageSieve server holds it, with what that server allows
//! ([`AutoReplyLimits`], migration 0045). No row means none is known:
//! the account's server doesn't offer one, or the account is a Proton
//! account.

use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, Row, params};
use zmail_core::auto_reply::{AutoReply, AutoReplyLimits};

use crate::LocalStore;

pub(crate) const AUTO_REPLIES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS account_auto_replies (
    account_id INTEGER PRIMARY KEY,
    enabled INTEGER NOT NULL,
    from_date TEXT,
    to_date TEXT,
    subject TEXT,
    text_body TEXT,
    html_body TEXT,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    FOREIGN KEY(account_id) REFERENCES accounts(id) ON DELETE CASCADE
);
"#;

/// What a Sieve server allows, beside the reply (#138, IMAP accounts).
pub(crate) const AUTO_REPLY_LIMITS_SCHEMA: &str = r#"
ALTER TABLE account_auto_replies ADD COLUMN no_days INTEGER NOT NULL DEFAULT 0;
ALTER TABLE account_auto_replies ADD COLUMN own_filters INTEGER NOT NULL DEFAULT 0;
"#;

const COLUMNS: &str = "enabled, from_date, to_date, subject, text_body, html_body";

fn auto_reply(row: &Row<'_>, first: usize) -> rusqlite::Result<AutoReply> {
    Ok(AutoReply {
        enabled: row.get(first)?,
        from_date: row.get(first + 1)?,
        to_date: row.get(first + 2)?,
        subject: row.get(first + 3)?,
        text_body: row.get(first + 4)?,
        html_body: row.get(first + 5)?,
    })
}

impl LocalStore {
    /// The account's automatic reply as its server last gave it, if one
    /// is known.
    pub fn auto_reply(&self, account_id: i64) -> Result<Option<AutoReply>> {
        self.connection()?
            .query_row(
                &format!("SELECT {COLUMNS} FROM account_auto_replies WHERE account_id = ?1"),
                params![account_id],
                |row| auto_reply(row, 0),
            )
            .optional()
            .context("failed to load the automatic reply")
    }

    /// Every known automatic reply, by account id.
    pub fn auto_replies(&self) -> Result<Vec<(i64, AutoReply)>> {
        let conn = self.connection()?;
        let mut statement = conn.prepare(&format!(
            "SELECT account_id, {COLUMNS} FROM account_auto_replies ORDER BY account_id"
        ))?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, auto_reply(row, 1)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("failed to load the automatic replies")
    }

    /// What the account's server allows Zmail to do with its automatic
    /// reply; none when no reply is known.
    pub fn auto_reply_limits(&self, account_id: i64) -> Result<AutoReplyLimits> {
        let limits = self
            .connection()?
            .query_row(
                "SELECT no_days, own_filters FROM account_auto_replies WHERE account_id = ?1",
                params![account_id],
                |row| {
                    Ok(AutoReplyLimits {
                        no_days: row.get(0)?,
                        own_filters: row.get(1)?,
                    })
                },
            )
            .optional()
            .context("failed to load what the server allows for automatic replies")?;
        Ok(limits.unwrap_or_default())
    }

    /// Records the account's automatic reply as its server gives it,
    /// replacing what was recorded; `None` when the server offers none.
    /// The reply has no limits (a JMAP server's).
    pub fn record_auto_reply(&self, account_id: i64, reply: Option<&AutoReply>) -> Result<()> {
        self.record_auto_reply_with_limits(account_id, reply, AutoReplyLimits::default())
    }

    /// [`record_auto_reply`](Self::record_auto_reply) with what the
    /// server allows (a Sieve server's).
    pub fn record_auto_reply_with_limits(
        &self,
        account_id: i64,
        reply: Option<&AutoReply>,
        limits: AutoReplyLimits,
    ) -> Result<()> {
        let conn = self.connection()?;
        match reply {
            Some(reply) => conn.execute(
                &format!(
                    "INSERT INTO account_auto_replies(account_id, {COLUMNS}, no_days, own_filters) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
                     ON CONFLICT(account_id) DO UPDATE SET \
                     enabled = excluded.enabled, from_date = excluded.from_date, \
                     to_date = excluded.to_date, subject = excluded.subject, \
                     text_body = excluded.text_body, html_body = excluded.html_body, \
                     no_days = excluded.no_days, own_filters = excluded.own_filters, \
                     updated_at = CURRENT_TIMESTAMP"
                ),
                params![
                    account_id,
                    reply.enabled,
                    reply.from_date,
                    reply.to_date,
                    reply.subject,
                    reply.text_body,
                    reply.html_body,
                    limits.no_days,
                    limits.own_filters
                ],
            ),
            None => conn.execute(
                "DELETE FROM account_auto_replies WHERE account_id = ?1",
                params![account_id],
            ),
        }
        .context("failed to record the automatic reply")?;
        Ok(())
    }
}
