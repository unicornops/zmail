//! Snoozed conversations (#138, ADR 0011).
//!
//! Snoozing moves a conversation into its account's Snoozed folder (the
//! mailbox whose role is `snoozed`: IMAP's `\Snoozed` attribute or JMAP's
//! `snoozed` role, RFC 9979, else a folder named "Snoozed") with the move
//! queued for the server like any other, and records here when it comes
//! back. Waking it marks its newest message unread and moves it back to
//! the Inbox, again through the write-back queue, so the mail is on the
//! server in one folder or the other at every step and nothing is ever
//! deleted.
//!
//! The wake time has no portable place on the server, so it is kept in
//! this store only. A snooze is recorded by the conversation's remote
//! thread id within its account, which stays the same when the
//! conversation moves between folders and is synced again; the local
//! conversation row may not. Another device sees the conversation in the
//! Snoozed folder with no wake time of its own: it lists it as snoozed
//! elsewhere and leaves it there until it is woken here or unsnoozed by
//! hand.

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::{
    LocalStore, ThreadBatch, mailbox_id_by_role,
    thread_changes::{move_thread, restore_message_flag_states, thread_state},
};

/// The role of the folder snoozed conversations wait in.
pub const SNOOZED_ROLE: &str = "snoozed";

/// Migration 0042: when each snoozed conversation comes back.
pub(crate) const SNOOZES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS snoozes (
    account_id INTEGER NOT NULL,
    remote_thread_id TEXT NOT NULL,
    wake_at TEXT NOT NULL,
    snoozed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (account_id, remote_thread_id),
    FOREIGN KEY(account_id) REFERENCES accounts(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_snoozes_wake ON snoozes(wake_at);
"#;

/// A conversation woken by [`LocalStore::wake_due_snoozes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WokenSnooze {
    /// The account it belongs to.
    pub account_id: i64,
    /// The conversation, now in the Inbox.
    pub thread_id: i64,
}

impl LocalStore {
    /// The account's Snoozed folder, if it has one.
    pub fn snoozed_mailbox_id(&self, account_id: i64) -> Result<Option<i64>> {
        self.mailbox_id_by_role(account_id, SNOOZED_ROLE)
    }

    /// When each of `thread_ids` that is snoozed here comes back, as the
    /// stored UTC timestamp. Conversations outside the Snoozed folder
    /// (the Sent copy of a snoozed conversation, say), and those snoozed
    /// on another device (in the folder with no time recorded here), are
    /// left out.
    pub fn snooze_wake_times(&self, thread_ids: &[i64]) -> Result<HashMap<i64, String>> {
        let conn = self.connection()?;
        let mut statement = conn.prepare_cached(
            r#"
            SELECT snoozes.wake_at
            FROM threads
            JOIN mailboxes ON mailboxes.id = threads.mailbox_id
            JOIN snoozes ON snoozes.account_id = mailboxes.account_id
                        AND snoozes.remote_thread_id = threads.remote_thread_id
            WHERE threads.id = ?1 AND lower(mailboxes.role) = ?2
            "#,
        )?;
        let mut times = HashMap::new();
        for &thread_id in thread_ids {
            let wake_at = statement
                .query_row(params![thread_id, SNOOZED_ROLE], |row| {
                    row.get::<_, String>(0)
                })
                .optional()
                .context("failed to load a snooze time")?;
            if let Some(wake_at) = wake_at {
                times.insert(thread_id, wake_at);
            }
        }
        Ok(times)
    }

    /// The earliest recorded wake time, so a timer can sleep until then.
    pub fn next_snooze_wake(&self) -> Result<Option<String>> {
        let conn = self.connection()?;
        conn.query_row("SELECT MIN(wake_at) FROM snoozes", [], |row| row.get(0))
            .context("failed to load the next snooze time")
    }

    /// Wakes every snooze due at `now` (a UTC timestamp as
    /// [`zmail_core::time::Stamp::format_utc`] writes it), of `account_id`
    /// only when given: each conversation it finds in its account's
    /// Snoozed folder has its newest message marked unread and moves to
    /// the Inbox, with both changes queued for the server, and the snooze
    /// is forgotten. A conversation no longer in the Snoozed folder (moved
    /// out by hand, or unsnoozed on another device) is left where it is.
    ///
    /// A snooze whose account has no Inbox stays recorded, to be tried
    /// again; nothing is lost either way.
    pub fn wake_due_snoozes(&self, now: &str, account_id: Option<i64>) -> Result<Vec<WokenSnooze>> {
        let mut conn = self.connection()?;
        let transaction = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("failed to begin waking snoozed conversations")?;
        let due = {
            let mut statement = transaction.prepare(
                r#"
                SELECT account_id, remote_thread_id
                FROM snoozes
                WHERE wake_at <= ?1 AND (?2 IS NULL OR account_id = ?2)
                ORDER BY wake_at ASC
                "#,
            )?;
            statement
                .query_map(params![now, account_id], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
                .context("failed to load the snoozes that are due")?
        };
        let mut woken = Vec::new();
        for (account_id, remote_thread_id) in due {
            let Some(inbox) = mailbox_id_by_role(&transaction, account_id, "inbox")? else {
                continue;
            };
            for thread_id in snoozed_threads(&transaction, account_id, &remote_thread_id)? {
                wake_thread(&transaction, thread_id, inbox)?;
                woken.push(WokenSnooze {
                    account_id,
                    thread_id,
                });
            }
            forget(&transaction, account_id, &remote_thread_id)?;
        }
        transaction
            .commit()
            .context("failed to save the woken conversations")?;
        Ok(woken)
    }
}

impl ThreadBatch<'_> {
    /// Snoozes the conversation until `wake_at` (a UTC timestamp as
    /// [`zmail_core::time::Stamp::format_utc`] writes it): moves it to
    /// its account's Snoozed folder, queuing the move for the server, and
    /// records when it comes back. A conversation already in the Snoozed
    /// folder only has its time changed.
    ///
    /// Fails, changing nothing, when the account has no Snoozed folder or
    /// the conversation has no remote thread id to record it by.
    pub fn snooze_thread(&self, thread_id: i64, wake_at: &str) -> Result<()> {
        self.atomic(|transaction| {
            let Some((account_id, remote_thread_id)) = thread_key(transaction, thread_id)? else {
                return Ok(());
            };
            let Some(snoozed) = mailbox_id_by_role(transaction, account_id, SNOOZED_ROLE)? else {
                bail!("This account has no Snoozed folder.");
            };
            move_thread(transaction, thread_id, snoozed)?;
            record(transaction, account_id, &remote_thread_id, wake_at)
        })
    }

    /// Unsnoozes the conversation: forgets its wake time and, when it is
    /// in its account's Snoozed folder, moves it to the Inbox (queued for
    /// the server) as it is, read or not.
    pub fn unsnooze_thread(&self, thread_id: i64) -> Result<()> {
        self.atomic(|transaction| {
            let Some((account_id, remote_thread_id)) = thread_key(transaction, thread_id)? else {
                return Ok(());
            };
            forget(transaction, account_id, &remote_thread_id)?;
            let Some(state) = thread_state(transaction, thread_id)? else {
                return Ok(());
            };
            if mailbox_id_by_role(transaction, account_id, SNOOZED_ROLE)? != Some(state.mailbox_id)
            {
                return Ok(());
            }
            let Some(inbox) = mailbox_id_by_role(transaction, account_id, "inbox")? else {
                bail!("This account has no Inbox to put the conversation back in.");
            };
            move_thread(transaction, thread_id, inbox)
        })
    }

    /// When the conversation comes back, if it is snoozed here.
    pub fn snooze_wake_time(&self, thread_id: i64) -> Result<Option<String>> {
        let Some((account_id, remote_thread_id)) = thread_key(&self.transaction, thread_id)? else {
            return Ok(None);
        };
        wake_time(&self.transaction, account_id, &remote_thread_id)
    }

    /// Puts a conversation back as it was before a snooze change, for
    /// undo: in `mailbox_id`, and snoozed until `wake_at` or not snoozed
    /// at all.
    pub fn restore_snooze(
        &self,
        thread_id: i64,
        mailbox_id: i64,
        wake_at: Option<&str>,
    ) -> Result<()> {
        self.atomic(|transaction| {
            let Some((account_id, remote_thread_id)) = thread_key(transaction, thread_id)? else {
                return Ok(());
            };
            move_thread(transaction, thread_id, mailbox_id)?;
            match wake_at {
                Some(wake_at) => record(transaction, account_id, &remote_thread_id, wake_at),
                None => forget(transaction, account_id, &remote_thread_id),
            }
        })
    }
}

/// A conversation's account and remote thread id, which a snooze is
/// recorded by; `None` when the conversation is gone.
fn thread_key(conn: &Connection, thread_id: i64) -> Result<Option<(i64, String)>> {
    let Some((account_id, remote_thread_id)) = conn
        .query_row(
            r#"
            SELECT mailboxes.account_id, threads.remote_thread_id
            FROM threads
            JOIN mailboxes ON mailboxes.id = threads.mailbox_id
            WHERE threads.id = ?1
            "#,
            params![thread_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .optional()
        .context("failed to load the conversation")?
    else {
        return Ok(None);
    };
    match remote_thread_id.filter(|id| !id.is_empty()) {
        Some(remote_thread_id) => Ok(Some((account_id, remote_thread_id))),
        None => bail!("This conversation can't be snoozed until it has synced."),
    }
}

fn wake_time(conn: &Connection, account_id: i64, remote_thread_id: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT wake_at FROM snoozes WHERE account_id = ?1 AND remote_thread_id = ?2",
        params![account_id, remote_thread_id],
        |row| row.get(0),
    )
    .optional()
    .context("failed to load a snooze time")
}

fn record(
    transaction: &Transaction<'_>,
    account_id: i64,
    remote_thread_id: &str,
    wake_at: &str,
) -> Result<()> {
    transaction
        .execute(
            r#"
            INSERT INTO snoozes(account_id, remote_thread_id, wake_at)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(account_id, remote_thread_id) DO UPDATE SET
                wake_at = excluded.wake_at,
                snoozed_at = CURRENT_TIMESTAMP
            "#,
            params![account_id, remote_thread_id, wake_at],
        )
        .context("failed to record the snooze")?;
    Ok(())
}

fn forget(transaction: &Transaction<'_>, account_id: i64, remote_thread_id: &str) -> Result<()> {
    transaction
        .execute(
            "DELETE FROM snoozes WHERE account_id = ?1 AND remote_thread_id = ?2",
            params![account_id, remote_thread_id],
        )
        .context("failed to forget the snooze")?;
    Ok(())
}

/// The conversations with `remote_thread_id` in the account's Snoozed
/// folders.
fn snoozed_threads(
    transaction: &Transaction<'_>,
    account_id: i64,
    remote_thread_id: &str,
) -> Result<Vec<i64>> {
    let mut statement = transaction.prepare(
        r#"
        SELECT threads.id
        FROM threads
        JOIN mailboxes ON mailboxes.id = threads.mailbox_id
        WHERE mailboxes.account_id = ?1
          AND lower(mailboxes.role) = ?2
          AND threads.remote_thread_id = ?3
        ORDER BY threads.id ASC
        "#,
    )?;
    statement
        .query_map(params![account_id, SNOOZED_ROLE, remote_thread_id], |row| {
            row.get(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("failed to find the snoozed conversation")
}

/// Marks the conversation's newest message unread, then moves it to
/// `inbox`. The read change is queued first, where the server has the
/// message now; the move is queued after it.
pub(crate) fn wake_thread(transaction: &Transaction<'_>, thread_id: i64, inbox: i64) -> Result<()> {
    if let Some(state) = thread_state(transaction, thread_id)?
        && let Some(newest) = state.messages.last()
        && newest.is_read
    {
        let mut unread = *newest;
        unread.is_read = false;
        restore_message_flag_states(transaction, thread_id, &[unread])?;
    }
    move_thread(transaction, thread_id, inbox)
}

#[cfg(test)]
#[path = "snoozes_tests.rs"]
mod tests;
