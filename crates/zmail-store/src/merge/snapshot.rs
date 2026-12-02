//! Writing a full snapshot in short transactions (#629).
//!
//! An IMAP or JMAP sync writes the account's whole mailbox listing with
//! [`LocalStore::replace_account_snapshot`]. As one transaction it held
//! the store's write lock for about 4 s at 100,000 conversations, and
//! past the 30 s busy timeout at a million, while a change made in the
//! window waited for it on the UI thread (and then failed). It is now
//! written in many transactions, each holding the lock for a bounded
//! time, in four steps:
//!
//! 1. **Plan**, in a read transaction, which takes no lock: the stored
//!    threads of each mailbox the snapshot lists, matched to its threads
//!    by remote thread id. A stored thread the snapshot does not hold is
//!    to be removed; one it holds is noted as there at the start.
//! 2. **Place**: the account's identities and mailboxes, as one
//!    transaction (a handful of rows).
//! 3. **Merge**, chunk by chunk: each incoming thread is found through
//!    the index, compared, and written when it differs, as before.
//! 4. **Remove**: then the planned threads the snapshot does not hold,
//!    then the mailboxes it does not list, a mailbox's threads chunk by
//!    chunk before the mailbox itself.
//!
//! Every transaction leaves the mirror consistent on its own: a mailbox's
//! counters move by the threads that transaction added, removed or
//! changed in whether they have unread messages; the address history
//! adds and takes away the rows it wrote and removed; the search index
//! takes its changed threads; and the triggers of 0049 note every change
//! of a thread's place in a list as each row is written. Additions come
//! before removals, so a conversation the server moved between two
//! mailboxes is briefly in both, never in neither: nothing vanishes and
//! comes back.
//!
//! A write that stops part way (an error, the app quitting) leaves some
//! of the snapshot applied and nothing removed. Each step is idempotent,
//! so the next snapshot finishes it: threads already written compare
//! equal and are skipped, and the removals are planned again from what is
//! stored then.
//!
//! Between transactions other writers run: the window's changes, another
//! account's sync. A change the user made to a conversation stands
//! against the snapshot, which was read from the server before it:
//!
//! - a thread changed in place (read, flagged) is compared and merged
//!   when its turn comes, with the queued write-backs read again for each
//!   transaction, so a change still to be written back keeps its state;
//! - a thread that was in a mailbox at the start and is no longer there
//!   when its turn comes was moved or deleted by the user: it is not
//!   written back into that mailbox;
//! - only threads planned at the start are removed, and only from the
//!   mailbox they were planned in, so a thread the user moved into a
//!   mailbox meanwhile, or a copy the outbox filed, stays.
//!
//! What the user changed is brought up to date by the next sync, once its
//! write-back has reached the server.
//!
//! How long a transaction runs: about [`CHUNK_TARGET`] (250 ms) while
//! nobody waits, so that commits, which write every page a transaction
//! touched, stay few. The rows it takes are set from how long the last
//! ones took, as a thread rewritten costs far more than one compared, and
//! more in a larger mirror. A connection of this process that begins to
//! wait for the lock (`connection::lock_waits`), such as the window's,
//! does not wait for that: the transaction commits at the next thread,
//! and the next one begins only after that connection has had the lock,
//! as SQLite's lock is not fair and the sync would otherwise take it
//! again at once. For [`WAITED_LATELY`] after such a wait, transactions
//! aim at [`CHUNK_TARGET_AFTER_WAIT`] (16 ms), as the user is busy. A
//! connection of another process cannot be seen waiting; a short pause
//! after every transaction ([`GAP`]) lets it in after one. Nor does a
//! waiting connection wait for a large commit: a transaction takes no
//! more rows than the last ones committed in [`COMMIT_TARGET`]. The
//! snapshot checkpoints the write-ahead log itself, between transactions
//! ([`Writer::checkpoint`]).

use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    ffi::c_int,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use zmail_core::AccountSyncSnapshot;

use super::{Changed, finish};
use crate::{
    LocalStore, ThreadMerge, address_history,
    connection::{self, StoreConnection},
    identity_id_map, load_account_mailbox_ids, merge_profile, merge_thread, primary_identity_id,
    protocol_from_db, replace_account_identities, servers,
};

