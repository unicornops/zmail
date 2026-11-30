//! Follow-up reminders (#138, ADR 0011): "remind me if no reply".
//!
//! A reminder is kept on this device only, as a snooze's wake time is,
//! by the conversation's account and remote thread id, so it holds for
//! every copy of the conversation (the Inbox copy and the Sent copy of
//! the user's answer share it) and survives moves and syncs. Setting one
//! changes nothing on the server.
//!
//! A reply is a message in the conversation, in any folder but Junk and
//! Drafts, from an address that is not one of the account's identities
//! and newer than the newest message the conversation had when the
//! reminder was set (`since`). Measuring from that message rather than
//! from the moment the reminder was set means a reply already on the
//! server, but not yet synced, still counts once it arrives.
//!
//! [`LocalStore::settle_follow_up_reminders`] cancels every reminder
//! whose conversation has a reply, without a word, and fires the ones
//! that are due: only once the account has synced at or after the due
//! time, so a reply that came in meanwhile is seen first. Firing marks
//! the conversation's Inbox copy unread, or moves an archived one back
//! to the Inbox unread (as a snooze wakes), both through the write-back
//! queue; a conversation with neither (only in Sent, say) is left where
//! it is. Every copy then says "No reply yet" until a reply arrives or
//! the user dismisses it, and the Reminders view lists it.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use zmail_core::{
    follow_up::FollowUpState,
    participants::envelope_address,
    time::{Stamp, parse_timestamp},
};

use crate::{
    LocalStore, ThreadBatch, mailbox_id_by_role,
    snoozes::wake_thread,
    thread_changes::{restore_message_flag_states, thread_state},
};

/// Migration 0044: the follow-up reminders set on this device.
pub(crate) const FOLLOW_UPS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS follow_up_reminders (
    account_id INTEGER NOT NULL,
    remote_thread_id TEXT NOT NULL,
    remind_at TEXT NOT NULL,
    since TEXT NOT NULL,
    set_at TEXT NOT NULL,
    fired_at TEXT,
    PRIMARY KEY (account_id, remote_thread_id),
    FOREIGN KEY(account_id) REFERENCES accounts(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_follow_up_reminders_due
    ON follow_up_reminders(remind_at) WHERE fired_at IS NULL;
"#;

/// A conversation's reminder as stored, which undo puts back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowUpReminder {
    /// When it comes due (UTC).
    pub remind_at: String,
    /// The newest message in the conversation when it was set (UTC): a
    /// reply is a message from someone else after it.
    pub since: String,
    /// When the user set it (UTC).
    pub set_at: String,
    /// When it came due with no reply (UTC), if it has.
    pub fired_at: Option<String>,
}

/// A reminder that came due with no reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FiredReminder {
    /// The account it belongs to.
    pub account_id: i64,
    /// The conversation brought back to the Inbox, unread, with the
    /// change queued for the server; `None` when it had no copy in the
    /// Inbox or the Archive and nothing was changed on the server.
    pub thread_id: Option<i64>,
}

/// What [`LocalStore::settle_follow_up_reminders`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FollowUpSettlement {
    /// The reminders that came due with no reply.
    pub fired: Vec<FiredReminder>,
    /// How many were cancelled because a reply arrived, or because the
    /// conversation is gone.
    pub cancelled: usize,
    /// The accounts with a reminder due that have not synced since it
    /// came due, so a reply may be on the server still.
    pub awaiting_sync: Vec<i64>,
}

/// One stored reminder with its key.
struct Stored {
    account_id: i64,
    remote_thread_id: String,
    reminder: FollowUpReminder,
}

