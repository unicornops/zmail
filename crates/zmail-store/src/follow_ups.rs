//! Follow-up reminders (#138): "remind me if no reply".
//!
//! Stub for the tests; the feature lands in the next commit.

use std::collections::HashMap;

use anyhow::Result;
use zmail_core::follow_up::FollowUpState;

use crate::{LocalStore, ThreadBatch};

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

impl LocalStore {
    /// Where the reminder of each of `thread_ids` that has one stands.
    pub fn follow_up_states(&self, _thread_ids: &[i64]) -> Result<HashMap<i64, FollowUpState>> {
        Ok(HashMap::new())
    }

    /// The earliest time a waiting reminder comes due.
    pub fn next_follow_up_reminder(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// Settles the reminders at `now`.
    pub fn settle_follow_up_reminders(
        &self,
        _now: &str,
        _account_id: Option<i64>,
    ) -> Result<FollowUpSettlement> {
        Ok(FollowUpSettlement::default())
    }
}

impl ThreadBatch<'_> {
    /// Sets a reminder on the conversation.
    pub fn set_follow_up_reminder(
        &self,
        _thread_id: i64,
        _remind_at: &str,
        _now: &str,
    ) -> Result<()> {
        Ok(())
    }

    /// The conversation's reminder, if it has one.
    pub fn follow_up_reminder(&self, _thread_id: i64) -> Result<Option<FollowUpReminder>> {
        Ok(None)
    }

    /// Cancels the conversation's reminder.
    pub fn cancel_follow_up_reminder(&self, _thread_id: i64) -> Result<()> {
        Ok(())
    }

    /// Puts the conversation's reminder back as it was, for undo.
    pub fn restore_follow_up_reminder(
        &self,
        _thread_id: i64,
        _reminder: Option<&FollowUpReminder>,
    ) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "follow_ups_tests.rs"]
mod tests;
