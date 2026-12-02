//! Zmail's mail actions: the one place a frontend changes mail.
//!
//! Every mailbox and draft mutation the GUI's panes and the terminal UI's
//! screens make goes through [`MailActions`] (ADR 0007, section 8). Each
//! method:
//!
//! 1. writes the local store (which also queues the server write-back, so
//!    the change is visible at once and syncs later: the local-first rule),
//! 2. reports a [`MailEvent`] describing what changed to the callback it is
//!    given, so the frontend refreshes only from local state, and
//! 3. for reversible thread changes, records an [`UndoEntry`] holding the
//!    inverse operations.
//!
//! Thread changes take a list of threads, so a multi-row selection is one
//! change with one undo entry ("3 conversations archived"). The inverses
//! go through the same store calls, and the store folds them into the
//! write-back still queued, so undoing a change before it syncs leaves the
//! server nothing to do.
//!
//! Because every change is a store write with a queued write-back, it works
//! the same whichever process holds the store's sync lock: the holder sends
//! the queued changes at its next sync.
//!
//! The service knows nothing of a UI toolkit. The GUI wraps it in a GPUI
//! entity whose callback is `cx.emit`; the terminal UI keeps one for the
//! session and shows the recorded label on its status line.
//!
//! [`reply`] works out what a reply or forward draft starts with, for both
//! frontends.

use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use zmail_core::{
    DraftAttachment, DraftUpdate, MessageFlagState, NewDraft, ProtocolKind, ThreadState,
    text::count_noun,
};
use zmail_store::{FollowUpReminder, LocalStore, ThreadBatch};

pub mod reply;
pub mod templates;

/// How many undo entries are kept; older ones are dropped.
pub const UNDO_LIMIT: usize = 50;

/// The most conversations a change writes per store transaction. A
/// select-all change to thousands of conversations is a few
/// transactions, not one per conversation (#187). A transaction also
/// ends sooner, once it has held the write lock for about 50 ms or a
/// sync has begun to wait for it (`ThreadBatch::spent`), and the sync
/// then has the lock before the next one begins (#629): a Spam move or a
/// delete for good costs about 2 ms a conversation at a million
/// conversations, so 200 of them would hold a sync up for 400 ms.
const THREADS_PER_WRITE: usize = 200;

/// The pause between two transactions of a change that nobody in this
/// process waited for, so that a connection of another process (a
/// terminal UI beside the window), whose wait cannot be seen, finds the
/// lock free when it next polls for it, every millisecond, as #711 has a
/// snapshot do.
const PAUSE_BETWEEN_WRITES: Duration = Duration::from_millis(2);

/// How long a conversation stays open before it is marked read, so
/// skimming past a message does not mark it read. The GUI's reader and the
/// terminal's Message Text both wait this long.
pub const MARK_READ_DELAY: Duration = Duration::from_millis(1500);

/// How long typing must pause before an open draft autosaves. The GUI's
/// compose and the terminal's both wait this long.
pub const AUTOSAVE_DELAY: Duration = Duration::from_secs(1);

/// A reply or forward draft from [`MailActions::create_started_draft`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedDraft {
    /// The draft.
    pub draft_id: i64,
    /// The file names of a forward's attachments that could not be copied
    /// into it.
    pub missing_attachments: Vec<String>,
}

impl StartedDraft {
    /// What to tell the user about attachments left out, if any.
    pub fn missing_attachments_notice(&self) -> Option<String> {
        match self.missing_attachments.as_slice() {
            [] => None,
            [one] => Some(format!("Couldn't attach {one}: it isn't stored any more.")),
            several => Some(format!(
                "Couldn't attach {}: they aren't stored any more.",
                several.join(", ")
            )),
        }
    }
}

/// Why conversations cannot be snoozed now
/// ([`MailActions::snooze_unavailable`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnoozeUnavailable {
    /// One is in a Proton account, which Zmail cannot snooze in yet.
    Proton,
    /// The account has no Snoozed folder; the sync service can make one
    /// on the server.
    NoSnoozedFolder {
        /// The account.
        account_id: i64,
    },
}

impl SnoozeUnavailable {
    /// What to tell the user when snoozing is not possible at all.
    pub fn message(self) -> Option<&'static str> {
        match self {
            Self::Proton => Some("Snooze isn't available for Proton Mail accounts yet."),
            Self::NoSnoozedFolder { .. } => None,
        }
    }
}

/// Identifies one recorded change, so the undo offer for it (the GUI's
/// toast) can undo exactly that change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UndoId(u64);