impl LocalStore {
    /// Where the reminder of each of `thread_ids` that has one stands.
    /// Every copy of a conversation (its Inbox and Sent copies, say)
    /// shares its reminder.
    pub fn follow_up_states(&self, thread_ids: &[i64]) -> Result<HashMap<i64, FollowUpState>> {
        let conn = self.connection()?;
        let mut states = HashMap::new();
        // Most stores have none; a list draws without a lookup per row.
        let any: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM follow_up_reminders)",
                [],
                |row| row.get(0),
            )
            .context("failed to look for follow-up reminders")?;
        if !any {
            return Ok(states);
        }
        let mut statement = conn.prepare_cached(
            r#"
            SELECT reminders.remind_at, reminders.fired_at
            FROM threads
            JOIN mailboxes ON mailboxes.id = threads.mailbox_id
            JOIN follow_up_reminders AS reminders
              ON reminders.account_id = mailboxes.account_id
             AND reminders.remote_thread_id = threads.remote_thread_id
            WHERE threads.id = ?1
            "#,
        )?;
        for &thread_id in thread_ids {
            let state = statement
                .query_row(params![thread_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })
                .optional()
                .context("failed to load a follow-up reminder")?;
            if let Some((remind_at, fired_at)) = state {
                states.insert(
                    thread_id,
                    match fired_at {
                        Some(_) => FollowUpState::NoReplyYet,
                        None => FollowUpState::Waiting { remind_at },
                    },
                );
            }
        }
        Ok(states)
    }

    /// The earliest time a waiting reminder comes due, so a timer can
    /// sleep until then.
    pub fn next_follow_up_reminder(&self) -> Result<Option<String>> {
        let conn = self.connection()?;
        conn.query_row(
            "SELECT MIN(remind_at) FROM follow_up_reminders WHERE fired_at IS NULL",
            [],
            |row| row.get(0),
        )
        .context("failed to load the next follow-up reminder")
    }

    /// Settles the reminders at `now` (a UTC timestamp as
    /// [`Stamp::format_utc`] writes it), of `account_id` only when given
    /// (see the module docs): a reminder whose conversation has a reply,
    /// or has no copy left outside the Trash once it is due, is
    /// forgotten; one due with no reply fires, once its account has
    /// synced since it came due.
    pub fn settle_follow_up_reminders(
        &self,
        now: &str,
        account_id: Option<i64>,
    ) -> Result<FollowUpSettlement> {
        let now_stamp = parse_timestamp(now).context("the time now is not a timestamp")?;
        let mut conn = self.connection()?;
        let transaction = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("failed to begin settling follow-up reminders")?;
        let reminders = stored_reminders(&transaction, account_id)?;
        let mut settlement = FollowUpSettlement::default();
        let mut own: HashMap<i64, HashSet<String>> = HashMap::new();
        for stored in reminders {
            let own = match own.entry(stored.account_id) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(own_addresses(&transaction, stored.account_id)?)
                }
            };
            if has_reply(&transaction, &stored, own)? {
                forget(&transaction, stored.account_id, &stored.remote_thread_id)?;
                settlement.cancelled += 1;
                continue;
            }
            if stored.reminder.fired_at.is_some() {
                continue;
            }
            let due = parse_timestamp(&stored.reminder.remind_at);
            if due.is_none_or(|due| due > now_stamp) {
                continue;
            }
            let synced = last_synced(&transaction, stored.account_id)?;
            if synced.is_none_or(|synced| Some(synced) < due) {
                if !settlement.awaiting_sync.contains(&stored.account_id) {
                    settlement.awaiting_sync.push(stored.account_id);
                }
                continue;
            }
            match fire(&transaction, &stored, now)? {
                Some(thread_id) => settlement.fired.push(FiredReminder {
                    account_id: stored.account_id,
                    thread_id,
                }),
                None => {
                    forget(&transaction, stored.account_id, &stored.remote_thread_id)?;
                    settlement.cancelled += 1;
                }
            }
        }
        transaction
            .commit()
            .context("failed to save the settled follow-up reminders")?;
        Ok(settlement)
    }
}

