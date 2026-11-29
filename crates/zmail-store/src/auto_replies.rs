//! Each account's automatic reply as its server last gave it (#138): the
//! JMAP `VacationResponse` a sync reads, and what the server holds after
//! the user changes it in Zmail. Settings, the sidebar and the terminal
//! UI read it from here, so they show it without asking the server. No
//! row means none is known: the account's server doesn't offer one, or
//! the account is not a JMAP account.

use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, Row, params};
use zmail_core::auto_reply::AutoReply;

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

    /// Records the account's automatic reply as its server gives it,
    /// replacing what was recorded; `None` when the server offers none.
    pub fn record_auto_reply(&self, account_id: i64, reply: Option<&AutoReply>) -> Result<()> {
        let conn = self.connection()?;
        match reply {
            Some(reply) => conn.execute(
                &format!(
                    "INSERT INTO account_auto_replies(account_id, {COLUMNS}) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                     ON CONFLICT(account_id) DO UPDATE SET \
                     enabled = excluded.enabled, from_date = excluded.from_date, \
                     to_date = excluded.to_date, subject = excluded.subject, \
                     text_body = excluded.text_body, html_body = excluded.html_body, \
                     updated_at = CURRENT_TIMESTAMP"
                ),
                params![
                    account_id,
                    reply.enabled,
                    reply.from_date,
                    reply.to_date,
                    reply.subject,
                    reply.text_body,
                    reply.html_body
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