/// What changed in the local store. Frontends refresh from the store when
/// they hear of it; nothing here carries remote state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailEvent {
    /// A thread moved between two mailboxes of one account: archive, move,
    /// delete into the trash, or the undo of one of those.
    ThreadMoved {
        /// The thread.
        thread_id: i64,
        /// The mailbox it left.
        from_mailbox_id: i64,
        /// The mailbox it is in now.
        to_mailbox_id: i64,
    },
    /// A thread was removed from the local store (deleted where the account
    /// has no trash mailbox, or deleted from the trash itself).
    ThreadDestroyed {
        /// The thread.
        thread_id: i64,
        /// The mailbox it was in.
        mailbox_id: i64,
    },
    /// A thread's flag changed.
    ThreadFlagChanged {
        /// The thread.
        thread_id: i64,
        /// Whether it is flagged now.
        flagged: bool,
    },
    /// A thread's read state changed.
    ThreadReadChanged {
        /// The thread.
        thread_id: i64,
        /// Whether it is read now.
        read: bool,
    },
    /// A thread was snoozed, or its snooze changed or was removed. A
    /// [`MailEvent::ThreadMoved`] comes first when it changed folders.
    ThreadSnoozed {
        /// The thread.
        thread_id: i64,
        /// When it comes back (a UTC timestamp), or `None` when it is no
        /// longer snoozed.
        wake_at: Option<String>,
    },
    /// A thread's follow-up reminder was set, changed or removed.
    ReminderChanged {
        /// The thread.
        thread_id: i64,
        /// When it comes due (a UTC timestamp), or `None` when it has no
        /// reminder any more.
        remind_at: Option<String>,
    },
    /// A new draft was created.
    DraftCreated {
        /// The draft.
        draft_id: i64,
        /// The account it belongs to.
        account_id: i64,
    },
    /// A draft's fields were saved.
    DraftSaved {
        /// The draft.
        draft_id: i64,
    },
    /// An attachment was added to or removed from a draft.
    DraftAttachmentsChanged {
        /// The draft.
        draft_id: i64,
    },
    /// A draft was deleted (the terminal's Cancel).
    DraftDeleted {
        /// The draft.
        draft_id: i64,
    },
    /// An outbox job was requeued for another delivery attempt.
    OutboxJobRetried {
        /// The job.
        job_id: i64,
    },
    /// A scheduled message (Send Later) was moved to another time.
    SendRescheduled {
        /// The outbox job.
        job_id: i64,
    },
    /// A queued message was taken back before it was sent (Undo Send);
    /// its draft can be edited again.
    SendCancelled {
        /// The draft.
        draft_id: i64,
    },
    /// A change was recorded; the label describes it, for example
    /// "3 conversations archived". `can_undo` is false for a change that
    /// cannot be reversed (a permanent delete).
    UndoRecorded {
        /// The change.
        id: UndoId,
        /// What it did.
        label: String,
        /// Whether it can be undone.
        can_undo: bool,
    },
    /// A recorded change was undone.
    Undone {
        /// The change.
        id: UndoId,
        /// What it had done.
        label: String,
    },
}

/// An operation that reverses part of a recorded change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InverseOp {
    /// Move the thread back to the mailbox it came from.
    MoveThread {
        /// The thread.
        thread_id: i64,
        /// The mailbox it came from.
        to_mailbox_id: i64,
    },
    /// Put each message's read and flag state back.
    RestoreFlags {
        /// The thread.
        thread_id: i64,
        /// Each message's state before the change.
        messages: Vec<MessageFlagState>,
    },
    /// Put the thread back in the mailbox it was in and its snooze as it
    /// was: snoozed until `wake_at`, or not at all.
    RestoreSnooze {
        /// The thread.
        thread_id: i64,
        /// The mailbox it was in.
        to_mailbox_id: i64,
        /// When it was to come back, if it was snoozed.
        wake_at: Option<String>,
    },
    /// Put the thread's follow-up reminder back as it was, or remove it.
    RestoreReminder {
        /// The thread.
        thread_id: i64,
        /// Its reminder before the change, if it had one.
        reminder: Option<FollowUpReminder>,
    },
}

impl InverseOp {
    fn thread_id(&self) -> i64 {
        match self {
            Self::MoveThread { thread_id, .. }
            | Self::RestoreFlags { thread_id, .. }
            | Self::RestoreSnooze { thread_id, .. }
            | Self::RestoreReminder { thread_id, .. } => *thread_id,
        }
    }
}

/// One change the user can undo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoEntry {
    /// The change.
    pub id: UndoId,
    /// Short description for the undo offer, for example
    /// "Conversation archived".
    pub label: String,
    /// How to reverse the change, one operation per thread. Empty when it
    /// cannot be reversed (threads deleted without a trash mailbox are
    /// gone locally). Such an entry still sits on the stack so Undo never
    /// silently reverses an older change instead.
    pub inverses: Vec<InverseOp>,
}