impl ThreadBatch<'_> {
    /// Sets a reminder on the conversation, due at `remind_at` (a UTC
    /// timestamp as [`Stamp::format_utc`] writes it), set at `now`. One
    /// it had is replaced, and a "No reply yet" cleared. Nothing changes
    /// on the server.
    ///
    /// Fails, changing nothing, when the conversation has no remote
    /// thread id to record it by.
    pub fn set_follow_up_reminder(&self, thread_id: i64, remind_at: &str, now: &str) -> Result<()> {
        self.atomic(|transaction| {
            let Some((account_id, remote_thread_id)) = thread_key(transaction, thread_id)? else {
                return Ok(());
            };
            let since = newest_message(transaction, account_id, &remote_thread_id, now)?;
            record(
                transaction,
                account_id,
                &remote_thread_id,
                &FollowUpReminder {
                    remind_at: remind_at.to_owned(),
                    since,
                    set_at: now.to_owned(),
                    fired_at: None,
                },
            )
        })
    }

    /// The conversation's reminder, if it has one.
    pub fn follow_up_reminder(&self, thread_id: i64) -> Result<Option<FollowUpReminder>> {
        let Some((account_id, remote_thread_id)) = existing_key(&self.transaction, thread_id)?
        else {
            return Ok(None);
        };
        self.transaction
            .query_row(
                r#"
                SELECT remind_at, since, set_at, fired_at
                FROM follow_up_reminders
                WHERE account_id = ?1 AND remote_thread_id = ?2
                "#,
                params![account_id, remote_thread_id],
                |row| {
                    Ok(FollowUpReminder {
                        remind_at: row.get(0)?,
                        since: row.get(1)?,
                        set_at: row.get(2)?,
                        fired_at: row.get(3)?,
                    })
                },
            )
            .optional()
            .context("failed to load the follow-up reminder")
    }

    /// Cancels the conversation's reminder, waiting or come due.
    pub fn cancel_follow_up_reminder(&self, thread_id: i64) -> Result<()> {
        self.atomic(|transaction| {
            if let Some((account_id, remote_thread_id)) = existing_key(transaction, thread_id)? {
                forget(transaction, account_id, &remote_thread_id)?;
            }
            Ok(())
        })
    }

    /// Puts the conversation's reminder back as it was, for undo: as
    /// `reminder`, or none.
    pub fn restore_follow_up_reminder(
        &self,
        thread_id: i64,
        reminder: Option<&FollowUpReminder>,
    ) -> Result<()> {
        self.atomic(|transaction| {
            let Some((account_id, remote_thread_id)) = existing_key(transaction, thread_id)? else {
                return Ok(());
            };
            match reminder {
                Some(reminder) => record(transaction, account_id, &remote_thread_id, reminder),
                None => forget(transaction, account_id, &remote_thread_id),
            }
        })
    }
}

/// A conversation's account and remote thread id; `None` when the
/// conversation is gone. Fails when it has no remote thread id yet.
fn thread_key(conn: &Connection, thread_id: i64) -> Result<Option<(i64, String)>> {
    let Some((account_id, remote_thread_id)) = load_key(conn, thread_id)? else {
        return Ok(None);
    };
    match remote_thread_id {
        Some(remote_thread_id) => Ok(Some((account_id, remote_thread_id))),
        None => bail!("This conversation can't have a reminder until it has synced."),
    }
}

/// Like [`thread_key`], for a conversation that may have no reminder:
/// one with no remote thread id has none.
fn existing_key(conn: &Connection, thread_id: i64) -> Result<Option<(i64, String)>> {
    Ok(load_key(conn, thread_id)?
        .and_then(|(account_id, remote)| remote.map(|remote| (account_id, remote))))
}

fn load_key(conn: &Connection, thread_id: i64) -> Result<Option<(i64, Option<String>)>> {
    Ok(conn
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
        .map(|(account_id, remote)| (account_id, remote.filter(|id| !id.is_empty()))))
}

