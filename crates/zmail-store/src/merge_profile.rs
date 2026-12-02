//! Where a write to the mirror spends its time, for the backfill
//! benchmark (#478, `benches/backfill.rs`, `docs/performance.md`).
//!
//! [`profile_merge`] runs a store call and returns how long each part of
//! [`LocalStore::merge_account_snapshot`](crate::LocalStore::merge_account_snapshot),
//! [`LocalStore::apply_mail_delta`](crate::LocalStore::apply_mail_delta) or
//! [`LocalStore::replace_account_snapshot`](crate::LocalStore::replace_account_snapshot)
//! took on the calling thread. Outside it the laps cost one thread-local
//! read each.

use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

/// The parts of a write to the mirror, in the order they run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergePhase {
    /// Reading the account's identities, mailboxes and queued write-backs.
    Context,
    /// A delta's messages leaving the places they no longer have.
    Leave,
    /// Finding the stored conversations the incoming ones belong to.
    Match,
    /// Comparing and writing conversations and messages.
    Write,
    /// The changed mailboxes' thread and unread counts.
    Counters,
    /// The address history for recipient autocomplete.
    AddressHistory,
    /// The full-text index of the changed conversations.
    SearchIndex,
    /// Committing the transaction.
    Commit,
    /// Copying the write-ahead log into the database, which a full
    /// snapshot does itself between its transactions (#629).
    Checkpoint,
}

impl MergePhase {
    /// Every phase, in the order they run.
    pub const ALL: [Self; 9] = [
        Self::Context,
        Self::Leave,
        Self::Match,
        Self::Write,
        Self::Counters,
        Self::AddressHistory,
        Self::SearchIndex,
        Self::Commit,
        Self::Checkpoint,
    ];

    /// A short name for tables.
    pub fn name(self) -> &'static str {
        match self {
            Self::Context => "context",
            Self::Leave => "leave old places",
            Self::Match => "match stored threads",
            Self::Write => "compare and write",
            Self::Counters => "mailbox counters",
            Self::AddressHistory => "address history",
            Self::SearchIndex => "search index",
            Self::Commit => "commit",
            Self::Checkpoint => "checkpoint",
        }
    }
}

/// How long each phase of the profiled writes took, and how long they
/// held the store's write lock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MergeProfile {
    phases: [Duration; MergePhase::ALL.len()],
    transactions: usize,
    longest_transaction: Duration,
    longest_transaction_commit: Duration,
    restarts: usize,
    longest_restart: Duration,
}

impl MergeProfile {
    /// The time spent in `phase`.
    pub fn phase(&self, phase: MergePhase) -> Duration {
        self.phases[phase as usize]
    }

    /// The time spent in every phase together.
    pub fn total(&self) -> Duration {
        self.phases.iter().sum()
    }

    /// The write transactions a full snapshot committed (#629); other
    /// writes are not counted.
    pub fn transactions(&self) -> usize {
        self.transactions
    }

    /// The longest of those transactions, from taking the write lock to
    /// committing: the longest a change made in the window meanwhile
    /// could wait for it.
    pub fn longest_transaction(&self) -> Duration {
        self.longest_transaction
    }

    /// How much of [`Self::longest_transaction`] was its commit.
    pub fn longest_transaction_commit(&self) -> Duration {
        self.longest_transaction_commit
    }

    /// The checkpoints a full snapshot made that took the write lock to
    /// have the log start again, and the longest of them.
    pub fn restarts(&self) -> (usize, Duration) {
        (self.restarts, self.longest_restart)
    }
}

thread_local! {
    static ACTIVE: RefCell<Option<MergeProfile>> = const { RefCell::new(None) };
}

/// Runs `write` and returns its result with the time each phase of the
/// mirror writes it made on this thread took.
pub fn profile_merge<T>(write: impl FnOnce() -> T) -> (T, MergeProfile) {
    ACTIVE.with(|active| *active.borrow_mut() = Some(MergeProfile::default()));
    let result = write();
    let profile = ACTIVE
        .with(|active| active.borrow_mut().take())
        .unwrap_or_default();
    (result, profile)
}

/// Times consecutive parts of a write: each [`Lap::mark`] books the time
/// since the one before to a phase.
pub(crate) struct Lap(Option<Instant>);

impl Lap {
    pub(crate) fn start() -> Self {
        let active = ACTIVE.with(|active| active.borrow().is_some());
        Self(active.then(Instant::now))
    }

    pub(crate) fn mark(&mut self, phase: MergePhase) {
        let Some(since) = self.0 else {
            return;
        };
        let now = Instant::now();
        ACTIVE.with(|active| {
            if let Some(profile) = active.borrow_mut().as_mut() {
                profile.phases[phase as usize] += now - since;
            }
        });
        self.0 = Some(now);
    }
}

/// Notes a write transaction that held the lock for `held`, `commit` of
/// it committing.
pub(crate) fn record_transaction(held: Duration, commit: Duration) {
    ACTIVE.with(|active| {
        if let Some(profile) = active.borrow_mut().as_mut() {
            profile.transactions += 1;
            if held > profile.longest_transaction {
                profile.longest_transaction = held;
                profile.longest_transaction_commit = commit;
            }
        }
    });
}

/// Notes a checkpoint that held the lock for `held` to have the log
/// start again.
pub(crate) fn record_restart(held: Duration) {
    ACTIVE.with(|active| {
        if let Some(profile) = active.borrow_mut().as_mut() {
            profile.restarts += 1;
            profile.longest_restart = profile.longest_restart.max(held);
        }
    });
}