impl UndoEntry {
    /// Every thread the change touched, in the order it was made.
    pub fn thread_ids(&self) -> impl Iterator<Item = i64> + '_ {
        self.inverses.iter().map(InverseOp::thread_id)
    }

    /// The threads the change moved back into `mailbox_id` when undone.
    pub fn restores_into(&self, mailbox_id: i64) -> impl Iterator<Item = i64> + '_ {
        self.inverses
            .iter()
            .filter_map(move |inverse| match inverse {
                InverseOp::MoveThread {
                    thread_id,
                    to_mailbox_id,
                }
                | InverseOp::RestoreSnooze {
                    thread_id,
                    to_mailbox_id,
                    ..
                } if *to_mailbox_id == mailbox_id => Some(*thread_id),
                _ => None,
            })
    }
}

/// The mail mutation service. One instance lives as long as the frontend's
/// window or session, so Undo reaches changes made from any screen.
///
/// Each change takes `events`, a callback that hears every [`MailEvent`]
/// the change makes, in order.
pub struct MailActions {
    store: Arc<LocalStore>,
    undo_stack: VecDeque<UndoEntry>,
    next_undo_id: u64,
}

impl MailActions {
    /// Creates the service over the local store.
    pub fn new(store: Arc<LocalStore>) -> Self {
        Self {
            store,
            undo_stack: VecDeque::new(),
            next_undo_id: 0,
        }
    }

    /// The recorded undo entries, oldest first.
    pub fn undo_entries(&self) -> impl ExactSizeIterator<Item = &UndoEntry> {
        self.undo_stack.iter()
    }

    /// The entry [`Self::undo`] would reverse next.
    pub fn last_undo(&self) -> Option<&UndoEntry> {
        self.undo_stack.back()
    }

    // -----------------------------------------------------------------------
    // Thread changes (reversible)
    // -----------------------------------------------------------------------

    /// Moves the threads to their account's archive mailbox.
    pub fn archive_threads(
        &mut self,
        thread_ids: &[i64],
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        let mut change = Change::default();
        let result = self.each_thread(
            thread_ids,
            &mut change,
            events,
            |batch, &thread_id, change| {
                let Some(before) = batch.thread_state(thread_id)? else {
                    return Ok(());
                };
                batch.archive_thread(thread_id)?;
                let to_mailbox_id = current_mailbox_id(batch, thread_id)?;
                change.moved(&before, to_mailbox_id);
                Ok(())
            },
        );
        let count = change.inverses.len();
        self.record(
            change,
            if count == 1 {
                "Conversation archived".to_owned()
            } else {
                format!("{} archived", conversations(count))
            },
            events,
        );
        result
    }

    /// Moves the threads to another mailbox of the same account.
    pub fn move_threads(
        &mut self,
        thread_ids: &[i64],
        to_mailbox_id: i64,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        let mut change = Change::default();
        let mut destination = None;
        // A folder belongs to one account; threads of other accounts in a
        // cross-account selection stay where they are.
        let destination_account = self
            .store
            .list_all_mailboxes()?
            .into_iter()
            .find(|mailbox| mailbox.id == to_mailbox_id)
            .map(|mailbox| mailbox.account_id);
        let result = self.each_thread(
            thread_ids,
            &mut change,
            events,
            |batch, &thread_id, change| {
                let Some(before) = batch.thread_state(thread_id)? else {
                    return Ok(());
                };
                if before.mailbox_id == to_mailbox_id
                    || Some(before.account_id) != destination_account
                {
                    return Ok(());
                }
                batch.move_thread(thread_id, to_mailbox_id)?;
                if destination.is_none() {
                    destination = batch
                        .thread_state(thread_id)?
                        .map(|after| after.mailbox_name);
                }
                change.moved(&before, to_mailbox_id);
                Ok(())
            },
        );
        let count = change.inverses.len();
        let destination = destination.unwrap_or_else(|| "another folder".to_owned());
        self.record(
            change,
            if count == 1 {
                format!("Conversation moved to {destination}")
            } else {
                format!("{} moved to {destination}", conversations(count))
            },
            events,
        );
        result
    }

    /// Deletes the threads: into the trash mailbox when the account has
    /// one, otherwise (or from the trash itself) for good. Only the first
    /// kind can be undone; [`Self::permanent_deletes`] says beforehand
    /// whether any would be the second.
    pub fn delete_threads(
        &mut self,
        thread_ids: &[i64],
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        let mut change = Change::default();
        let result = self.each_thread(
            thread_ids,
            &mut change,
            events,
            |batch, &thread_id, change| {
                let Some(before) = batch.thread_state(thread_id)? else {
                    return Ok(());
                };
                batch.delete_thread(thread_id)?;
                match batch.thread_state(thread_id)? {
                    Some(after) if after.mailbox_id != before.mailbox_id => {
                        change.moved(&before, after.mailbox_id);
                    }
                    _ => {
                        change.destroyed += 1;
                        change.events.push(MailEvent::ThreadDestroyed {
                            thread_id,
                            mailbox_id: before.mailbox_id,
                        });
                    }
                }
                Ok(())
            },
        );
        let count = change.inverses.len() + change.destroyed;
        let label = match (count, change.destroyed) {
            (1, 0) => "Conversation moved to Trash".to_owned(),
            (_, 0) => format!("{} moved to Trash", conversations(count)),
            (1, _) => "Conversation deleted".to_owned(),
            _ => format!("{} deleted", conversations(count)),
        };
        self.record(change, label, events);
        result
    }