/// How long one transaction of a snapshot aims to hold the write lock,
/// its commit included, while no connection of this process has waited
/// for it lately. Long enough that commits, which write every page a
/// transaction touched, are few: at a million conversations a first sync
/// in 16 ms transactions spent 210 of its 266 s committing. A change made
/// in the window meanwhile does not wait for it: the connection's wait is
/// seen at the next thread and the transaction commits then.
const CHUNK_TARGET: Duration = Duration::from_millis(250);

/// The same once a connection of this process has waited within
/// [`WAITED_LATELY`]: a 60 Hz frame. The user is changing things, and the
/// next change should not wait for a long transaction's commit.
const CHUNK_TARGET_AFTER_WAIT: Duration = Duration::from_millis(16);

/// The longest a transaction's commit is let take, as far as the last
/// ones tell: a change made in the window that begins to wait in the
/// middle of a long transaction ends it at the next thread, then waits
/// for its commit, which writes every page the transaction changed. A
/// transaction that only compares commits at once and runs to
/// [`CHUNK_TARGET`]; one that writes many threads, such as a first
/// sync, stops sooner.
const COMMIT_TARGET: Duration = Duration::from_millis(100);

/// How long after a wait transactions stay short.
const WAITED_LATELY: Duration = Duration::from_secs(2);

/// The pause after each transaction that nobody in this process waited
/// for, so that a connection of another process (a terminal UI beside
/// the window), whose wait this process cannot see, finds the lock free
/// when it next polls for it, every millisecond. It then waits for one
/// transaction at most.
const GAP: Duration = Duration::from_millis(2);

/// The message rows the first transaction reads and writes. A thread
/// compared costs its stored and incoming rows, one rewritten twice its
/// incoming rows more. Each transaction after it takes as many as fit in
/// its target at the rate the last ones went, as a rewrite costs a great
/// deal more than a comparison, and more in a larger mirror.
const CHUNK_ROWS_FIRST: usize = 1_000;

/// The fewest and the most rows a transaction takes, whatever the last
/// ones took. Tests write a few rows at a time and nothing else, so every
/// test's small snapshots cross many transactions, the same ones on every
/// run.
const CHUNK_ROWS: std::ops::RangeInclusive<usize> = if cfg!(test) { 5..=5 } else { 32..=100_000 };

/// The frames of write-ahead log after which the snapshot checkpoints
/// before letting a waiting connection in, and at the end: SQLite's
/// default for its automatic checkpoint, which every other connection
/// keeps, so that the waiting connection's commit has none to make.
const CHECKPOINT_FRAMES: i64 = 1_000;

/// The frames after which it checkpoints when nobody waits. A
/// checkpoint copies each page once however many transactions changed
/// it, so fewer, larger ones write less: at a million conversations a
/// first sync spent 48 to 56 s checkpointing at every thousand frames.
const CHECKPOINT_FRAMES_QUIET: i64 = 8_000;

/// The frames of write-ahead log at which the snapshot's checkpoint makes
/// the log start again ([`Writer::checkpoint`]).
const RESTART_FRAMES: i64 = 32_000;

