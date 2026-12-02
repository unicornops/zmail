//! The GUI's `MailActions`: the one place the panes change mail.
//!
//! The changes, their undo stack and the events they make live in the
//! GPUI-free [`zmail_actions`] crate, which the terminal UI uses too (ADR
//! 0007, section 8). This wraps that service in a GPUI entity whose
//! subscribers hear each change's [`MailEvent`]s, as before.
//!
//! # Conversation changes off the UI thread (#629)
//!
//! A change to conversations (archive, move, Spam, delete, flag, read,
//! snooze, reminders, and their undo) is not written on the UI thread: it
//! waited there for the store's write lock while a sync held it (up to
//! 0.16 s since #711, seconds before it), and a delete for good or a Spam
//! move did about 2 ms of address-history work per conversation at a
//! million conversations, a second for a select-all of 500. Instead:
//!
//! - The change is queued on a background writer ([`Writer`]), which
//!   writes the queued changes one at a time, in the order they were made,
//!   each in short transactions that let a waiting sync in between them
//!   (`zmail_store::ThreadBatch::spent`). The undo stack lives with the
//!   writer, so an Undo pressed before a change has landed is queued after
//!   it and undoes it.
//! - The window shows the change in the frame it is made in: the queued
//!   change says how it leaves each conversation ([`pending`]), which the
//!   shell applies to what it shows ([`WriteEvent::Queued`]) and to every
//!   read from the store until the change has landed.
//! - When it lands, its [`MailEvent`]s are emitted (the toast with Undo,
//!   the refresh after the change), then [`WriteEvent::Landed`], which says
//!   whether it failed: the shell then reads the store again, which shows
//!   what was saved, and shows the error. Changes land in the order they
//!   were queued.
//! - Quitting writes whatever is still queued before the app exits
//!   ([`Writer::flush`]). Closing the window does not stop the writer.
//!
//! Draft and outbox changes are still written on the UI thread: they
//! share nothing with the undo stack, so they are made through a second
//! service of their own and never wait for a conversation change.

pub(crate) mod pending;

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, VecDeque},
    rc::Rc,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::Result;
use futures_channel::oneshot;
use gpui::{AppContext as _, Context, EventEmitter, Subscription};
use zmail_core::{DraftUpdate, NewDraft};
use zmail_store::LocalStore;

pub(crate) use pending::{Marks, Pending, PendingThread, PendingWrite};
pub(crate) use zmail_actions::{MARK_READ_DELAY, MailEvent, UndoEntry, UndoId};

/// What the shell hears of a queued conversation change, besides the
/// [`MailEvent`]s it makes once written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WriteEvent {
    /// Change `seq` was queued: the shell shows it now, as
    /// [`MailActions::pending`] says it leaves each conversation.
    Queued { seq: u64 },
    /// A queued change was written, or failed, and the store has what it
    /// did. Its events came first.
    Landed(Landed),
}

/// A queued change that was written ([`WriteEvent::Landed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Landed {
    /// The change, as it was shown while it waited.
    pub(crate) write: PendingWrite,
    /// Why it failed, if it did. What it did before failing stands, as it
    /// would have one conversation at a time.
    pub(crate) failed: Option<String>,
    /// What an undo undid, if the change was one.
    pub(crate) undo: Option<UndoLanded>,
}

/// What a queued undo did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UndoLanded {
    /// The change it reversed, or `None` when there was nothing to undo
    /// (or, from a toast, that change was no longer the latest).
    pub(crate) entry: Option<UndoEntry>,
    /// Whether the toast's Undo asked for it, rather than the keyboard.
    pub(crate) from_toast: bool,
}

/// What a queued job did, once written.
enum Done {
    Changed,
    Undone(Option<UndoEntry>),
}

/// A queued job: runs on the writer with its undo stack, telling its
/// events to the callback as each part is saved.
type Run = Box<
    dyn FnOnce(&mut zmail_actions::MailActions, &mut dyn FnMut(MailEvent)) -> Result<Done> + Send,
>;

/// A job that has run: its events and how it ended.
struct Written {
    events: Vec<MailEvent>,
    result: Result<Done, String>,
}

struct Job {
    run: Run,
    landed: oneshot::Sender<Written>,
}

/// The background writer: the queued jobs and the undo stack they share.
///
/// One background task at a time drains the queue, running each job at
/// its head while it holds the undo stack, so jobs run one at a time in
/// the order they were queued, and the others waiting do not hold the
/// executor's threads (the store refresh and search read on them). The
/// task is detached: closing the window does not cancel a change.
struct Writer {
    actions: Mutex<zmail_actions::MailActions>,
    queue: Mutex<Queue>,
    /// How many parts of changes have been saved, counted as each is
    /// committed. A store read the shell started before one was saved may
    /// have read half of a change; the shell drops it
    /// ([`MailActions::writes_stamp`]).
    saved: AtomicU64,
}

