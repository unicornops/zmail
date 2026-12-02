//! The user's changes to conversations: flag, read, move, archive, delete
//! and their undo, each written locally with its server write-back queued.
//!
//! [`LocalStore::thread_batch`] makes many of them in one write
//! transaction, so a select-all change to thousands of conversations
//! does not pay for a transaction (and its commit) per conversation
//! (#187). The [`LocalStore`] methods of the same names are a batch of
//! one: both run the same code, so a change and its write-back are the
//! same either way.
//!
//! A batch also says when it has held the write lock long enough
//! ([`ThreadBatch::spent`]), so a caller splitting a large change into
//! batches commits as #711 has a snapshot do: after about
//! [`BATCH_TARGET`], or at once when another connection of this process
//! (a sync) has begun to wait for the lock, which is then let in before
//! the next batch begins (#629).

use std::{
    cell::Cell,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use zmail_core::{MessageFlagState, PendingOpKind, ThreadState};

use crate::{
    LocalStore, address_history, connection, enqueue_message_op, enqueue_thread_ops,
    flush_search_index, mailbox_id_by_role, mailbox_identity, mailbox_name,
    move_thread_in_transaction, thread_location, update_mailbox_unread_threads,
};

/// Conversation changes made in one write transaction
/// ([`LocalStore::thread_batch`]).
///
/// Each call does what the [`LocalStore`] method of the same name does and
/// is atomic on its own: a call that fails leaves nothing behind, and the
/// calls before it stand. Reads see the batch's own changes.
pub struct ThreadBatch<'conn> {
    pub(crate) transaction: Transaction<'conn>,
    /// Set when a failed call could not be rolled back, so the batch is
    /// not committed at all.
    broken: Cell<bool>,
    /// When the transaction took the write lock.
    started: Instant,
    /// [`connection::lock_waits`] when it took the lock, so its own wait
    /// for it does not count.
    waits: u64,
}

/// How long a batch of conversation changes aims to hold the write lock
/// when nobody waits for it ([`ThreadBatch::spent`]). A Spam move or a
/// delete for good does about 2 ms of address-history work per
/// conversation at a million conversations, so a select-all of 500 is a
/// second of work: in batches of this size a connection of another
/// process (a terminal UI beside the window), whose wait cannot be seen,
/// waits for one of them at most (#629).
pub(crate) const BATCH_TARGET: Duration = Duration::from_millis(50);

impl LocalStore {
    /// Runs `changes` over one write transaction and commits what they
    /// did, then returns what `changes` returned.
    ///
    /// The transaction holds the store's write lock until `changes`
    /// returns, so the sync runtime waits for it: callers making a very
    /// large change split it into batches of a few hundred
    /// conversations. What `changes` did is committed even when it
    /// returns an error value, as the same calls made one at a time would
    /// have been; the error is the caller's to report. An `Err` from this
    /// method means nothing was committed.
    pub fn thread_batch<T>(&self, changes: impl FnOnce(&ThreadBatch<'_>) -> T) -> Result<T> {
        let mut conn = self.connection()?;
        let transaction = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("failed to begin the conversation changes")?;
        let batch = ThreadBatch {
            transaction,
            broken: Cell::new(false),
            started: Instant::now(),
            waits: connection::lock_waits(),
        };
        let result = changes(&batch);
        if batch.broken.get() {
            bail!("a conversation change could not be rolled back, so none were saved");
        }
        let waited = batch.waited();
        batch
            .transaction
            .commit()
            .context("failed to save the conversation changes")?;
        // SQLite's lock is not fair: a caller that begins its next batch
        // at once would take it again before the waiting connection wakes.
        if waited {
            connection::let_waiting_writers_in();
        }
        Ok(result)
    }

    /// Loads where a thread is and its messages' read and flag state,
    /// without the bodies [`Self::thread_view`] hydrates.
    pub fn thread_state(&self, thread_id: i64) -> Result<Option<ThreadState>> {
        let conn = self.connection()?;
        thread_state(&conn, thread_id)
    }

    /// Puts each listed message of the thread back to the given read and
    /// flag state (from [`Self::thread_state`] before a change), queuing
    /// write-back only for messages whose state differs. Messages no longer
    /// in the thread are skipped.
    pub fn restore_message_flag_states(
        &self,
        thread_id: i64,
        states: &[MessageFlagState],
    ) -> Result<()> {
        self.thread_batch(|batch| batch.restore_message_flag_states(thread_id, states))?
    }

    /// Marks every message in the thread as flagged or unflagged locally and
    /// queues the matching server write-back operations.
    pub fn set_thread_flagged(&self, thread_id: i64, flagged: bool) -> Result<()> {
        self.thread_batch(|batch| batch.set_thread_flagged(thread_id, flagged))?
    }

    /// Marks every message in the thread as read or unread locally and
    /// queues the matching server write-back operations.
    pub fn set_thread_read(&self, thread_id: i64, read: bool) -> Result<()> {
        self.thread_batch(|batch| batch.set_thread_read(thread_id, read))?
    }

    /// Moves a thread between local mailboxes on the same account and
    /// queues the matching server write-back operations.
    pub fn move_thread(&self, thread_id: i64, destination_mailbox_id: i64) -> Result<()> {
        self.thread_batch(|batch| batch.move_thread(thread_id, destination_mailbox_id))?
    }

    /// Moves a thread into the archive mailbox when one exists.
    pub fn archive_thread(&self, thread_id: i64) -> Result<()> {
        self.thread_batch(|batch| batch.archive_thread(thread_id))?
    }

    /// Deletes a thread locally, preferring the trash mailbox when one exists,
    /// and queues the matching server write-back operations.
    pub fn delete_thread(&self, thread_id: i64) -> Result<()> {
        self.thread_batch(|batch| batch.delete_thread(thread_id))?
    }
}

impl ThreadBatch<'_> {
    /// Whether the batch has held the write lock long enough: for
    /// [`BATCH_TARGET`], or another connection of this process has begun
    /// to wait for it since it took it. A caller with more changes to make
    /// returns and makes them in another batch; the waiting connection
    /// has the lock in between ([`LocalStore::thread_batch`]).
    pub fn spent(&self) -> bool {
        self.waited() || self.started.elapsed() >= BATCH_TARGET
    }