    /// How many of the threads [`Self::delete_threads`] would destroy
    /// for good rather than move to the trash: those in their account's
    /// trash mailbox, and those of an account that has none. A frontend
    /// asks before such a delete, which cannot be undone; a plain move to
    /// the trash goes at once. Nothing is changed.
    ///
    /// The store is asked about each thread's place once, in batches, and
    /// about each account's trash once.
    pub fn permanent_deletes(&self, thread_ids: &[i64]) -> Result<usize> {
        let mut trash_of_account: HashMap<i64, Option<i64>> = HashMap::new();
        let mut permanent = 0;
        for thread in self.store.thread_marks(thread_ids, None)? {
            let trash = match trash_of_account.get(&thread.account_id) {
                Some(trash) => *trash,
                None => {
                    let trash = self.store.mailbox_id_by_role(thread.account_id, "trash")?;
                    trash_of_account.insert(thread.account_id, trash);
                    trash
                }
            };
            // As `LocalStore::delete_thread` decides.
            if trash.is_none_or(|trash| trash == thread.mailbox_id) {
                permanent += 1;
            }
        }
        Ok(permanent)
    }

    /// Flags or unflags the threads.
    pub fn set_threads_flagged(
        &mut self,
        thread_ids: &[i64],
        flagged: bool,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        let mut change = Change::default();
        let result = self.each_thread(
            thread_ids,
            &mut change,
            events,
            |batch, &thread_id, change| {
                let Some(before) = batch.thread_state(thread_id)? else {
                    return Ok(());
                };
                batch.set_thread_flagged(thread_id, flagged)?;
                change.flags_changed(before);
                change
                    .events
                    .push(MailEvent::ThreadFlagChanged { thread_id, flagged });
                Ok(())
            },
        );
        let count = change.inverses.len();
        let label = match (count, flagged) {
            (1, true) => "Conversation flagged".to_owned(),
            (_, true) => format!("{} flagged", conversations(count)),
            (1, false) => "Flag removed".to_owned(),
            (_, false) => format!("Flags removed from {}", conversations(count)),
        };
        self.record(change, label, events);
        result
    }

    /// Marks the threads read or unread because the user asked to.
    pub fn set_threads_read(
        &mut self,
        thread_ids: &[i64],
        read: bool,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        let mut change = Change::default();
        let result = self.each_thread(
            thread_ids,
            &mut change,
            events,
            |batch, &thread_id, change| {
                let Some(before) = batch.thread_state(thread_id)? else {
                    return Ok(());
                };
                batch.set_thread_read(thread_id, read)?;
                change.flags_changed(before);
                change
                    .events
                    .push(MailEvent::ThreadReadChanged { thread_id, read });
                Ok(())
            },
        );
        let count = change.inverses.len();
        let state = if read { "read" } else { "unread" };
        let label = if count == 1 {
            format!("Marked as {state}")
        } else {
            format!("{} marked as {state}", conversations(count))
        };
        self.record(change, label, events);
        result
    }

    /// Snoozes the threads until `wake_at` (a UTC timestamp, as
    /// [`zmail_core::time::Stamp::format_utc`] writes it): each moves to
    /// its account's Snoozed folder and comes back to the Inbox, unread,
    /// at that time (the sync service wakes it, ADR 0011). A thread
    /// already snoozed has its time changed. Fails at the first thread of
    /// an account with no Snoozed folder; [`Self::snooze_unavailable`]
    /// says beforehand.
    pub fn snooze_threads(
        &mut self,
        thread_ids: &[i64],
        wake_at: &str,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        let mut change = Change::default();
        let result = self.each_thread(
            thread_ids,
            &mut change,
            events,
            |batch, &thread_id, change| {
                let Some(before) = batch.thread_state(thread_id)? else {
                    return Ok(());
                };
                let was = batch.snooze_wake_time(thread_id)?;
                batch.snooze_thread(thread_id, wake_at)?;
                let to_mailbox_id = current_mailbox_id(batch, thread_id)?;
                change.snooze_changed(&before, to_mailbox_id, was, Some(wake_at.to_owned()));
                Ok(())
            },
        );
        let count = change.inverses.len();
        self.record(
            change,
            if count == 1 {
                "Conversation snoozed".to_owned()
            } else {
                format!("{} snoozed", conversations(count))
            },
            events,
        );
        result
    }