/// The jobs waiting, and whether a task is draining them.
#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    draining: bool,
}

impl Writer {
    /// Queues `job`. Returns whether a task has to be started to drain
    /// the queue: none is draining it.
    fn push(&self, job: Job) -> bool {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.jobs.push_back(job);
        !std::mem::replace(&mut queue.draining, true)
    }

    /// Runs the queued jobs until none is left, as the draining task.
    fn drain(&self) {
        while self.run_next(true) {}
    }

    /// Runs the job at the head of the queue, if any is left. Returns
    /// whether one ran. The draining task (`draining`) finding the queue
    /// empty stops draining it, so the next job queued starts another.
    fn run_next(&self, draining: bool) -> bool {
        let mut actions = self.actions.lock().unwrap_or_else(PoisonError::into_inner);
        let job = {
            let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            let job = queue.jobs.pop_front();
            if job.is_none() && draining {
                queue.draining = false;
            }
            job
        };
        let Some(job) = job else {
            return false;
        };
        let mut events = Vec::new();
        let result = (job.run)(&mut actions, &mut |event| {
            self.saved.fetch_add(1, Ordering::Release);
            events.push(event);
        });
        self.saved.fetch_add(1, Ordering::Release);
        let _ = job.landed.send(Written {
            events,
            result: result.map_err(|error| error.to_string()),
        });
        true
    }

    /// Writes every queued job now, on this thread, after the one running,
    /// as quitting does: nothing the user did is lost.
    fn flush(&self) {
        while self.run_next(false) {}
    }
}

/// What a queued change does to each conversation, for the window to
/// show it at once. Where it moves a conversation is the store's to
/// decide; this asks it the same way (the account's archive or trash).
#[derive(Debug, Clone, Copy)]
enum Effect {
    Archive,
    Move {
        to_mailbox_id: i64,
        /// The destination's account: a conversation of another account
        /// stays where it is.
        account_id: Option<i64>,
    },
    Delete,
    Flag(bool),
    Read(bool),
    Snooze,
    Unsnooze,
    /// Nothing the list shows (a reminder).
    Nothing,
}

/// The mail mutation service. One instance lives for the window, owned by
/// the workspace shell and shared with the panes as an `Entity`.
pub(crate) struct MailActions {
    store: Arc<LocalStore>,
    /// Draft and outbox changes, made on the UI thread. They never touch
    /// the undo stack, which is the writer's.
    direct: zmail_actions::MailActions,
    writer: Arc<Writer>,
    /// Shared with the shell and the list, which patch what they read
    /// with it on the UI thread.
    pending: Rc<RefCell<Pending>>,
    next_seq: u64,
    /// Jobs written before an earlier one has landed, waiting for it.
    arrived: BTreeMap<u64, Written>,
    next_to_land: u64,
    /// The queued undos, and whether each came from a toast.
    undos: HashMap<u64, bool>,
    _quit: Subscription,
}

impl EventEmitter<MailEvent> for MailActions {}
impl EventEmitter<WriteEvent> for MailActions {}

/// The callback a change reports its events to: the entity's subscribers.
fn emit<'a>(cx: &'a mut Context<'_, MailActions>) -> impl FnMut(MailEvent) + 'a {
    move |event| cx.emit(event)
}

impl MailActions {
    /// Creates the service over the local store.
    pub(crate) fn new(store: Arc<LocalStore>, cx: &mut Context<Self>) -> Self {
        let writer = Arc::new(Writer {
            actions: Mutex::new(zmail_actions::MailActions::new(store.clone())),
            queue: Mutex::new(Queue::default()),
            saved: AtomicU64::new(0),
        });
        // Quitting while changes wait writes them first: the app's quit
        // waits for this.
        let quit = cx.on_app_quit(|this, _| {
            this.writer.flush();
            async {}
        });
        Self {
            direct: zmail_actions::MailActions::new(store.clone()),
            store,
            writer,
            pending: Rc::default(),
            next_seq: 0,
            arrived: BTreeMap::new(),
            next_to_land: 0,
            undos: HashMap::new(),
            _quit: quit,
        }
    }

    /// The changes queued and not yet written, shared with the views
    /// that patch what they read from the store with them.
    pub(crate) fn pending_handle(&self) -> Rc<RefCell<Pending>> {
        self.pending.clone()
    }

    /// Changes so far: how many were queued and how many parts of them
    /// the writer has saved. A store read started at one stamp and
    /// finished at another may not have what the changes queued in
    /// between did, or have half of one, and is dropped.
    pub(crate) fn writes_stamp(&self) -> (u64, u64) {
        (self.next_seq, self.writer.saved.load(Ordering::Acquire))
    }

    /// The recorded undo entries, oldest first.
    #[cfg(test)]
    pub(crate) fn undo_entries(&self) -> Vec<UndoEntry> {
        self.writer
            .actions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .undo_entries()
            .cloned()
            .collect()
    }