fn record(
    transaction: &Transaction<'_>,
    account_id: i64,
    remote_thread_id: &str,
    reminder: &FollowUpReminder,
) -> Result<()> {
    transaction
        .execute(
            r#"
            INSERT INTO follow_up_reminders(
                account_id, remote_thread_id, remind_at, since, set_at, fired_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(account_id, remote_thread_id) DO UPDATE SET
                remind_at = excluded.remind_at,
                since = excluded.since,
                set_at = excluded.set_at,
                fired_at = excluded.fired_at
            "#,
            params![
                account_id,
                remote_thread_id,
                reminder.remind_at,
                reminder.since,
                reminder.set_at,
                reminder.fired_at,
            ],
        )
        .context("failed to record the follow-up reminder")?;
    Ok(())
}

fn forget(transaction: &Transaction<'_>, account_id: i64, remote_thread_id: &str) -> Result<()> {
    transaction
        .execute(
            "DELETE FROM follow_up_reminders WHERE account_id = ?1 AND remote_thread_id = ?2",
            params![account_id, remote_thread_id],
        )
        .context("failed to forget the follow-up reminder")?;
    Ok(())
}

fn stored_reminders(conn: &Connection, account_id: Option<i64>) -> Result<Vec<Stored>> {
    let mut statement = conn.prepare(
        r#"
        SELECT account_id, remote_thread_id, remind_at, since, set_at, fired_at
        FROM follow_up_reminders
        WHERE ?1 IS NULL OR account_id = ?1
        ORDER BY remind_at ASC
        "#,
    )?;
    statement
        .query_map(params![account_id], |row| {
            Ok(Stored {
                account_id: row.get(0)?,
                remote_thread_id: row.get(1)?,
                reminder: FollowUpReminder {
                    remind_at: row.get(2)?,
                    since: row.get(3)?,
                    set_at: row.get(4)?,
                    fired_at: row.get(5)?,
                },
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("failed to load the follow-up reminders")
}

/// The account's own addresses, lowercased.
fn own_addresses(conn: &Connection, account_id: i64) -> Result<HashSet<String>> {
    let mut statement =
        conn.prepare_cached("SELECT email_address FROM identities WHERE account_id = ?1")?;
    statement
        .query_map(params![account_id], |row| row.get::<_, String>(0))?
        .map(|address| address.map(|address| address.trim().to_lowercase()))
        .collect::<rusqlite::Result<HashSet<_>>>()
        .context("failed to load the account's addresses")
}

/// Who sent each message of the conversation that counts for replies,
/// and when it arrived: every folder but Junk and Drafts.
fn conversation_messages(
    conn: &Connection,
    account_id: i64,
    remote_thread_id: &str,
) -> Result<Vec<(String, Option<Stamp>)>> {
    let mut statement = conn.prepare_cached(
        r#"
        SELECT messages.sender, messages.received_at
        FROM threads
        JOIN mailboxes ON mailboxes.id = threads.mailbox_id
        JOIN messages ON messages.thread_id = threads.id
        WHERE mailboxes.account_id = ?1
          AND threads.remote_thread_id = ?2
          AND COALESCE(lower(mailboxes.role), '') NOT IN ('junk', 'drafts')
        "#,
    )?;
    statement
        .query_map(params![account_id, remote_thread_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .map(|row| row.map(|(sender, at)| (sender, parse_timestamp(&at))))
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("failed to load the conversation's messages")
}

/// The newest message the conversation has, as the reply cut-off: no
/// later than `now`, and `now` when it has none.
fn newest_message(
    conn: &Connection,
    account_id: i64,
    remote_thread_id: &str,
    now: &str,
) -> Result<String> {
    let now_stamp = parse_timestamp(now).context("the time now is not a timestamp")?;
    let newest = conversation_messages(conn, account_id, remote_thread_id)?
        .into_iter()
        .filter_map(|(_, at)| at)
        .max()
        .map_or(now_stamp, |newest| newest.min(now_stamp));
    Ok(newest.format_utc())
}

/// Whether someone other than the user wrote in the conversation after
/// the reminder's cut-off.
fn has_reply(conn: &Connection, stored: &Stored, own: &HashSet<String>) -> Result<bool> {
    let Some(since) = parse_timestamp(&stored.reminder.since) else {
        return Ok(false);
    };
    Ok(
        conversation_messages(conn, stored.account_id, &stored.remote_thread_id)?
            .into_iter()
            .any(|(sender, at)| {
                at.is_some_and(|at| at > since)
                    && !own.contains(&envelope_address(&sender).trim().to_lowercase())
            }),
    )
}

/// When the account last synced, if it has.
fn last_synced(conn: &Connection, account_id: i64) -> Result<Option<Stamp>> {
    let synced: Option<String> = conn
        .query_row(
            "SELECT last_success_at FROM sync_state WHERE account_id = ?1",
            params![account_id],
            |row| row.get(0),
        )
        .optional()
        .context("failed to load when the account last synced")?
        .flatten();
    Ok(synced.as_deref().and_then(parse_timestamp))
}

/// Fires a due reminder (see the module docs). `None` when the
/// conversation has no copy left outside the Trash, so there is nothing
/// to remind about; otherwise the copy brought back to the Inbox, if
/// one was.
fn fire(transaction: &Transaction<'_>, stored: &Stored, now: &str) -> Result<Option<Option<i64>>> {
    let copies = copies(transaction, stored.account_id, &stored.remote_thread_id)?;
    if copies.iter().all(|(_, role)| role == "trash") {
        return Ok(None);
    }
    let in_role = |wanted: &str| {
        copies
            .iter()
            .find(|(_, role)| role == wanted)
            .map(|(thread_id, _)| *thread_id)
    };
    let brought_back = if let Some(inbox_copy) = in_role("inbox") {
        mark_newest_unread(transaction, inbox_copy)?;
        Some(inbox_copy)
    } else if let Some(archived) = in_role("archive")
        && let Some(inbox) = mailbox_id_by_role(transaction, stored.account_id, "inbox")?
    {
        wake_thread(transaction, archived, inbox)?;
        Some(archived)
    } else {
        None
    };
    transaction
        .execute(
            r#"
            UPDATE follow_up_reminders SET fired_at = ?3
            WHERE account_id = ?1 AND remote_thread_id = ?2
            "#,
            params![stored.account_id, stored.remote_thread_id, now],
        )
        .context("failed to record the reminder as come due")?;
    Ok(Some(brought_back))
}

/// The conversation's copies, each with its folder's role (lowercased,
/// empty for none), oldest first.
fn copies(
    conn: &Connection,
    account_id: i64,
    remote_thread_id: &str,
) -> Result<Vec<(i64, String)>> {
    let mut statement = conn.prepare_cached(
        r#"
        SELECT threads.id, COALESCE(lower(mailboxes.role), '')
        FROM threads
        JOIN mailboxes ON mailboxes.id = threads.mailbox_id
        WHERE mailboxes.account_id = ?1 AND threads.remote_thread_id = ?2
        ORDER BY threads.id ASC
        "#,
    )?;
    statement
        .query_map(params![account_id, remote_thread_id], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("failed to find the conversation's copies")
}

/// Marks the conversation's newest message unread, queued for the
/// server.
fn mark_newest_unread(transaction: &Transaction<'_>, thread_id: i64) -> Result<()> {
    if let Some(state) = thread_state(transaction, thread_id)?
        && let Some(newest) = state.messages.last()
        && newest.is_read
    {
        let mut unread = *newest;
        unread.is_read = false;
        restore_message_flag_states(transaction, thread_id, &[unread])?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "follow_ups_tests.rs"]
mod tests;