    /// Unsnoozes the threads: each is back in the Inbox at once, as it
    /// is, and will not come back again. A thread snoozed on another
    /// device (in the Snoozed folder with no time recorded here) is moved
    /// back the same way.
    pub fn unsnooze_threads(
        &mut self,
        thread_ids: &[i64],
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        let mut change = Change::default();
        let result = self.each_thread(
            thread_ids,
            &mut change,
            events,
            |batch, &thread_id, change| {
                let Some(before) = batch.thread_state(thread_id)? else {
                    return Ok(());
                };
                let was = batch.snooze_wake_time(thread_id)?;
                batch.unsnooze_thread(thread_id)?;
                let to_mailbox_id = current_mailbox_id(batch, thread_id)?;
                if was.is_none() && to_mailbox_id == before.mailbox_id {
                    return Ok(());
                }
                change.snooze_changed(&before, to_mailbox_id, was, None);
                Ok(())
            },
        );
        let count = change.inverses.len();
        self.record(
            change,
            if count == 1 {
                "Conversation unsnoozed".to_owned()
            } else {
                format!("{} unsnoozed", conversations(count))
            },
            events,
        );
        result
    }

    /// Why the threads cannot be snoozed, or `None` when they can: an
    /// account of theirs is a Proton account (not yet supported), or has
    /// no Snoozed folder yet (the frontend asks the sync service to make
    /// one first). Nothing is changed.
    pub fn snooze_unavailable(&self, thread_ids: &[i64]) -> Result<Option<SnoozeUnavailable>> {
        let mut accounts = Vec::new();
        for thread in self.store.thread_marks(thread_ids, None)? {
            if !accounts.contains(&thread.account_id) {
                accounts.push(thread.account_id);
            }
        }
        for account_id in accounts {
            let protocol = self
                .store
                .sync_target(account_id)?
                .map(|target| target.protocol);
            if protocol == Some(ProtocolKind::Proton) {
                return Ok(Some(SnoozeUnavailable::Proton));
            }
            if self.store.snoozed_mailbox_id(account_id)?.is_none() {
                return Ok(Some(SnoozeUnavailable::NoSnoozedFolder { account_id }));
            }
        }
        Ok(None)
    }

    /// Sets a follow-up reminder on the threads: each comes back to the
    /// Inbox, unread and marked "No reply yet", at `remind_at` (a UTC
    /// timestamp, as [`zmail_core::time::Stamp::format_utc`] writes it)
    /// if nobody has replied by then, and a reply cancels it (ADR 0011,
    /// "Follow-up reminders"). Nothing moves now. A thread with a
    /// reminder has it replaced.
    pub fn remind_if_no_reply(
        &mut self,
        thread_ids: &[i64],
        remind_at: &str,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        let now = zmail_core::time::Stamp::now().format_utc();
        let mut change = Change::default();
        let result = self.each_thread(
            thread_ids,
            &mut change,
            events,
            |batch, &thread_id, change| {
                if batch.thread_state(thread_id)?.is_none() {
                    return Ok(());
                }
                let was = batch.follow_up_reminder(thread_id)?;
                batch.set_follow_up_reminder(thread_id, remind_at, &now)?;
                change.reminder_changed(thread_id, was, Some(remind_at.to_owned()));
                Ok(())
            },
        );
        let count = change.inverses.len();
        self.record(
            change,
            if count == 1 {
                "Reminder set".to_owned()
            } else {
                format!("Reminders set on {}", conversations(count))
            },
            events,
        );
        result
    }

    /// Cancels the threads' follow-up reminders, waiting or come due
    /// ("No reply yet"). Threads without one are left out.
    pub fn cancel_reminders(
        &mut self,
        thread_ids: &[i64],
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        let mut change = Change::default();
        let result = self.each_thread(
            thread_ids,
            &mut change,
            events,
            |batch, &thread_id, change| {
                let Some(was) = batch.follow_up_reminder(thread_id)? else {
                    return Ok(());
                };
                batch.cancel_follow_up_reminder(thread_id)?;
                change.reminder_changed(thread_id, Some(was), None);
                Ok(())
            },
        );
        let count = change.inverses.len();
        self.record(
            change,
            if count == 1 {
                "Reminder cancelled".to_owned()
            } else {
                format!("Reminders cancelled on {}", conversations(count))
            },
            events,
        );
        result
    }

    /// Marks a thread read because it stayed open for
    /// [`MARK_READ_DELAY`]. Opening a message is not something to undo, so
    /// no entry is recorded.
    pub fn mark_opened_thread_read(
        &mut self,
        thread_id: i64,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        self.store.set_thread_read(thread_id, true)?;
        events(MailEvent::ThreadReadChanged {
            thread_id,
            read: true,
        });
        Ok(())
    }

    /// Reverses the most recent recorded change and returns it, or `None`
    /// when there is nothing to undo.
    pub fn undo(&mut self, events: &mut impl FnMut(MailEvent)) -> Result<Option<UndoEntry>> {
        let Some(entry) = self.undo_stack.pop_back() else {
            return Ok(None);
        };
        self.apply_undo(entry, events).map(Some)
    }