    /// The entry [`Self::undo`] would reverse next.
    #[cfg(test)]
    pub(crate) fn last_undo(&self) -> Option<UndoEntry> {
        self.writer
            .actions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_undo()
            .cloned()
    }

    // -----------------------------------------------------------------------
    // Thread changes (reversible), queued on the writer
    // -----------------------------------------------------------------------

    /// Moves the threads to their account's archive mailbox.
    pub(crate) fn archive_threads(
        &mut self,
        thread_ids: &[i64],
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let ids = thread_ids.to_vec();
        self.submit(
            thread_ids,
            Effect::Archive,
            Box::new(move |actions, events| {
                actions
                    .archive_threads(&ids, &mut |event| events(event))
                    .map(|()| Done::Changed)
            }),
            cx,
        )
    }

    /// Moves the threads to another mailbox of the same account,
    /// `to_account_id`'s (the window shows the move at once only when it
    /// knows it).
    pub(crate) fn move_threads(
        &mut self,
        thread_ids: &[i64],
        to_mailbox_id: i64,
        to_account_id: Option<i64>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let ids = thread_ids.to_vec();
        self.submit(
            thread_ids,
            Effect::Move {
                to_mailbox_id,
                account_id: to_account_id,
            },
            Box::new(move |actions, events| {
                actions
                    .move_threads(&ids, to_mailbox_id, &mut |event| events(event))
                    .map(|()| Done::Changed)
            }),
            cx,
        )
    }

    /// Deletes the threads: into the trash mailbox when the account has
    /// one, otherwise (or from the trash itself) for good. Only the first
    /// kind can be undone.
    pub(crate) fn delete_threads(
        &mut self,
        thread_ids: &[i64],
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let ids = thread_ids.to_vec();
        self.submit(
            thread_ids,
            Effect::Delete,
            Box::new(move |actions, events| {
                actions
                    .delete_threads(&ids, &mut |event| events(event))
                    .map(|()| Done::Changed)
            }),
            cx,
        )
    }

    /// How many of the threads a delete would destroy for good rather
    /// than move to the trash, once the changes still queued have landed:
    /// a conversation a queued change moves into the trash goes for good.
    /// Changes nothing.
    pub(crate) fn permanent_deletes(&self, thread_ids: &[i64]) -> Result<usize> {
        let (queued, stored): (Vec<i64>, Vec<i64>) = thread_ids
            .iter()
            .partition(|thread_id| self.pending.borrow().after(**thread_id).is_some());
        let mut permanent = self.direct.permanent_deletes(&stored)?;
        for thread_id in queued {
            let Some(after) = self.pending.borrow().after(thread_id) else {
                continue;
            };
            // Already deleted for good by a queued change: nothing left.
            let Some(mailbox_id) = after.mailbox_id else {
                continue;
            };
            let trash = self.store.mailbox_id_by_role(after.account_id, "trash")?;
            if trash.is_none_or(|trash| trash == mailbox_id) {
                permanent += 1;
            }
        }
        Ok(permanent)
    }

    /// Flags or unflags the threads.
    pub(crate) fn set_threads_flagged(
        &mut self,
        thread_ids: &[i64],
        flagged: bool,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let ids = thread_ids.to_vec();
        self.submit(
            thread_ids,
            Effect::Flag(flagged),
            Box::new(move |actions, events| {
                actions
                    .set_threads_flagged(&ids, flagged, &mut |event| events(event))
                    .map(|()| Done::Changed)
            }),
            cx,
        )
    }

    /// Marks the threads read or unread because the user asked to.
    pub(crate) fn set_threads_read(
        &mut self,
        thread_ids: &[i64],
        read: bool,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let ids = thread_ids.to_vec();
        self.submit(
            thread_ids,
            Effect::Read(read),
            Box::new(move |actions, events| {
                actions
                    .set_threads_read(&ids, read, &mut |event| events(event))
                    .map(|()| Done::Changed)
            }),
            cx,
        )
    }

    /// Snoozes the threads until `wake_at` (a UTC timestamp): each moves
    /// to its account's Snoozed folder until then.
    pub(crate) fn snooze_threads(
        &mut self,
        thread_ids: &[i64],
        wake_at: &str,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let ids = thread_ids.to_vec();
        let wake_at = wake_at.to_owned();
        self.submit(
            thread_ids,
            Effect::Snooze,
            Box::new(move |actions, events| {
                actions
                    .snooze_threads(&ids, &wake_at, &mut |event| events(event))
                    .map(|()| Done::Changed)
            }),
            cx,
        )
    }

    /// Unsnoozes the threads: back in the Inbox now, as they are.
    pub(crate) fn unsnooze_threads(
        &mut self,
        thread_ids: &[i64],
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let ids = thread_ids.to_vec();
        self.submit(
            thread_ids,
            Effect::Unsnooze,
            Box::new(move |actions, events| {
                actions
                    .unsnooze_threads(&ids, &mut |event| events(event))
                    .map(|()| Done::Changed)
            }),
            cx,
        )
    }