#[cfg(test)]
thread_local! {
    /// Rows per transaction instead of the tests' five.
    pub(crate) static CHUNK_ROWS_FOR_TESTS: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// Told when each transaction of a snapshot on this thread begins
    /// and after it commits; an error stops the snapshot there, as a
    /// crash would.
    #[allow(clippy::type_complexity)]
    pub(crate) static CHUNK_EVENTS: std::cell::RefCell<Option<Box<dyn FnMut(ChunkEvent) -> Result<()>>>> =
        const { std::cell::RefCell::new(None) };
    /// Whether a transaction ends early, and the next waits, for another
    /// connection of the process waiting for the lock, as outside tests.
    /// Off by default: the tests' connections to their own stores share
    /// the count of waits.
    pub(crate) static YIELDS_IN_TESTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What [`CHUNK_EVENTS`] is told.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChunkEvent {
    /// A transaction has taken the write lock.
    Began,
    /// It committed.
    Committed,
}

#[cfg(test)]
fn chunk_event(event: ChunkEvent) -> Result<()> {
    let hook = CHUNK_EVENTS.with(|hook| hook.borrow_mut().take());
    let Some(mut hook) = hook else {
        return Ok(());
    };
    let result = hook(event);
    CHUNK_EVENTS.with(|slot| *slot.borrow_mut() = Some(hook));
    result
}

/// Whether to end transactions for waiting writers.
fn yields() -> bool {
    #[cfg(test)]
    return YIELDS_IN_TESTS.with(std::cell::Cell::get);
    #[cfg(not(test))]
    true
}

impl LocalStore {
    /// [`LocalStore::replace_account_snapshot`], in short transactions
    /// (see the module docs).
    pub(crate) fn write_snapshot_in_chunks(
        &self,
        account_id: i64,
        source: Option<(&str, &str)>,
        snapshot: &AccountSyncSnapshot,
    ) -> Result<()> {
        let mut conn = self.connection()?;
        let mut lap = merge_profile::Lap::start();
        let plan = Plan::read(&mut conn, account_id, snapshot)?;
        lap.mark(merge_profile::MergePhase::Context);
        let mut writer = Writer::new(conn, account_id, source)?;

        let placement = writer
            .transaction(|transaction, _, _| Placement::write(transaction, account_id, snapshot))?;

        let mut cursor = Cursor::default();
        while cursor.mailbox < snapshot.mailboxes.len() {
            writer.transaction(|transaction, pending, budget| {
                merge_chunk(
                    transaction,
                    account_id,
                    pending,
                    budget,
                    snapshot,
                    &plan,
                    &placement,
                    &mut cursor,
                )
            })?;
        }

        for (planned, placed) in plan.mailboxes.iter().zip(&placement.mailboxes) {
            // A mailbox removed and made again since the plan was read
            // holds none of the planned threads.
            let Some(planned) = planned.as_ref().filter(|planned| planned.id == placed.id) else {
                continue;
            };
            let mut next = 0;
            while next < planned.stale.len() {
                writer.transaction(|transaction, _, budget| {
                    prune_chunk(
                        transaction,
                        account_id,
                        budget,
                        placed,
                        &planned.stale,
                        &mut next,
                    )
                })?;
            }
        }

        for removed in &placement.removed {
            let mut gone = false;
            while !gone {
                gone = writer.transaction(|transaction, _, budget| {
                    remove_mailbox_chunk(transaction, account_id, budget, removed)
                })?;
            }
        }
        Ok(())
    }
}

/// The transactions of one snapshot, on one connection.
struct Writer<'a> {
    conn: StoreConnection,
    account_id: i64,
    /// The server the snapshot was read from, checked in every
    /// transaction (#469).
    source: Option<(&'a str, &'a str)>,
    pending: Pending,
    /// How long a row has taken lately, lock and commit included; none
    /// before the first transaction that did any.
    per_row: Option<Duration>,
    /// The share of a transaction's time its commit has taken lately.
    commit_share: f64,
    /// How long a row's share of the commit has taken lately.
    commit_per_row: Option<Duration>,
    /// When a connection of this process last waited for the lock.
    waited_at: Option<Instant>,
    /// The frames in the write-ahead log after the last commit, as the
    /// WAL hook reports them.
    wal_frames: Arc<AtomicI64>,
}

