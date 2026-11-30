//! Rebuilding the search index in the background (#250). Stub: the API
//! the tests drive; implemented in the next commit.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Result;
use rusqlite::Connection;

use crate::{LocalStore, connection};

/// Most documents one copy step copies into the scratch index.
pub const REBUILD_BATCH_DOCUMENTS: usize = 64;
/// Most text one step copies, moves or deletes, in bytes.
pub const REBUILD_BATCH_BYTES: usize = 128 * 1024;
/// Most logged changes one step applies.
pub const REBUILD_BATCH_CHANGES: usize = 64;
/// Most rows one move step copies into the store.
pub const MOVE_BATCH_ROWS: usize = 64;
/// Most rows one retire step deletes.
pub const RETIRE_BATCH_ROWS: usize = 64;
/// Most pages of merging one copy step does.
pub const REBUILD_MERGE_PAGES: usize = 128;
/// The share of the time the rebuild works, in percent.
pub const REBUILD_DUTY_PERCENT: u32 = 10;
/// The shortest sleep after a step.
pub const REBUILD_MIN_PAUSE: Duration = Duration::from_millis(50);
/// The sleep after a step found a lock held.
pub const REBUILD_CONTENDED_PAUSE: Duration = Duration::from_millis(250);
/// Steps between checkpoints.
pub const REBUILD_CHECKPOINT_EVERY: usize = 4;

/// Where the background rebuild stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchIndexRebuild {
    /// Nothing to do.
    Done,
    /// Building the new index outside the store.
    Copying,
    /// Moving it in and bringing it up to date.
    Moving,
    /// Removing the old index.
    Retiring,
}

impl SearchIndexRebuild {
    /// Whether search is still on the old index.
    pub fn is_optimising(self) -> bool {
        false
    }
}

/// How much one step may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RebuildLimits {
    /// Most documents copied.
    pub documents: usize,
    /// Most bytes copied, moved or deleted.
    pub bytes: usize,
    /// Most logged changes applied.
    pub changes: usize,
    /// Most rows moved into the store.
    pub move_rows: usize,
    /// Most rows removed.
    pub retire_rows: usize,
    /// Most pages merged.
    pub merge_pages: usize,
}

impl Default for RebuildLimits {
    fn default() -> Self {
        Self {
            documents: REBUILD_BATCH_DOCUMENTS,
            bytes: REBUILD_BATCH_BYTES,
            changes: REBUILD_BATCH_CHANGES,
            move_rows: MOVE_BATCH_ROWS,
            retire_rows: RETIRE_BATCH_ROWS,
            merge_pages: REBUILD_MERGE_PAGES,
        }
    }
}

/// What one step did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebuildStep {
    /// No rebuild is pending.
    Done,
    /// A lock was held.
    Contended,
    /// Copied documents into the scratch index.
    Copied {
        /// Documents copied.
        documents: usize,
        /// Bytes copied.
        bytes: usize,
        /// Changes looked at.
        changes: usize,
    },
    /// Froze the scratch index.
    Froze,
    /// Moved rows into the store.
    Moved {
        /// Rows moved.
        rows: usize,
    },
    /// Applied logged changes.
    CaughtUp {
        /// Changes applied.
        changes: usize,
    },
    /// Switched the new index in.
    Switched,
    /// Removed rows of the old index.
    Retired {
        /// Rows removed.
        rows: usize,
    },
    /// The rebuild is over.
    Finished,
}

impl RebuildStep {
    /// Whether the step held the store's write lock.
    pub fn held_store_lock(self) -> bool {
        false
    }
}

/// What the gate says before each step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Take the next step.
    Go,
    /// Ask again after this long.
    Wait(Duration),
    /// Stop.
    Stop,
}

/// Decides, before each step, whether the rebuild may run now.
pub trait RebuildGate {
    /// Whether to take the next step.
    fn gate(&self) -> Gate;
}

/// How a run spaces its steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// With sleeps.
    DutyCycle,
    /// Without.
    Flat,
}

/// What a run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RebuildReport {
    /// Steps that did work.
    pub steps: usize,
    /// Documents copied.
    pub documents: usize,
    /// Steps that found a lock held.
    pub contended: usize,
    /// Time working.
    pub busy: Duration,
    /// The longest hold of the store's write lock.
    pub longest_store_lock: Duration,
    /// Time waiting for the gate.
    pub held: Duration,
    /// Time from start to end.
    pub elapsed: Duration,
    /// Whether the rebuild is over.
    pub finished: bool,
}

/// How long to sleep after a step that took `busy`.
pub fn pause_after(busy: Duration) -> Duration {
    let _ = busy;
    Duration::ZERO
}

/// The scratch database's path.
pub(crate) fn scratch_path(store: &Path) -> PathBuf {
    let mut path = OsString::from(store.as_os_str());
    path.push(".search-rebuild");
    PathBuf::from(path)
}

/// The rebuild's own connection.
pub struct SearchRebuilder<'a> {
    _store: &'a LocalStore,
    conn: Connection,
}

impl SearchRebuilder<'_> {
    /// The copy's progress.
    #[cfg(test)]
    pub(crate) fn copy_progress(&mut self) -> Result<Option<(i64, i64)>> {
        Ok(None)
    }

    /// This rebuilder's connection, for tests.
    #[cfg(test)]
    pub(crate) fn connection(&mut self) -> &mut Connection {
        &mut self.conn
    }

    /// Checkpoints. Stub.
    pub fn checkpoint(&self) -> Result<()> {
        Ok(())
    }

    /// Takes one step. Stub.
    pub fn step(&mut self, limits: RebuildLimits) -> Result<RebuildStep> {
        let _ = limits;
        Ok(RebuildStep::Done)
    }
}

impl LocalStore {
    /// Where the rebuild stands. Stub.
    pub fn search_index_rebuild(&self) -> Result<SearchIndexRebuild> {
        Ok(SearchIndexRebuild::Done)
    }

    /// Queues a rebuild. Stub.
    pub fn begin_search_index_rebuild(&self) -> Result<()> {
        Ok(())
    }

    /// The rebuild's own connection.
    pub fn search_index_rebuilder(&self) -> Result<SearchRebuilder<'_>> {
        Ok(SearchRebuilder {
            _store: self,
            conn: connection::open_keyed(self.path(), self.store_key())?,
        })
    }

    /// Takes one step. Stub.
    pub fn search_index_rebuild_step(&self, limits: RebuildLimits) -> Result<RebuildStep> {
        self.search_index_rebuilder()?.step(limits)
    }

    /// Runs the rebuild. Stub.
    pub fn run_search_index_rebuild(
        &self,
        gate: &dyn RebuildGate,
        pace: Pace,
    ) -> Result<RebuildReport> {
        let _ = (gate, pace);
        Ok(RebuildReport::default())
    }
}