    /// Reverses the change `id` if it is still the most recent one, as the
    /// Undo button on its toast does. Returns `None` when it is not (it was
    /// undone already, or a newer change came after it).
    pub fn undo_entry(
        &mut self,
        id: UndoId,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<Option<UndoEntry>> {
        if self.last_undo().is_none_or(|entry| entry.id != id) {
            return Ok(None);
        }
        self.undo(events)
    }

    fn apply_undo(
        &mut self,
        entry: UndoEntry,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<UndoEntry> {
        if entry.inverses.is_empty() {
            bail!("{} can't be undone.", entry.label);
        }
        // Undo what can still be undone; a thread that has gone since
        // (deleted on another device and synced) is skipped.
        let mut missing = 0;
        let mut undone = Change::default();
        self.each_thread(
            &entry.inverses,
            &mut undone,
            events,
            |batch, inverse, undone| {
                let Some(current) = batch.thread_state(inverse.thread_id())? else {
                    missing += 1;
                    return Ok(());
                };
                match inverse {
                    &InverseOp::MoveThread {
                        thread_id,
                        to_mailbox_id,
                    } => {
                        if current.mailbox_id == to_mailbox_id {
                            return Ok(());
                        }
                        batch.move_thread(thread_id, to_mailbox_id)?;
                        undone.events.push(MailEvent::ThreadMoved {
                            thread_id,
                            from_mailbox_id: current.mailbox_id,
                            to_mailbox_id,
                        });
                    }
                    InverseOp::RestoreFlags {
                        thread_id,
                        messages,
                    } => {
                        batch.restore_message_flag_states(*thread_id, messages)?;
                        let restored = batch
                            .thread_state(*thread_id)?
                            .context("the conversation disappeared while undoing")?;
                        if restored.is_flagged() != current.is_flagged() {
                            undone.events.push(MailEvent::ThreadFlagChanged {
                                thread_id: *thread_id,
                                flagged: restored.is_flagged(),
                            });
                        }
                        let read_states = |thread: &ThreadState| {
                            thread
                                .messages
                                .iter()
                                .map(|message| message.is_read)
                                .collect::<Vec<_>>()
                        };
                        if read_states(&restored) != read_states(&current) {
                            undone.events.push(MailEvent::ThreadReadChanged {
                                thread_id: *thread_id,
                                read: restored.is_read(),
                            });
                        }
                    }
                    InverseOp::RestoreSnooze {
                        thread_id,
                        to_mailbox_id,
                        wake_at,
                    } => {
                        batch.restore_snooze(*thread_id, *to_mailbox_id, wake_at.as_deref())?;
                        if current.mailbox_id != *to_mailbox_id {
                            undone.events.push(MailEvent::ThreadMoved {
                                thread_id: *thread_id,
                                from_mailbox_id: current.mailbox_id,
                                to_mailbox_id: *to_mailbox_id,
                            });
                        }
                        undone.events.push(MailEvent::ThreadSnoozed {
                            thread_id: *thread_id,
                            wake_at: wake_at.clone(),
                        });
                    }
                    InverseOp::RestoreReminder {
                        thread_id,
                        reminder,
                    } => {
                        batch.restore_follow_up_reminder(*thread_id, reminder.as_ref())?;
                        undone.events.push(MailEvent::ReminderChanged {
                            thread_id: *thread_id,
                            remind_at: reminder.as_ref().map(|reminder| reminder.remind_at.clone()),
                        });
                    }
                }
                Ok(())
            },
        )?;
        if missing == entry.inverses.len() {
            bail!(
                "{} can't be undone: the mail is no longer here.",
                entry.label
            );
        }
        events(MailEvent::Undone {
            id: entry.id,
            label: entry.label.clone(),
        });
        Ok(entry)
    }

    // -----------------------------------------------------------------------
    // Drafts and the outbox
    // -----------------------------------------------------------------------

    /// Creates a draft and returns its id.
    pub fn create_draft(
        &mut self,
        draft: &NewDraft,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<i64> {
        let draft_id = self.store.create_draft(draft)?;
        events(MailEvent::DraftCreated {
            draft_id,
            account_id: draft.account_id,
        });
        Ok(draft_id)
    }

    /// Creates the draft a reply or forward starts with
    /// ([`reply::DraftStart`]) in account `account_id`: from the identity
    /// the start chose, with a forward's attachments copied in (encrypted
    /// again as the draft's own, ADR 0005). An attachment that cannot be
    /// copied (its file was evicted, say) is left out rather than losing
    /// the draft; the result names it.
    pub fn create_started_draft(
        &mut self,
        account_id: i64,
        start: &reply::DraftStart,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<StartedDraft> {
        let identity_id = start
            .identity_id
            .context("select or configure an account identity before composing")?;
        let draft_id = self.create_draft(
            &NewDraft {
                account_id,
                identity_id,
                to: start.to.clone(),
                cc: start.cc.clone(),
                bcc: Vec::new(),
                subject: start.subject.clone(),
                body: start.body.clone(),
                threading: start.threading.clone(),
            },
            events,
        )?;
        let mut missing_attachments = Vec::new();
        for attachment in &start.attachments {
            if self
                .store
                .add_forwarded_attachment(draft_id, attachment.id)
                .is_err()
            {
                missing_attachments.push(attachment.filename.clone());
            }
        }
        if missing_attachments.len() < start.attachments.len() {
            events(MailEvent::DraftAttachmentsChanged { draft_id });
        }
        Ok(StartedDraft {
            draft_id,
            missing_attachments,
        })
    }

    /// Saves a draft's fields.
    pub fn save_draft(
        &mut self,
        draft_id: i64,
        update: &DraftUpdate,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        self.store.update_draft(draft_id, update)?;
        events(MailEvent::DraftSaved { draft_id });
        Ok(())
    }

    /// Copies the file at `path` into the draft as an attachment.
    pub fn add_draft_attachment(
        &mut self,
        draft_id: i64,
        path: impl AsRef<Path>,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<DraftAttachment> {
        let attachment = self.store.add_draft_attachment(draft_id, path)?;
        events(MailEvent::DraftAttachmentsChanged { draft_id });
        Ok(attachment)
    }

    /// Removes an attachment from a draft.
    pub fn remove_draft_attachment(
        &mut self,
        draft_id: i64,
        attachment_id: i64,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        self.store.remove_draft_attachment(attachment_id)?;
        events(MailEvent::DraftAttachmentsChanged { draft_id });
        Ok(())
    }

    /// Deletes a draft the user gave up on, with its attachments. Fails
    /// for a draft that is queued, sending or sent.
    pub fn delete_draft(
        &mut self,
        draft_id: i64,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        self.store.delete_draft(draft_id)?;
        events(MailEvent::DraftDeleted { draft_id });
        Ok(())
    }

    /// Takes a queued message back before it is sent (Undo Send). Returns
    /// `false` when it is too late: delivery has started.
    pub fn cancel_send(
        &mut self,
        job_id: i64,
        draft_id: i64,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<bool> {
        let cancelled = self.store.cancel_queued_outbox_job(job_id)?;
        if cancelled {
            events(MailEvent::SendCancelled { draft_id });
        }
        Ok(cancelled)
    }

    /// Moves a scheduled message (Send Later) that has not started sending
    /// to `at`. Returns `false` when it is too late: delivery has started,
    /// or the message is no longer scheduled. A time that has passed is
    /// refused (`Refusal::SendTimePassed`).
    pub fn reschedule_send(
        &mut self,
        job_id: i64,
        at: zmail_core::time::Stamp,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<bool> {
        let moved = self.store.reschedule_outbox_job(job_id, at)?;
        if moved {
            events(MailEvent::SendRescheduled { job_id });
        }
        Ok(moved)
    }

    /// Requeues a failed outbox job. The caller asks the sync service to
    /// process the outbox afterwards.
    pub fn retry_outbox_job(
        &mut self,
        job_id: i64,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<()> {
        self.store.retry_outbox_job(job_id)?;
        events(MailEvent::OutboxJobRetried { job_id });
        Ok(())
    }

    /// Forgets every key Zmail saved for the recipient whose keys stopped
    /// outbox job `job_id` (the pins remembered from their contact card
    /// and the keys the user trusted, on the job's account), then requeues
    /// the job, as if Zmail had never seen the card. Returns the job's
    /// account, whose outbox the caller asks the sync service to process.
    ///
    /// `recipient` is the address the user was shown and warned about
    /// ([`zmail_core::key_change::forget_saved_keys_warning`]); if the
    /// job's failure names another, or the job did not stop over a
    /// recipient's keys, nothing is forgotten.
    pub fn forget_saved_keys_and_retry(
        &mut self,
        job_id: i64,
        recipient: &str,
        events: &mut impl FnMut(MailEvent),
    ) -> Result<i64> {
        let job = self
            .store
            .list_outbox_jobs(None)?
            .into_iter()
            .find(|job| job.id == job_id)
            .with_context(|| format!("outbox job {job_id} does not exist"))?;
        let named = zmail_core::key_change::stopped_over_keys(&job)
            .with_context(|| format!("outbox job {job_id} did not stop over a recipient's keys"))?;
        if !named.trim().eq_ignore_ascii_case(recipient.trim()) {
            bail!("outbox job {job_id} stopped over the keys of {named}, not {recipient}");
        }
        self.store.forget_recipient_keys(job.account_id, &named)?;
        self.retry_outbox_job(job_id, events)?;
        Ok(job.account_id)
    }

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    /// Runs `change` on each of `items` (conversations, or the inverses
    /// of an undo), up to [`THREADS_PER_WRITE`] to a store transaction,
    /// and adds what it did to `done`, passing its events on, once that
    /// transaction is saved. A transaction ends early once it has held the
    /// write lock long enough or a sync waits for it
    /// (`ThreadBatch::spent`). Stops at the first item that fails: the
    /// items before it stand, as they would have one at a time.
    fn each_thread<'a, I>(
        &self,
        items: &'a [I],
        done: &mut Change,
        events: &mut impl FnMut(MailEvent),
        mut change: impl FnMut(&ThreadBatch<'_>, &'a I, &mut Change) -> Result<()>,
    ) -> Result<()> {
        let mut next = 0;
        while next < items.len() {
            if next > 0 {
                std::thread::sleep(PAUSE_BETWEEN_WRITES);
            }
            let mut part = Change::default();
            let result = self.store.thread_batch(|batch| {
                let first = next;
                while next < items.len()
                    && next - first < THREADS_PER_WRITE
                    && (next == first || !batch.spent())
                {
                    change(batch, &items[next], &mut part)?;
                    next += 1;
                }
                Ok::<_, anyhow::Error>(())
            })?;
            done.inverses.append(&mut part.inverses);
            done.destroyed += part.destroyed;
            part.events.into_iter().for_each(&mut *events);
            result?;
        }
        Ok(())
    }

    /// Records `change` under `label` if it touched any thread.
    fn record(&mut self, change: Change, label: String, events: &mut impl FnMut(MailEvent)) {
        if change.inverses.is_empty() && change.destroyed == 0 {
            return;
        }
        if self.undo_stack.len() == UNDO_LIMIT {
            self.undo_stack.pop_front();
        }
        let id = UndoId(self.next_undo_id);
        self.next_undo_id += 1;
        events(MailEvent::UndoRecorded {
            id,
            label: label.clone(),
            can_undo: !change.inverses.is_empty(),
        });
        self.undo_stack.push_back(UndoEntry {
            id,
            label,
            inverses: change.inverses,
        });
    }
}

/// The inverses collected while a change runs over its threads.
#[derive(Default)]
struct Change {
    inverses: Vec<InverseOp>,
    /// Threads deleted for good, which have no inverse.
    destroyed: usize,
    /// The events of the part of the change not yet saved, in order.
    events: Vec<MailEvent>,
}

impl Change {
    fn moved(&mut self, before: &ThreadState, to_mailbox_id: i64) {
        self.inverses.push(InverseOp::MoveThread {
            thread_id: before.id,
            to_mailbox_id: before.mailbox_id,
        });
        self.events.push(MailEvent::ThreadMoved {
            thread_id: before.id,
            from_mailbox_id: before.mailbox_id,
            to_mailbox_id,
        });
    }

    /// A snooze change: the thread moved from where `before` had it to
    /// `to_mailbox_id` (perhaps the same), and its snooze from `was` to
    /// `now`.
    fn snooze_changed(
        &mut self,
        before: &ThreadState,
        to_mailbox_id: i64,
        was: Option<String>,
        now: Option<String>,
    ) {
        self.inverses.push(InverseOp::RestoreSnooze {
            thread_id: before.id,
            to_mailbox_id: before.mailbox_id,
            wake_at: was,
        });
        if to_mailbox_id != before.mailbox_id {
            self.events.push(MailEvent::ThreadMoved {
                thread_id: before.id,
                from_mailbox_id: before.mailbox_id,
                to_mailbox_id,
            });
        }
        self.events.push(MailEvent::ThreadSnoozed {
            thread_id: before.id,
            wake_at: now,
        });
    }

    /// A follow-up reminder change: the thread's reminder was `was`, and
    /// now comes due at `now`, or is gone.
    fn reminder_changed(
        &mut self,
        thread_id: i64,
        was: Option<FollowUpReminder>,
        now: Option<String>,
    ) {
        self.inverses.push(InverseOp::RestoreReminder {
            thread_id,
            reminder: was,
        });
        self.events.push(MailEvent::ReminderChanged {
            thread_id,
            remind_at: now,
        });
    }

    fn flags_changed(&mut self, before: ThreadState) {
        self.inverses.push(InverseOp::RestoreFlags {
            thread_id: before.id,
            messages: before.messages,
        });
    }
}

/// Where the batch has left a conversation that was just moved.
fn current_mailbox_id(batch: &ThreadBatch<'_>, thread_id: i64) -> Result<i64> {
    Ok(batch
        .thread_state(thread_id)?
        .context("the conversation disappeared while moving it")?
        .mailbox_id)
}

/// "3 conversations".
fn conversations(count: usize) -> String {
    count_noun(count, "conversation", "conversations")
}

#[cfg(test)]
mod tests;