    /// Whether another connection of this process has waited for the
    /// write lock since the batch took it.
    fn waited(&self) -> bool {
        connection::lock_waits() != self.waits
    }

    /// [`LocalStore::thread_state`], as the batch has left the thread.
    pub fn thread_state(&self, thread_id: i64) -> Result<Option<ThreadState>> {
        thread_state(&self.transaction, thread_id)
    }

    /// [`LocalStore::restore_message_flag_states`].
    pub fn restore_message_flag_states(
        &self,
        thread_id: i64,
        states: &[MessageFlagState],
    ) -> Result<()> {
        self.atomic(|transaction| restore_message_flag_states(transaction, thread_id, states))
    }

    /// [`LocalStore::set_thread_flagged`].
    pub fn set_thread_flagged(&self, thread_id: i64, flagged: bool) -> Result<()> {
        self.atomic(|transaction| set_thread_flagged(transaction, thread_id, flagged))
    }

    /// [`LocalStore::set_thread_read`].
    pub fn set_thread_read(&self, thread_id: i64, read: bool) -> Result<()> {
        self.atomic(|transaction| set_thread_read(transaction, thread_id, read))
    }

    /// [`LocalStore::move_thread`].
    pub fn move_thread(&self, thread_id: i64, destination_mailbox_id: i64) -> Result<()> {
        self.atomic(|transaction| move_thread(transaction, thread_id, destination_mailbox_id))
    }

    /// [`LocalStore::archive_thread`].
    pub fn archive_thread(&self, thread_id: i64) -> Result<()> {
        self.atomic(|transaction| archive_thread(transaction, thread_id))
    }

    /// [`LocalStore::delete_thread`].
    pub fn delete_thread(&self, thread_id: i64) -> Result<()> {
        self.atomic(|transaction| delete_thread(transaction, thread_id))
    }