    /// Sets a follow-up reminder on the threads, due at `remind_at` (a
    /// UTC timestamp) unless a reply arrives first.
    pub(crate) fn remind_if_no_reply(
        &mut self,
        thread_ids: &[i64],
        remind_at: &str,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let ids = thread_ids.to_vec();
        let remind_at = remind_at.to_owned();
        self.submit(
            thread_ids,
            Effect::Nothing,
            Box::new(move |actions, events| {
                actions
                    .remind_if_no_reply(&ids, &remind_at, &mut |event| events(event))
                    .map(|()| Done::Changed)
            }),
            cx,
        )
    }

    /// Cancels the threads' follow-up reminders.
    pub(crate) fn cancel_reminders(
        &mut self,
        thread_ids: &[i64],
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let ids = thread_ids.to_vec();
        self.submit(
            thread_ids,
            Effect::Nothing,
            Box::new(move |actions, events| {
                actions
                    .cancel_reminders(&ids, &mut |event| events(event))
                    .map(|()| Done::Changed)
            }),
            cx,
        )
    }

    /// Why the threads cannot be snoozed now, if they cannot. Changes
    /// nothing.
    pub(crate) fn snooze_unavailable(
        &self,
        thread_ids: &[i64],
    ) -> Result<Option<zmail_actions::SnoozeUnavailable>> {
        self.direct.snooze_unavailable(thread_ids)
    }

    /// Marks a thread read because it stayed open in the reader. Opening a
    /// message is not something to undo, so no entry is recorded.
    pub(crate) fn mark_opened_thread_read(
        &mut self,
        thread_id: i64,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.submit(
            &[thread_id],
            Effect::Read(true),
            Box::new(move |actions, events| {
                actions
                    .mark_opened_thread_read(thread_id, &mut |event| events(event))
                    .map(|()| Done::Changed)
            }),
            cx,
        )
    }

    /// Reverses the most recent recorded change, once the changes queued
    /// before it have landed: [`WriteEvent::Landed`] says what it undid.
    pub(crate) fn undo(&mut self, cx: &mut Context<Self>) {
        self.queue_undo(None, cx);
    }

    /// Reverses the change `id` if it is still the most recent one when
    /// its turn comes, as the Undo button on its toast does.
    pub(crate) fn undo_entry(&mut self, id: UndoId, cx: &mut Context<Self>) {
        self.queue_undo(Some(id), cx);
    }