impl<'a> Writer<'a> {
    /// Takes over checkpointing on `conn` for the snapshot (see
    /// [`Writer::checkpoint`]).
    fn new(
        mut conn: StoreConnection,
        account_id: i64,
        source: Option<(&'a str, &'a str)>,
    ) -> Result<Self> {
        let wal_frames = Arc::new(AtomicI64::new(0));
        let frames = wal_frames.clone();
        // In place of SQLite's automatic checkpoint, which the hook
        // replaces on this connection.
        conn.wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, pages: c_int| {
            frames.store(i64::from(pages), Ordering::Relaxed);
            Ok(())
        }))
        .context("failed to watch the write-ahead log")?;
        Ok(Self {
            conn,
            account_id,
            source,
            pending: Pending::default(),
            per_row: None,
            commit_share: 0.0,
            commit_per_row: None,
            waited_at: None,
            wal_frames,
        })
    }

    /// Runs `write` in one write transaction with its [`Budget`] and
    /// commits it, checkpoints when the log has grown, then lets in a
    /// connection that waited for it.
    fn transaction<T>(
        &mut self,
        write: impl FnOnce(&Transaction<'_>, &mut Pending, &mut Budget) -> Result<T>,
    ) -> Result<T> {
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("failed to begin the snapshot transaction")?;
        let target = if self
            .waited_at
            .is_some_and(|waited| waited.elapsed() < WAITED_LATELY)
        {
            CHUNK_TARGET_AFTER_WAIT
        } else {
            CHUNK_TARGET
        };
        let fit = |time: Duration, per_row: Duration| {
            (time.as_nanos() / per_row.as_nanos().max(1)).min(usize::MAX as u128) as usize
        };
        let rows = match (self.per_row, self.commit_per_row) {
            // As many as fit in the target, and whose commit fits in
            // COMMIT_TARGET: a change made in the window ends the
            // transaction early, but waits for that commit.
            (Some(per_row), Some(commit_per_row)) => {
                fit(target, per_row).min(fit(COMMIT_TARGET, commit_per_row))
            }
            _ => CHUNK_ROWS_FIRST,
        };
        // The commit comes after the rows: they stop in time for it.
        let work = target.mul_f64(1.0 - self.commit_share).max(target / 8);
        let mut budget = Budget::start(rows.clamp(*CHUNK_ROWS.start(), *CHUNK_ROWS.end()), work);
        #[cfg(test)]
        chunk_event(ChunkEvent::Began)?;
        if let Some((endpoint, username)) = self.source {
            check_source(&transaction, self.account_id, endpoint, username)?;
        }
        let result = write(&transaction, &mut self.pending, &mut budget)?;
        let mut lap = merge_profile::Lap::start();
        let committing = Instant::now();
        transaction
            .commit()
            .context("failed to commit the snapshot transaction")?;
        lap.mark(merge_profile::MergePhase::Commit);
        let held = budget.started.elapsed();
        let committed = committing.elapsed();
        merge_profile::record_transaction(held, committed);
        if budget.rows > 0 {
            let share = committed.as_secs_f64() / held.as_secs_f64().max(1e-9);
            self.commit_share = (self.commit_share + share.min(0.9)) / 2.0;
            let rate = committed / budget.rows as u32;
            self.commit_per_row = Some(match self.commit_per_row {
                Some(last) => (last + rate) / 2,
                None => rate,
            });
            // Averaged with the last, so one slow commit does not halve
            // the next transaction.
            let rate = held / budget.rows as u32;
            self.per_row = Some(match self.per_row {
                Some(last) => (last + rate) / 2,
                None => rate,
            });
        }
        #[cfg(test)]
        chunk_event(ChunkEvent::Committed)?;
        let waited = yields() && budget.waited();
        self.checkpoint(if waited {
            CHECKPOINT_FRAMES
        } else {
            CHECKPOINT_FRAMES_QUIET
        })?;
        if yields() {
            if waited {
                self.waited_at = Some(Instant::now());
                connection::let_waiting_writers_in();
            } else {
                std::thread::sleep(GAP);
            }
        }
        Ok(result)
    }

    /// Copies the write-ahead log into the database once it holds
    /// `at_frames` frames ([`CHECKPOINT_FRAMES`] before a waiting
    /// connection is let in, [`CHECKPOINT_FRAMES_QUIET`] otherwise, any
    /// at the end), as SQLite's automatic checkpoint would after the
    /// commit. Here rather than in
    /// the commit so that a transaction's time is its lock's alone, and
    /// before a waiting change is let in, so that the change's own commit
    /// has no checkpoint to make (its connection still checkpoints on its
    /// own).
    ///
    /// Passive, so it neither waits for nor holds the write lock. The log
    /// starts again from its beginning when a writer begins after a
    /// complete checkpoint; a change let in while the checkpoint runs
    /// begins before it is complete, so with changes coming that often
    /// the log would grow without end, and every commit, the window's
    /// too, would checkpoint. Once it holds [`RESTART_FRAMES`], the
    /// checkpoint then takes the write lock briefly, as a short
    /// transaction would, and has the log start again.
    fn checkpoint(&mut self, at_frames: i64) -> Result<()> {
        let frames = self.wal_frames.load(Ordering::Relaxed);
        if frames == 0 || frames < at_frames {
            return Ok(());
        }
        let mut lap = merge_profile::Lap::start();
        self.conn
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))
            .context("failed to checkpoint the snapshot's writes")?;
        if frames >= RESTART_FRAMES {
            // The copying is done; this takes the lock only to start the
            // log again, and without waiting: when another connection
            // writes or reads the log, a later checkpoint does it.
            let started = Instant::now();
            connection::without_waiting(&mut self.conn, |conn| {
                conn.query_row("PRAGMA wal_checkpoint(RESTART)", [], |_| Ok(()))
            })?
            .context("failed to checkpoint the snapshot's writes")?;
            merge_profile::record_restart(started.elapsed());
        }
        lap.mark(merge_profile::MergePhase::Checkpoint);
        self.wal_frames.store(0, Ordering::Relaxed);
        Ok(())
    }
}