    /// Runs one change inside a savepoint: it stands whole or not at all.
    pub(crate) fn atomic(&self, change: impl FnOnce(&Transaction<'_>) -> Result<()>) -> Result<()> {
        if self.broken.get() {
            bail!("an earlier conversation change could not be rolled back");
        }
        self.transaction
            .execute_batch("SAVEPOINT thread_change")
            .context("failed to begin a conversation change")?;
        match change(&self.transaction) {
            Ok(()) => self
                .transaction
                .execute_batch("RELEASE thread_change")
                .context("failed to finish a conversation change"),
            Err(error) => {
                if self
                    .transaction
                    .execute_batch("ROLLBACK TO thread_change; RELEASE thread_change")
                    .is_err()
                {
                    self.broken.set(true);
                }
                Err(error)
            }
        }
    }
}

pub(crate) fn thread_state(conn: &Connection, thread_id: i64) -> Result<Option<ThreadState>> {
    let Some((account_id, mailbox_id, mailbox_name)) = conn
        .query_row(
            r#"
            SELECT mailboxes.account_id, threads.mailbox_id, mailboxes.name
            FROM threads
            JOIN mailboxes ON mailboxes.id = threads.mailbox_id
            WHERE threads.id = ?1
            "#,
            params![thread_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .context("failed to load the thread's mailbox")?
    else {
        return Ok(None);
    };
    let mut statement = conn.prepare_cached(
        r#"
        SELECT id, is_read, is_flagged
        FROM messages
        WHERE thread_id = ?1
        ORDER BY received_at ASC, id ASC
        "#,
    )?;
    let rows = statement.query_map(params![thread_id], |row| {
        Ok(MessageFlagState {
            message_id: row.get(0)?,
            is_read: row.get(1)?,
            is_flagged: row.get(2)?,
        })
    })?;
    let messages = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("failed to load the thread's message states")?;
    Ok(Some(ThreadState {
        id: thread_id,
        account_id,
        mailbox_id,
        mailbox_name,
        messages,
    }))
}

pub(crate) fn restore_message_flag_states(
    transaction: &Transaction<'_>,
    thread_id: i64,
    states: &[MessageFlagState],
) -> Result<()> {
    let Some(location) = thread_location(transaction, thread_id)? else {
        return Ok(());
    };
    let source_name = mailbox_name(transaction, location.mailbox_id)?;

    for state in states {
        let current: Option<(bool, bool, Option<String>)> = transaction
            .query_row(
                "SELECT is_read, is_flagged, remote_id FROM messages WHERE id = ?1 AND thread_id = ?2",
                params![state.message_id, thread_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .context("failed to load a message's state")?;
        let Some((is_read, is_flagged, remote_id)) = current else {
            continue;
        };
        if (is_read, is_flagged) == (state.is_read, state.is_flagged) {
            continue;
        }
        transaction.execute(
            "UPDATE messages SET is_read = ?2, is_flagged = ?3 WHERE id = ?1",
            params![state.message_id, state.is_read, state.is_flagged],
        )?;
        let Some(remote_id) = remote_id.filter(|remote_id| !remote_id.is_empty()) else {
            continue;
        };
        if is_read != state.is_read {
            enqueue_message_op(
                transaction,
                location.account_id,
                &remote_id,
                &source_name,
                if state.is_read {
                    PendingOpKind::MarkRead
                } else {
                    PendingOpKind::MarkUnread
                },
                None,
            )?;
        }
        if is_flagged != state.is_flagged {
            enqueue_message_op(
                transaction,
                location.account_id,
                &remote_id,
                &source_name,
                if state.is_flagged {
                    PendingOpKind::SetFlagged
                } else {
                    PendingOpKind::ClearFlagged
                },
                None,
            )?;
        }
    }

    let (unread_count, is_flagged): (i64, bool) = transaction
        .query_row(
            r#"
            SELECT COALESCE(SUM(is_read = 0), 0), COALESCE(MAX(is_flagged), 0)
            FROM messages
            WHERE thread_id = ?1
            "#,
            params![thread_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .context("failed to count the thread's message states")?;
    transaction.execute(
        "UPDATE threads SET unread_count = ?2, is_flagged = ?3 WHERE id = ?1",
        params![thread_id, unread_count, is_flagged],
    )?;
    update_mailbox_unread_threads(
        transaction,
        location.mailbox_id,
        location.unread_count > 0,
        unread_count > 0,
    )?;
    Ok(())
}

fn set_thread_flagged(transaction: &Transaction<'_>, thread_id: i64, flagged: bool) -> Result<()> {
    let Some(location) = thread_location(transaction, thread_id)? else {
        return Ok(());
    };

    transaction
        .execute(
            "UPDATE messages SET is_flagged = ?2 WHERE thread_id = ?1",
            params![thread_id, flagged],
        )
        .with_context(|| format!("failed to update message flags for thread {thread_id}"))?;
    transaction
        .execute(
            "UPDATE threads SET is_flagged = ?2 WHERE id = ?1",
            params![thread_id, flagged],
        )
        .with_context(|| format!("failed to update thread flag state for thread {thread_id}"))?;
    let source_name = mailbox_name(transaction, location.mailbox_id)?;
    enqueue_thread_ops(
        transaction,
        location.account_id,
        thread_id,
        &source_name,
        if flagged {
            PendingOpKind::SetFlagged
        } else {
            PendingOpKind::ClearFlagged
        },
        None,
    )
}

fn set_thread_read(transaction: &Transaction<'_>, thread_id: i64, read: bool) -> Result<()> {
    let Some(location) = thread_location(transaction, thread_id)? else {
        return Ok(());
    };

    let next_unread_count = if read { 0 } else { location.message_count };
    transaction.execute(
        "UPDATE messages SET is_read = ?2 WHERE thread_id = ?1",
        params![thread_id, read],
    )?;
    transaction.execute(
        "UPDATE threads SET unread_count = ?2 WHERE id = ?1",
        params![thread_id, next_unread_count as i64],
    )?;
    update_mailbox_unread_threads(
        transaction,
        location.mailbox_id,
        location.unread_count > 0,
        next_unread_count > 0,
    )?;
    let source_name = mailbox_name(transaction, location.mailbox_id)?;
    enqueue_thread_ops(
        transaction,
        location.account_id,
        thread_id,
        &source_name,
        if read {
            PendingOpKind::MarkRead
        } else {
            PendingOpKind::MarkUnread
        },
        None,
    )
}

pub(crate) fn move_thread(
    transaction: &Transaction<'_>,
    thread_id: i64,
    destination_mailbox_id: i64,
) -> Result<()> {
    let Some(location) = thread_location(transaction, thread_id)? else {
        return Ok(());
    };

    if location.mailbox_id == destination_mailbox_id {
        return Ok(());
    }

    let Some(destination) = mailbox_identity(transaction, destination_mailbox_id)? else {
        bail!("destination mailbox {destination_mailbox_id} does not exist");
    };
    if destination.account_id != location.account_id {
        bail!("threads can only move within the same account");
    }

    let source_name = mailbox_name(transaction, location.mailbox_id)?;
    let destination_name = mailbox_name(transaction, destination_mailbox_id)?;
    move_thread_in_transaction(
        transaction,
        thread_id,
        &location,
        destination_mailbox_id,
        destination.role.as_deref(),
    )?;
    // Search documents do not carry the mailbox, so a move leaves the
    // index untouched.
    enqueue_thread_ops(
        transaction,
        location.account_id,
        thread_id,
        &source_name,
        PendingOpKind::Move,
        Some(&destination_name),
    )
}

fn archive_thread(transaction: &Transaction<'_>, thread_id: i64) -> Result<()> {
    let Some(location) = thread_location(transaction, thread_id)? else {
        return Ok(());
    };
    let Some(archive_mailbox_id) = mailbox_id_by_role(transaction, location.account_id, "archive")?
    else {
        bail!(
            "no archive mailbox exists for account {}",
            location.account_id
        );
    };
    move_thread(transaction, thread_id, archive_mailbox_id)
}

fn delete_thread(transaction: &Transaction<'_>, thread_id: i64) -> Result<()> {
    let Some(location) = thread_location(transaction, thread_id)? else {
        return Ok(());
    };

    let trash_mailbox = mailbox_id_by_role(transaction, location.account_id, "trash")?;
    let source_mailbox = mailbox_identity(transaction, location.mailbox_id)?
        .context("source mailbox should exist for the thread being deleted")?;
    let source_name = mailbox_name(transaction, location.mailbox_id)?;

    if let Some(trash_mailbox_id) = trash_mailbox
        && trash_mailbox_id != location.mailbox_id
    {
        let trash_name = mailbox_name(transaction, trash_mailbox_id)?;
        move_thread_in_transaction(
            transaction,
            thread_id,
            &location,
            trash_mailbox_id,
            Some("trash"),
        )?;
        return enqueue_thread_ops(
            transaction,
            location.account_id,
            thread_id,
            &source_name,
            PendingOpKind::Move,
            Some(&trash_name),
        );
    }

    // Without a trash mailbox, or from the Trash itself, the local rows
    // are removed for good; the server operation mirrors that intent once
    // write-back completes. Their mail leaves the address history (#629).
    let mut changes = address_history::MirrorChanges::default();
    changes.removed(
        location.junk,
        address_history::stored_address_uses(transaction, thread_id)?,
    );
    enqueue_thread_ops(
        transaction,
        location.account_id,
        thread_id,
        &source_name,
        PendingOpKind::Destroy,
        None,
    )?;
    transaction.execute("DELETE FROM threads WHERE id = ?1", params![thread_id])?;
    address_history::follow_local_changes(transaction, location.account_id, changes)?;
    transaction.execute(
        r#"
        UPDATE mailboxes
        SET
            total_threads = MAX(total_threads - 1, 0),
            unread_threads = MAX(unread_threads - ?2, 0)
        WHERE id = ?1
        "#,
        params![source_mailbox.id, i64::from(location.unread_count > 0)],
    )?;
    flush_search_index(transaction)
}