    fn queue_undo(&mut self, id: Option<UndoId>, cx: &mut Context<Self>) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.undos.insert(seq, id.is_some());
        self.pending.borrow_mut().push(PendingWrite {
            seq,
            threads: Vec::new(),
        });
        self.queue(
            seq,
            Box::new(move |actions, events| {
                let entry = match id {
                    Some(id) => actions.undo_entry(id, &mut |event| events(event))?,
                    None => actions.undo(&mut |event| events(event))?,
                };
                Ok(Done::Undone(entry))
            }),
            cx,
        );
        cx.emit(WriteEvent::Queued { seq });
    }

    /// Queues `run`, a change to `thread_ids` that does `effect` to each,
    /// and tells the shell to show it. Fails, queuing nothing, only when
    /// the conversations' marks cannot be read.
    fn submit(
        &mut self,
        thread_ids: &[i64],
        effect: Effect,
        run: Run,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let threads = self.pending_threads(thread_ids, effect)?;
        let seq = self.next_seq;
        self.next_seq += 1;
        self.pending
            .borrow_mut()
            .push(PendingWrite { seq, threads });
        self.queue(seq, run, cx);
        cx.emit(WriteEvent::Queued { seq });
        Ok(())
    }

    /// How `effect` leaves each of `thread_ids`, from the store's marks
    /// as the changes already queued leave them. A conversation already
    /// deleted for good, or one the effect leaves as it is, is left out.
    fn pending_threads(&self, thread_ids: &[i64], effect: Effect) -> Result<Vec<PendingThread>> {
        if matches!(effect, Effect::Nothing) {
            return Ok(Vec::new());
        }
        let marks: HashMap<i64, Marks> = self
            .store
            .thread_marks(thread_ids, None)?
            .iter()
            .map(|marks| (marks.id, Marks::from(marks)))
            .collect();
        let mut roles: HashMap<(i64, &'static str), Option<i64>> = HashMap::new();
        let mut role = |account_id: i64, role: &'static str| -> Result<Option<i64>> {
            if let Some(found) = roles.get(&(account_id, role)) {
                return Ok(*found);
            }
            let found = match role {
                "snoozed" => self.store.snoozed_mailbox_id(account_id)?,
                _ => self.store.mailbox_id_by_role(account_id, role)?,
            };
            roles.insert((account_id, role), found);
            Ok(found)
        };
        let mut threads = Vec::new();
        for &thread_id in thread_ids {
            let Some(before) = self
                .pending
                .borrow()
                .after(thread_id)
                .or_else(|| marks.get(&thread_id).copied())
            else {
                continue;
            };
            if before.mailbox_id.is_none()
                || threads
                    .iter()
                    .any(|t: &PendingThread| t.thread_id == thread_id)
            {
                continue;
            }
            let moved = |mailbox_id: Option<i64>| Marks {
                mailbox_id,
                ..before
            };
            let after = match effect {
                Effect::Archive => role(before.account_id, "archive")?.map(|id| moved(Some(id))),
                Effect::Move {
                    to_mailbox_id,
                    account_id,
                } => (account_id == Some(before.account_id)).then(|| moved(Some(to_mailbox_id))),
                Effect::Delete => match role(before.account_id, "trash")? {
                    Some(trash) if before.mailbox_id != Some(trash) => Some(moved(Some(trash))),
                    _ => Some(moved(None)),
                },
                Effect::Flag(flagged) => Some(Marks { flagged, ..before }),
                Effect::Read(read) => Some(Marks {
                    unread: !read,
                    ..before
                }),
                Effect::Snooze => role(before.account_id, "snoozed")?.map(|id| moved(Some(id))),
                Effect::Unsnooze => {
                    let snoozed = role(before.account_id, "snoozed")?;
                    if snoozed.is_some() && before.mailbox_id == snoozed {
                        role(before.account_id, "inbox")?.map(|id| moved(Some(id)))
                    } else {
                        None
                    }
                }
                Effect::Nothing => None,
            };
            if let Some(after) = after.filter(|after| *after != before) {
                threads.push(PendingThread {
                    thread_id,
                    before,
                    after,
                });
            }
        }
        Ok(threads)
    }

    /// Puts job `seq` on the writer's queue, starting a background task to
    /// drain it unless one is; what the job wrote lands here in order
    /// ([`Self::arrive`]).
    fn queue(&mut self, seq: u64, run: Run, cx: &mut Context<Self>) {
        let (landed, arrives) = oneshot::channel();
        if self.writer.push(Job { run, landed }) {
            let writer = self.writer.clone();
            cx.background_spawn(async move { writer.drain() }).detach();
        }
        cx.spawn(async move |this, cx| {
            // A job dropped unrun (the app was stopped) reports a failure.
            let written = arrives.await.unwrap_or_else(|_| Written {
                events: Vec::new(),
                result: Err("The change wasn't saved.".to_owned()),
            });
            let _ = this.update(cx, |this, cx| this.arrive(seq, written, cx));
        })
        .detach();
    }

    /// Takes job `seq`'s result and lands every job it completes the run
    /// of, in order: each one's events, then [`WriteEvent::Landed`].
    fn arrive(&mut self, seq: u64, written: Written, cx: &mut Context<Self>) {
        self.arrived.insert(seq, written);
        while let Some(written) = self.arrived.remove(&self.next_to_land) {
            let seq = self.next_to_land;
            self.next_to_land += 1;
            let write = self.pending.borrow_mut().remove(seq).unwrap_or_default();
            for event in written.events {
                cx.emit(event);
            }
            let from_toast = self.undos.remove(&seq);
            let (failed, entry) = match written.result {
                Ok(Done::Changed) => (None, None),
                Ok(Done::Undone(entry)) => (None, entry),
                Err(error) => (Some(error), None),
            };
            cx.emit(WriteEvent::Landed(Landed {
                write,
                failed,
                undo: from_toast.map(|from_toast| UndoLanded { entry, from_toast }),
            }));
        }
    }

    // -----------------------------------------------------------------------
    // Drafts and the outbox
    // -----------------------------------------------------------------------
    /// Creates a draft and returns its id.
    pub(crate) fn create_draft(&mut self, draft: &NewDraft, cx: &mut Context<Self>) -> Result<i64> {
        self.direct.create_draft(draft, &mut emit(cx))
    }

    /// Creates the draft a reply or forward starts with: from the identity
    /// it chose, with a forward's attachments copied in.
    pub(crate) fn create_started_draft(
        &mut self,
        account_id: i64,
        start: &zmail_actions::reply::DraftStart,
        cx: &mut Context<Self>,
    ) -> Result<zmail_actions::StartedDraft> {
        self.direct
            .create_started_draft(account_id, start, &mut emit(cx))
    }

    /// Saves a draft's fields.
    pub(crate) fn save_draft(
        &mut self,
        draft_id: i64,
        update: &DraftUpdate,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.direct.save_draft(draft_id, update, &mut emit(cx))
    }

    /// Reports an attachment copied into a draft off the UI thread
    /// (`compose::attaching`), so the shell lists it.
    pub(crate) fn draft_attachments_changed(&mut self, draft_id: i64, cx: &mut Context<Self>) {
        cx.emit(MailEvent::DraftAttachmentsChanged { draft_id });
    }

    /// Removes an attachment from a draft.
    pub(crate) fn remove_draft_attachment(
        &mut self,
        draft_id: i64,
        attachment_id: i64,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.direct
            .remove_draft_attachment(draft_id, attachment_id, &mut emit(cx))
    }

    /// Deletes a draft the user discarded, with its attachments. Fails for
    /// a draft that is queued, sending or sent.
    pub(crate) fn delete_draft(&mut self, draft_id: i64, cx: &mut Context<Self>) -> Result<()> {
        self.direct.delete_draft(draft_id, &mut emit(cx))
    }

    /// Takes a queued message back before it is sent (Undo Send). Returns
    /// `false` when it is too late: delivery has started.
    pub(crate) fn cancel_send(
        &mut self,
        job_id: i64,
        draft_id: i64,
        cx: &mut Context<Self>,
    ) -> Result<bool> {
        self.direct.cancel_send(job_id, draft_id, &mut emit(cx))
    }

    /// Moves a scheduled message (Send Later) to `at`. Returns `false`
    /// when it is too late: delivery has started.
    pub(crate) fn reschedule_send(
        &mut self,
        job_id: i64,
        at: zmail_core::time::Stamp,
        cx: &mut Context<Self>,
    ) -> Result<bool> {
        self.direct.reschedule_send(job_id, at, &mut emit(cx))
    }

    /// Requeues a failed outbox job. The caller asks the sync service to
    /// process the outbox afterwards.
    pub(crate) fn retry_outbox_job(&mut self, job_id: i64, cx: &mut Context<Self>) -> Result<()> {
        self.direct.retry_outbox_job(job_id, &mut emit(cx))
    }
}