impl Drop for Writer<'_> {
    /// Gives the connection back SQLite's automatic checkpoint.
    fn drop(&mut self) {
        let _ = self.checkpoint(1);
        let _ = self
            .conn
            .wal_hook(None::<fn(&mut rusqlite::hooks::Wal, c_int) -> rusqlite::Result<()>>);
        let _ = self
            .conn
            .execute_batch(&format!("PRAGMA wal_autocheckpoint = {CHECKPOINT_FRAMES}"));
    }
}

/// Refuses the write when the account's server settings changed since
/// the sync read the snapshot from `endpoint` and `username` (#469).
fn check_source(
    transaction: &Transaction<'_>,
    account_id: i64,
    endpoint: &str,
    username: &str,
) -> Result<()> {
    let current = transaction
        .prepare_cached("SELECT protocol_kind, endpoint, username FROM accounts WHERE id = ?1")?
        .query_row(params![account_id], |row| {
            Ok((
                protocol_from_db(row.get::<_, String>(0)?)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .optional()
        .context("failed to read the account's server")?;
    let same = current.is_some_and(|(protocol, current_endpoint, current_username)| {
        servers::same_login(
            protocol,
            (endpoint, username),
            (&current_endpoint, &current_username),
        )
    });
    if !same {
        bail!(
            "the account's server settings changed during the sync, so the mail it read from the old server was not kept"
        );
    }
    Ok(())
}

/// How much one transaction may still do: rows, time, and whether
/// another connection has begun to wait for the lock.
struct Budget {
    /// When the transaction took the lock.
    started: Instant,
    rows: usize,
    limit: usize,
    time: Option<Duration>,
    /// [`connection::lock_waits`] when the transaction took the lock, so
    /// its own wait for it does not count.
    waits: u64,
}

impl Budget {
    fn start(rows: usize, time: Duration) -> Self {
        #[cfg(test)]
        let limit = CHUNK_ROWS_FOR_TESTS
            .with(std::cell::Cell::get)
            .unwrap_or(rows);
        #[cfg(not(test))]
        let limit = rows;
        Self {
            started: Instant::now(),
            rows: 0,
            limit,
            time: (!cfg!(test)).then_some(time),
            waits: connection::lock_waits(),
        }
    }

    fn spend(&mut self, rows: usize) {
        self.rows += rows;
    }

    /// Whether the transaction should commit now: its rows or its time
    /// are used up, or a window change is waiting for it.
    fn spent(&self) -> bool {
        self.rows >= self.limit
            || self.time.is_some_and(|time| self.started.elapsed() >= time)
            || (yields() && self.waited())
    }

    /// Whether another connection of this process has waited for the
    /// lock since the transaction took it.
    fn waited(&self) -> bool {
        connection::lock_waits() != self.waits
    }
}

/// The remote ids of messages with a queued write-back, whose local read
/// and flag state a merge keeps; read again whenever the queue changed.
#[derive(Default)]
struct Pending {
    /// How many write-backs were queued, and the newest's id, when `ids`
    /// was read.
    stamp: Option<(i64, Option<i64>)>,
    ids: HashSet<String>,
}

impl Pending {
    fn refresh(
        &mut self,
        transaction: &Transaction<'_>,
        account_id: i64,
    ) -> Result<&HashSet<String>> {
        let stamp = transaction
            .prepare_cached(
                "SELECT COUNT(*), MAX(id) FROM pending_ops \
                 WHERE account_id = ?1 AND state = 'pending'",
            )?
            .query_row(params![account_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .context("failed to look at the queued write-backs")?;
        if self.stamp != Some(stamp) {
            self.ids = crate::load_pending_op_remote_ids(transaction, account_id)?;
            self.stamp = Some(stamp);
        }
        Ok(&self.ids)
    }
}

/// What step 1 found: for each mailbox of the snapshot that was stored,
/// in the snapshot's order.
struct Plan {
    mailboxes: Vec<Option<PlannedMailbox>>,
}

struct PlannedMailbox {
    /// The mailbox's row id when the plan was read.
    id: i64,
    /// For each of the snapshot's threads in it, whether the mailbox held
    /// a stored copy at the start.
    existed: Vec<bool>,
    /// The stored threads the snapshot does not hold, to remove.
    stale: Vec<i64>,
}

impl Plan {
    /// Reads the plan in a read transaction, which does not take the
    /// write lock.
    fn read(
        conn: &mut StoreConnection,
        account_id: i64,
        snapshot: &AccountSyncSnapshot,
    ) -> Result<Self> {
        let transaction = conn
            .transaction()
            .context("failed to begin reading the stored mailboxes")?;
        let existing = load_account_mailbox_ids(&transaction, account_id)?;
        let mut mailboxes = Vec::with_capacity(snapshot.mailboxes.len());
        for mailbox in &snapshot.mailboxes {
            let Some(stored) = existing.get(&mailbox.name) else {
                mailboxes.push(None);
                continue;
            };
            // The threads a merge would match: those with messages and a
            // remote thread id (one without is always written anew).
            let mut wanted: HashMap<&str, Vec<usize>> = HashMap::new();
            for (index, thread) in mailbox.threads.iter().enumerate() {
                if !thread.messages.is_empty() && !thread.remote_thread_id.is_empty() {
                    wanted
                        .entry(thread.remote_thread_id.as_str())
                        .or_default()
                        .push(index);
                }
            }
            // Of stored threads sharing a remote thread id, the merge
            // writes to the newest; the others go.
            let mut matched: HashMap<&str, i64> = HashMap::new();
            let mut stale = Vec::new();
            let mut statement = transaction
                .prepare_cached("SELECT id, remote_thread_id FROM threads WHERE mailbox_id = ?1")?;
            let rows = statement.query_map(params![stored.id], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
            })?;
            for row in rows {
                let (thread_id, remote_thread_id) =
                    row.context("failed to list the stored threads for the snapshot")?;
                let key = remote_thread_id
                    .as_deref()
                    .and_then(|remote| wanted.get_key_value(remote))
                    .map(|(key, _)| *key);
                match key {
                    Some(key) => match matched.entry(key) {
                        Entry::Occupied(mut kept) => {
                            let other = *kept.get();
                            stale.push(other.min(thread_id));
                            kept.insert(other.max(thread_id));
                        }
                        Entry::Vacant(slot) => {
                            slot.insert(thread_id);
                        }
                    },
                    None => stale.push(thread_id),
                }
            }
            let mut existed = vec![false; mailbox.threads.len()];
            for (key, indices) in &wanted {
                if matched.contains_key(key) {
                    for index in indices {
                        existed[*index] = true;
                    }
                }
            }
            stale.sort_unstable();
            mailboxes.push(Some(PlannedMailbox {
                id: stored.id,
                existed,
                stale,
            }));
        }
        drop(transaction);
        Ok(Self { mailboxes })
    }

    /// Whether thread `index` of snapshot mailbox `mailbox` had a stored
    /// copy in it at the start.
    fn existed(&self, mailbox: usize, index: usize) -> bool {
        self.mailboxes
            .get(mailbox)
            .and_then(Option::as_ref)
            .is_some_and(|planned| planned.existed.get(index).copied().unwrap_or(false))
    }
}

/// A mailbox of the snapshot, as step 2 left it.
struct Placed {
    id: i64,
    /// Whether the history skips its mail.
    junk: bool,
}

/// What step 2 wrote: each of the snapshot's mailboxes, in its order,
/// and the stored mailboxes it does not list.
struct Placement {
    mailboxes: Vec<Placed>,
    removed: Vec<Placed>,
}

impl Placement {
    /// Applies the snapshot's identities and mailboxes.
    fn write(
        transaction: &Transaction<'_>,
        account_id: i64,
        snapshot: &AccountSyncSnapshot,
    ) -> Result<Self> {
        if let Some(identities) = &snapshot.identities {
            replace_account_identities(transaction, account_id, identities)?;
        }
        primary_identity_id(transaction, account_id)?
            .context("cannot apply a mailbox snapshot without identities")?;

        let existing = load_account_mailbox_ids(transaction, account_id)?;
        let mut mail_changed = snapshot.identities.is_some();
        let mut history = address_history::MirrorChanges::default();
        let mut mailboxes = Vec::with_capacity(snapshot.mailboxes.len());
        for (sort_order, mailbox) in snapshot.mailboxes.iter().enumerate() {
            let junk = address_history::is_junk_role(mailbox.role.as_deref());
            let id = match existing.get(&mailbox.name) {
                Some(existing) => {
                    // A mailbox that becomes junk, or stops being junk,
                    // changes whether all of its mail counts: the history
                    // is rebuilt here, and the transactions after follow
                    // the mailbox's new role.
                    if address_history::is_junk_role(existing.role.as_deref()) != junk {
                        history.needs_rebuild();
                        mail_changed = true;
                    }
                    if existing.role.as_deref() != mailbox.role.as_deref()
                        || existing.sort_order != sort_order as i64
                        || existing.delimiter != mailbox.delimiter
                        || existing.parent != mailbox.parent
                    {
                        transaction
                            .execute(
                                r#"
                                UPDATE mailboxes
                                SET role = ?2, sort_order = ?3, delimiter = ?4, parent_name = ?5
                                WHERE id = ?1
                                "#,
                                params![
                                    existing.id,
                                    mailbox.role,
                                    sort_order as i64,
                                    mailbox.delimiter,
                                    mailbox.parent
                                ],
                            )
                            .context("failed to update the mailbox during the snapshot merge")?;
                    }
                    existing.id
                }
                None => {
                    transaction
                        .execute(
                            r#"
                            INSERT INTO mailboxes(
                                account_id, name, role, sort_order, delimiter, parent_name,
                                total_threads, unread_threads
                            )
                            VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0)
                            "#,
                            params![
                                account_id,
                                mailbox.name,
                                mailbox.role,
                                sort_order as i64,
                                mailbox.delimiter,
                                mailbox.parent
                            ],
                        )
                        .context("failed to insert the mailbox during the snapshot merge")?;
                    transaction.last_insert_rowid()
                }
            };
            mailboxes.push(Placed { id, junk });
        }

        let listed: HashSet<&str> = snapshot
            .mailboxes
            .iter()
            .map(|mailbox| mailbox.name.as_str())
            .collect();
        let mut removed: Vec<Placed> = existing
            .iter()
            .filter(|(name, _)| !listed.contains(name.as_str()))
            .map(|(_, mailbox)| Placed {
                id: mailbox.id,
                junk: address_history::is_junk_role(mailbox.role.as_deref()),
            })
            .collect();
        removed.sort_by_key(|mailbox| mailbox.id);

        // Autocomplete follows the account's addresses and the junk
        // mailboxes: rebuilt when either changed, or when it was stale.
        if mail_changed {
            address_history::apply_mirror_changes(transaction, account_id, history)?;
        }
        Ok(Self { mailboxes, removed })
    }
}

/// Where step 3 has got to: the next thread to merge.
#[derive(Default)]
struct Cursor {
    mailbox: usize,
    thread: usize,
}

/// Merges the snapshot's next threads, as many as one transaction's
/// budget allows.
#[allow(clippy::too_many_arguments)]
fn merge_chunk(
    transaction: &Transaction<'_>,
    account_id: i64,
    pending: &mut Pending,
    budget: &mut Budget,
    snapshot: &AccountSyncSnapshot,
    plan: &Plan,
    placement: &Placement,
    cursor: &mut Cursor,
) -> Result<()> {
    let mut lap = merge_profile::Lap::start();
    // Read in every transaction: the user may have changed them since
    // the last.
    let pending_remote_ids = pending.refresh(transaction, account_id)?;
    let identity_map = identity_id_map(transaction, account_id)?;
    let fallback_identity_id = primary_identity_id(transaction, account_id)?
        .context("cannot apply a mailbox snapshot without identities")?;
    lap.mark(merge_profile::MergePhase::Context);
    let mut changed = Changed::default();
    let mut lookup = transaction.prepare_cached(
        "SELECT id FROM threads WHERE mailbox_id = ?1 AND remote_thread_id = ?2 \
         ORDER BY id DESC LIMIT 1",
    )?;
    while !budget.spent() {
        let Some(mailbox) = snapshot.mailboxes.get(cursor.mailbox) else {
            break;
        };
        let Some(thread) = mailbox.threads.get(cursor.thread) else {
            cursor.mailbox += 1;
            cursor.thread = 0;
            continue;
        };
        let index = cursor.thread;
        cursor.thread += 1;
        if thread.messages.is_empty() {
            continue;
        }
        let placed = &placement.mailboxes[cursor.mailbox];
        let existing: Option<i64> = if thread.remote_thread_id.is_empty() {
            None
        } else {
            lookup
                .query_row(params![placed.id, thread.remote_thread_id], |row| {
                    row.get(0)
                })
                .optional()
                .context("failed to look up the stored thread during the snapshot merge")?
        };
        if existing.is_none() && plan.existed(cursor.mailbox, index) {
            // It was here when the snapshot began and is gone: the user
            // moved or deleted it since, after the server listed it.
            budget.spend(1);
            continue;
        }
        let merged = merge_thread(
            transaction,
            placed.id,
            thread,
            existing,
            &ThreadMerge {
                identity_map: &identity_map,
                fallback_identity_id,
                pending_remote_ids,
                junk: placed.junk,
            },
            &mut changed.history,
        )?;
        budget.spend(merged.rows);
        if merged.written {
            changed.counters_move(placed.id, i64::from(merged.new), merged.unread_change);
        }
    }
    drop(lookup);
    lap.mark(merge_profile::MergePhase::Write);
    finish(transaction, account_id, changed)
}

/// Removes the next of a mailbox's planned threads the snapshot does not
/// hold, as many as one transaction's budget allows. A thread no longer
/// in the mailbox, which the user moved or deleted, is left alone.
fn prune_chunk(
    transaction: &Transaction<'_>,
    account_id: i64,
    budget: &mut Budget,
    placed: &Placed,
    stale: &[i64],
    next: &mut usize,
) -> Result<()> {
    let mut lap = merge_profile::Lap::start();
    let mut changed = Changed::default();
    while !budget.spent() {
        let Some(&thread_id) = stale.get(*next) else {
            break;
        };
        *next += 1;
        budget.spend(1);
        let found: Option<(i64, bool)> = transaction
            .prepare_cached("SELECT mailbox_id, unread_count > 0 FROM threads WHERE id = ?1")?
            .query_row(params![thread_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()
            .context("failed to look at a thread missing from the snapshot")?;
        if found.is_some_and(|(mailbox_id, _)| mailbox_id == placed.id) {
            let unread = found.is_some_and(|(_, unread)| unread);
            budget.spend(remove_thread(
                transaction,
                thread_id,
                placed.junk,
                &mut changed,
            )?);
            changed.counters_move(placed.id, -1, -i64::from(unread));
        }
    }
    lap.mark(merge_profile::MergePhase::Leave);
    finish(transaction, account_id, changed)
}

/// Removes a mailbox the snapshot does not list: its threads first, as
/// many as one transaction's budget allows, then, once it holds none, the
/// mailbox. Returns whether the mailbox is gone.
fn remove_mailbox_chunk(
    transaction: &Transaction<'_>,
    account_id: i64,
    budget: &mut Budget,
    removed: &Placed,
) -> Result<bool> {
    let mut lap = merge_profile::Lap::start();
    let mut changed = Changed::default();
    let mut gone = false;
    while !budget.spent() {
        let threads: Vec<(i64, bool)> = transaction
            .prepare_cached(
                "SELECT id, unread_count > 0 FROM threads WHERE mailbox_id = ?1 \
                 ORDER BY id LIMIT 64",
            )?
            .query_map(params![removed.id], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()
            .context("failed to list the threads of a mailbox missing from the snapshot")?;
        if threads.is_empty() {
            let deleted = transaction
                .prepare_cached("DELETE FROM mailboxes WHERE id = ?1")?
                .execute(params![removed.id])
                .context("failed to remove a mailbox missing from the snapshot")?;
            if deleted > 0 {
                changed.removed_from(removed.id);
            }
            gone = true;
            break;
        }
        for (thread_id, unread) in threads {
            if budget.spent() {
                break;
            }
            budget.spend(1 + remove_thread(transaction, thread_id, removed.junk, &mut changed)?);
            changed.counters_move(removed.id, -1, -i64::from(unread));
        }
    }
    lap.mark(merge_profile::MergePhase::Leave);
    finish(transaction, account_id, changed)?;
    Ok(gone)
}

/// Deletes a thread, taking its mail out of the history unless its
/// mailbox is junk; returns the rows that weigh in a transaction's
/// budget: twice the message rows it read, as deleting them costs about
/// what writing them does.
fn remove_thread(
    transaction: &Transaction<'_>,
    thread_id: i64,
    junk: bool,
    changed: &mut Changed,
) -> Result<usize> {
    let mut rows = 0;
    if !junk {
        let uses = address_history::stored_address_uses(transaction, thread_id)?;
        rows = 2 * uses.len();
        changed.history.removed(false, uses);
    }
    transaction
        .prepare_cached("DELETE FROM threads WHERE id = ?1")?
        .execute(params![thread_id])
        .context("failed to remove a thread missing from the snapshot")?;
    Ok(rows)
}

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod tests;