/// The wrapper: every change's events reach GPUI subscribers, and the
/// toast's undo by id. The changes themselves are tested in
/// `zmail-actions`.
#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    use gpui::{AppContext as _, Entity, TestAppContext};
    use zmail_core::{
        AccountSyncSnapshot, DraftUpdate, MailboxSnapshot, MessageSnapshot, NewDraft, ProtocolKind,
        ThreadSnapshot,
    };
    use zmail_store::LocalStore;

    use super::{Landed, MailActions, MailEvent, UndoEntry, WriteEvent};

    /// A temporary store with one account holding Inbox, Archive and,
    /// optionally, Trash. The Inbox has two threads: an unread, unflagged
    /// one with one message, and a partly read one with two (the first
    /// read).
    struct Fixture {
        store: Arc<LocalStore>,
        account_id: i64,
        inbox_id: i64,
        archive_id: i64,
        /// The single-message thread.
        thread_id: i64,
        /// The partly read thread.
        other_id: i64,
    }

    fn message(remote_id: &str, is_read: bool, at: &str) -> MessageSnapshot {
        MessageSnapshot {
            remote_id: remote_id.to_owned(),
            identity_email: "ops1@zmail.dev".to_owned(),
            sender: "Kai Santos <kai@example.com>".to_owned(),
            reply_to: None,
            recipients: "ops1@zmail.dev".to_owned(),
            subject: "Quarterly report".to_owned(),
            body_preview: "Numbers attached".to_owned(),
            body_text: Some("Numbers attached".to_owned()),
            sanitized_html: None,
            raw_html: None,
            has_remote_content: false,
            is_read,
            is_flagged: false,
            received_at: at.to_owned(),
            attachments: Vec::new(),
            headers: zmail_core::MessageHeaders {
                captured: true,
                ..Default::default()
            },
        }
    }

    fn fixture(with_trash: bool) -> Fixture {
        let store = Arc::new(LocalStore::open_ephemeral().expect("store opens"));
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account is created");
        let thread = |remote_thread_id: &str, subject: &str, messages: Vec<MessageSnapshot>| {
            ThreadSnapshot {
                remote_thread_id: remote_thread_id.to_owned(),
                subject: subject.to_owned(),
                participants: "Kai Santos".to_owned(),
                preview: "Numbers attached".to_owned(),
                is_flagged: false,
                has_attachments: false,
                unread_count: messages.iter().filter(|message| !message.is_read).count(),
                latest_message_at: messages
                    .last()
                    .map(|message| message.received_at.clone())
                    .unwrap_or_default(),
                messages,
            }
        };
        let mut mailboxes = vec![
            MailboxSnapshot {
                name: "Inbox".to_owned(),
                role: Some("inbox".to_owned()),
                threads: vec![
                    thread(
                        "thread-1",
                        "Quarterly report",
                        vec![message("1", false, "2026-03-21T09:15:00Z")],
                    ),
                    thread(
                        "thread-2",
                        "Offsite plans",
                        vec![
                            message("2", true, "2026-03-20T09:15:00Z"),
                            message("3", false, "2026-03-20T10:15:00Z"),
                        ],
                    ),
                ],
                ..Default::default()
            },
            MailboxSnapshot {
                name: "Archive".to_owned(),
                role: Some("archive".to_owned()),
                threads: Vec::new(),
                ..Default::default()
            },
        ];
        if with_trash {
            mailboxes.push(MailboxSnapshot {
                name: "Trash".to_owned(),
                role: Some("trash".to_owned()),
                threads: Vec::new(),
                ..Default::default()
            });
        }
        store
            .replace_account_snapshot(
                account_id,
                &AccountSyncSnapshot {
                    checkpoint: "test".to_owned(),
                    detail: "test".to_owned(),
                    identities: None,
                    mailboxes,
                },
            )
            .expect("snapshot applies");
        let role = |role: &str| store.mailbox_id_by_role(account_id, role).expect("lookup");
        let inbox_id = role("inbox").expect("inbox exists");
        let archive_id = role("archive").expect("archive exists");
        let threads = store.list_threads(inbox_id, 0..2).expect("threads load");
        Fixture {
            store,
            account_id,
            inbox_id,
            archive_id,
            thread_id: threads[0].id,
            other_id: threads[1].id,
        }
    }

    impl Fixture {
        fn mailbox_of(&self, thread_id: i64) -> Option<i64> {
            self.store
                .thread_state(thread_id)
                .expect("thread state loads")
                .map(|thread| thread.mailbox_id)
        }

        /// Each message's (read, flagged) state.
        fn flags_of(&self, thread_id: i64) -> Vec<(bool, bool)> {
            self.store
                .thread_state(thread_id)
                .expect("thread state loads")
                .expect("thread exists")
                .messages
                .iter()
                .map(|message| (message.is_read, message.is_flagged))
                .collect()
        }
    }

    /// The service plus a log of every event it emits.
    fn service(
        fixture: &Fixture,
        cx: &mut TestAppContext,
    ) -> (Entity<MailActions>, Rc<RefCell<Vec<Heard>>>) {
        let events = Rc::new(RefCell::new(Vec::new()));
        let store = fixture.store.clone();
        let actions = cx.new(|cx| MailActions::new(store, cx));
        let log = events.clone();
        let undos = events.clone();
        cx.update(|cx| {
            cx.subscribe(&actions, move |_, event: &MailEvent, _| {
                log.borrow_mut().push(Heard::Mail(event.clone()));
            })
            .detach();
            cx.subscribe(&actions, move |_, event: &WriteEvent, _| {
                if let WriteEvent::Landed(landed) = event {
                    undos.borrow_mut().push(Heard::Landed(landed.clone()));
                }
            })
            .detach();
        });
        (actions, events)
    }

    /// What the service told its subscribers.
    #[derive(Debug, Clone, PartialEq)]
    enum Heard {
        Mail(MailEvent),
        Landed(Landed),
    }

    /// What the last undo that landed undid.
    fn landed_undo(events: &RefCell<Vec<Heard>>) -> Option<UndoEntry> {
        events.borrow().iter().rev().find_map(|heard| match heard {
            Heard::Landed(Landed {
                undo: Some(undo), ..
            }) => Some(undo.entry.clone()),
            _ => None,
        })?
    }

    /// The mail events heard, in order.
    fn mail_events(events: &RefCell<Vec<Heard>>) -> Vec<MailEvent> {
        events
            .borrow()
            .iter()
            .filter_map(|heard| match heard {
                Heard::Mail(event) => Some(event.clone()),
                Heard::Landed(_) => None,
            })
            .collect()
    }

    /// The labels of the recorded entries in `events`.
    fn recorded(events: &RefCell<Vec<Heard>>) -> Vec<(String, bool)> {
        mail_events(events)
            .iter()
            .filter_map(|event| match event {
                MailEvent::UndoRecorded {
                    label, can_undo, ..
                } => Some((label.clone(), *can_undo)),
                _ => None,
            })
            .collect()
    }

    #[gpui::test]
    fn every_thread_change_and_its_undo_reach_subscribers(cx: &mut TestAppContext) {
        let fixture = fixture(true);
        let (actions, events) = service(&fixture, cx);
        let (thread_id, other_id) = (fixture.thread_id, fixture.other_id);
        let archive_id = fixture.archive_id;

        actions
            .update(cx, |actions, cx| {
                actions.archive_threads(&[thread_id], cx)?;
                actions.move_threads(
                    &[thread_id],
                    fixture.inbox_id,
                    Some(fixture.account_id),
                    cx,
                )?;
                actions.set_threads_flagged(&[thread_id], true, cx)?;
                actions.set_threads_read(&[thread_id], true, cx)?;
                actions.delete_threads(&[other_id], cx)?;
                actions.mark_opened_thread_read(other_id, cx)
            })
            .expect("the changes work");
        cx.run_until_parked();
        assert_eq!(
            recorded(&events),
            [
                ("Conversation archived".to_owned(), true),
                ("Conversation moved to Inbox".to_owned(), true),
                ("Conversation flagged".to_owned(), true),
                ("Marked as read".to_owned(), true),
                ("Conversation moved to Trash".to_owned(), true),
            ]
        );
        assert_eq!(
            mail_events(&events).first(),
            Some(&MailEvent::ThreadMoved {
                thread_id,
                from_mailbox_id: fixture.inbox_id,
                to_mailbox_id: archive_id,
            })
        );
        assert_eq!(
            mail_events(&events).last(),
            Some(&MailEvent::ThreadReadChanged {
                thread_id: other_id,
                read: true,
            })
        );
        actions.read_with(cx, |actions, _| assert_eq!(actions.undo_entries().len(), 5));

        events.borrow_mut().clear();
        actions.update(cx, |actions, cx| actions.undo(cx));
        cx.run_until_parked();
        let undone = landed_undo(&events).map(|entry| entry.label);
        assert_eq!(undone.as_deref(), Some("Conversation moved to Trash"));
        assert_eq!(fixture.mailbox_of(other_id), Some(fixture.inbox_id));
        assert!(matches!(
            mail_events(&events).last(),
            Some(MailEvent::Undone { label, .. }) if label == "Conversation moved to Trash"
        ));
    }

    #[gpui::test]
    fn a_toast_undoes_only_its_own_change(cx: &mut TestAppContext) {
        let fixture = fixture(true);
        let (actions, _events) = service(&fixture, cx);

        actions
            .update(cx, |actions, cx| {
                actions.archive_threads(&[fixture.thread_id], cx)
            })
            .expect("archive works");
        cx.run_until_parked();
        let archived = actions.read_with(cx, |actions, _| {
            actions.last_undo().expect("the archive is recorded").id
        });
        actions
            .update(cx, |actions, cx| {
                actions.set_threads_flagged(&[fixture.other_id], true, cx)
            })
            .expect("flag works");

        // The archive's toast is stale once the flag is the latest change.
        actions.update(cx, |actions, cx| actions.undo_entry(archived, cx));
        cx.run_until_parked();
        assert_eq!(landed_undo(&_events), None);
        assert_eq!(
            fixture.mailbox_of(fixture.thread_id),
            Some(fixture.archive_id)
        );
        assert_eq!(
            fixture.flags_of(fixture.other_id),
            [(true, true), (false, true)]
        );
    }

    #[gpui::test]
    fn draft_changes_write_the_store_and_emit(cx: &mut TestAppContext) {
        let fixture = fixture(true);
        let (actions, events) = service(&fixture, cx);
        let identity_id = fixture
            .store
            .list_identities(fixture.account_id)
            .expect("identities load")[0]
            .id;

        let draft_id = actions
            .update(cx, |actions, cx| {
                actions.create_draft(
                    &NewDraft {
                        account_id: fixture.account_id,
                        identity_id,
                        to: Vec::new(),
                        cc: Vec::new(),
                        bcc: Vec::new(),
                        subject: String::new(),
                        body: String::new(),
                        threading: Default::default(),
                    },
                    cx,
                )
            })
            .expect("draft is created");
        actions
            .update(cx, |actions, cx| {
                actions.save_draft(
                    draft_id,
                    &DraftUpdate {
                        identity_id,
                        to: vec!["kai@example.com".to_owned()],
                        cc: Vec::new(),
                        bcc: Vec::new(),
                        subject: "Hello".to_owned(),
                        body: "Hi Kai".to_owned(),
                    },
                    cx,
                )
            })
            .expect("draft saves");
        let draft = fixture
            .store
            .draft_detail(draft_id)
            .expect("draft loads")
            .expect("draft exists");
        assert_eq!(draft.subject, "Hello");

        let path = std::env::temp_dir().join(format!("zmail-ui-attachment-{draft_id}.txt"));
        std::fs::write(&path, b"attachment").expect("fixture file writes");
        let attachment = fixture
            .store
            .add_draft_attachment(draft_id, &path)
            .expect("attachment is added");
        actions.update(cx, |actions, cx| {
            actions.draft_attachments_changed(draft_id, cx)
        });
        actions
            .update(cx, |actions, cx| {
                actions.remove_draft_attachment(draft_id, attachment.id, cx)
            })
            .expect("attachment is removed");
        let _ = std::fs::remove_file(&path);

        assert_eq!(
            mail_events(&events).as_slice(),
            &[
                MailEvent::DraftCreated {
                    draft_id,
                    account_id: fixture.account_id,
                },
                MailEvent::DraftSaved { draft_id },
                MailEvent::DraftAttachmentsChanged { draft_id },
                MailEvent::DraftAttachmentsChanged { draft_id },
            ]
        );
    }
}
