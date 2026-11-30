//! Rebuilding the search index in the background (#250).
//!
//! The search index gained one- and two-character prefix indexes
//! (`prefix='1 2'`), so a short word typed after a full one (`budget r`)
//! reads one prepared doclist instead of merging every indexed term that
//! starts with it. FTS5 fixes its prefix indexes when a table is created,
//! so an older store's index has to be built again: minutes of work on a
//! large store. It is never done while the store opens, and the work that
//! takes long never holds the store's write lock. Migration
//! `0047_search_prefix_index` only creates an empty index in the store
//! (`search_documents_next`) and records that a rebuild is pending
//! (`search_index_rebuild`); the sync service's worker thread
//! (`zmail-sync`'s `search_index.rs`) carries it out in steps
//! ([`SearchRebuilder::step`]):
//!
//! 1. **Copy, outside the store.** The new index is built in a scratch
//!    database beside the store (`<store>.search-rebuild`, encrypted with
//!    the store's key and attached only to the rebuild's own connection).
//!    Each step reads the next documents from the index in use (a read,
//!    which never waits for or blocks a writer) and writes them, and FTS5's
//!    merging of the new index, into the scratch database, under its lock
//!    alone. FTS5 merges a term's whole doclist in one go, which for a
//!    one-letter prefix grows with the mailbox; here that holds up nobody.
//! 2. **Move.** Once everything is copied, the new index's tables are
//!    copied row for row into the store's empty `search_documents_next`
//!    (same definition, so the same index), a few rows a step.
//! 3. **Catch up and switch.** Writes that changed documents since the
//!    copy began are applied to it, a few a step, and the step that applies
//!    the last of them also renames the old index to
//!    `search_documents_retired` and the new one to `search_documents`.
//!    Readers see one or the other, never a mix.
//! 4. **Retire.** The scratch database is deleted, and each step deletes a
//!    few rows of the old index's own tables, then drops what is left. On
//!    a store compacted with incremental auto-vacuum
//!    ([`LocalStore::compact`]), steps also give the freed pages back.
//!
//! **Writes during the rebuild.** Every writer re-indexes the threads it
//! changed in the index in use before it commits ([`crate::flush_search_index`]),
//! and while a rebuild is pending it also logs their ids in
//! `search_rebuild_changes`. Copy steps re-copy logged threads they have
//! already copied (the scratch database records the last log entry it
//! applied), and after the move the catch-up applies every entry logged
//! since. So when the switch commits, the new index holds exactly the old
//! one's documents.
//!
//! **Bounded.** A step that writes the store is one short `IMMEDIATE`
//! transaction of at most [`MOVE_BATCH_ROWS`] or [`RETIRE_BATCH_ROWS`]
//! rows ([`SMALL_ROWS_FACTOR`] times as many of a few bytes each) and
//! about [`STORE_BATCH_BYTES`], or [`REBUILD_BATCH_CHANGES`] re-indexed
//! documents with FTS5's merging off.
//! Copy steps take at most [`REBUILD_BATCH_DOCUMENTS`] documents, about
//! [`REBUILD_BATCH_BYTES`] of text and [`REBUILD_MERGE_PAGES`] pages of
//! merging, and hold no lock of the store's. No step waits for a lock:
//! when one is held, the step does nothing ([`RebuildStep::Contended`]).
//!
//! **Polite.** [`LocalStore::run_search_index_rebuild`] checkpoints the
//! write-ahead logs itself, in small pieces: the store's after every step
//! that wrote it, the scratch database's every
//! [`REBUILD_SCRATCH_CHECKPOINT_EVERY`] copy steps; its connection never
//! does inside a step, so a user's action or a sync never pays for
//! copying the rebuild's pages, and a step's time is the time it holds its
//! locks. After each step it sleeps for the longer of nine times as long
//! as it worked (at least [`REBUILD_MIN_PAUSE`]), so it works at most
//! [`REBUILD_DUTY_PERCENT`] of the time, and the time what it wrote takes
//! at [`REBUILD_IO_BYTES_PER_SECOND`] ([`io_pause`]). Before each step it
//! asks its [`RebuildGate`] whether to wait (a sync writing, the user
//! active, battery power, indexing off) or stop, and before a phase that
//! writes a copy of the index, whether the disk has room for it.
//!
//! **Resumable and idempotent.** Each step commits its own progress, so a
//! crash or quit loses at most the step in flight. The scratch database is
//! disposable: when it is missing, unreadable (the store's key was rotated)
//! or from another rebuild, the copy starts again. Once over, steps do
//! nothing. A store that never runs the rebuild keeps searching its old
//! index, which gives the same results, slower for short words.

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use rusqlite::{Connection, ErrorCode, OptionalExtension, params, types::Value};

use crate::{LocalStore, connection};

/// Most documents one copy step copies into the scratch index.
pub const REBUILD_BATCH_DOCUMENTS: usize = 32;
/// Most text one copy step copies into the scratch index; a single
/// larger document goes alone.
pub const REBUILD_BATCH_BYTES: usize = 64 * 1024;
/// Most bytes of documents or index pages one move or retire step moves
/// into or deletes from the store; a single larger row goes alone.
pub const STORE_BATCH_BYTES: usize = 64 * 1024;
/// Most logged changes one copy or catch-up step applies. In the store,
/// each is one document deleted and written again in the new index.
pub const REBUILD_BATCH_CHANGES: usize = 16;
/// Most rows one move step copies into the store. The index's data rows
/// are pages of at most about 4 KB; the tables of small rows (document
/// sizes, the page directory) move [`SMALL_ROWS_FACTOR`] times as many.
pub const MOVE_BATCH_ROWS: usize = 64;
/// Most rows one retire step deletes from the old index, or pages it
/// gives back; small rows and log entries [`SMALL_ROWS_FACTOR`] times as
/// many.
pub const RETIRE_BATCH_ROWS: usize = 64;
/// How many more rows of a table of small rows (a few bytes each) a move
/// or retire step handles.
pub const SMALL_ROWS_FACTOR: usize = 8;
/// Most pages of FTS5 segment merging one copy step does in the scratch
/// index. Its own `automerge` is off and `crisismerge` raised to 64, so it
/// merges only here; that is more than a step writes times the index's
/// levels, so segments never pile up.
pub const REBUILD_MERGE_PAGES: usize = 64;
/// The share of the time [`LocalStore::run_search_index_rebuild`] works,
/// in percent: after a step that took `t`, it sleeps
/// `t * (100 - REBUILD_DUTY_PERCENT) / REBUILD_DUTY_PERCENT`.
pub const REBUILD_DUTY_PERCENT: u32 = 10;
/// The shortest sleep after a step.
pub const REBUILD_MIN_PAUSE: Duration = Duration::from_millis(50);
/// The sleep after a step found a lock it needs held.
pub const REBUILD_CONTENDED_PAUSE: Duration = Duration::from_millis(250);
/// The rebuild checkpoints the scratch database's write-ahead log after
/// this many copy steps, so each checkpoint copies only what a few steps
/// wrote (under about 1 MiB). The store's it checkpoints after every step
/// that wrote it, so no user commit ever copies the rebuild's pages. Its
/// own connection never checkpoints by itself.
pub const REBUILD_SCRATCH_CHECKPOINT_EVERY: usize = 4;
/// How many bytes a second the rebuild may write, on average: after a
/// step it sleeps at least as long as writing what the step and its
/// checkpoint wrote would take at this rate. Counted from the pages each
/// checkpoint copies (written once into the write-ahead log and once into
/// the database): all of the scratch database's, and the store's after a
/// step that wrote it (the store's log is checkpointed just before such a
/// step too, so the app's pages are not counted).
pub const REBUILD_IO_BYTES_PER_SECOND: u64 = 2 * 1024 * 1024;
/// The free space a phase that writes a copy of the index (the copy into
/// the scratch database, and the move into the store) needs: this times
/// the size of what it copies, plus [`REBUILD_SPACE_MARGIN`].
pub const REBUILD_SPACE_FACTOR_PERCENT: u64 = 120;
/// See [`REBUILD_SPACE_FACTOR_PERCENT`].
pub const REBUILD_SPACE_MARGIN: u64 = 500 * 1000 * 1000;
/// How often a rebuild waiting for free space looks again.
pub const REBUILD_SPACE_RECHECK: Duration = Duration::from_secs(60);
/// The new index (documents and their prefix-indexed postings) per byte
/// of document text, as measured (2.15 at 100,000 conversations), with a
/// little room: to estimate the scratch database before the copy.
const INDEX_BYTES_PER_TEXT_BYTE_PERCENT: u64 = 230;

/// FTS5's defaults, which the new index gets back when it is switched in.
const FTS5_AUTOMERGE: i64 = 4;
const FTS5_CRISISMERGE: i64 = 16;
/// The scratch database's schema name on the rebuild's connection.
const SCRATCH: &str = "rebuild";

/// Migration `0047_search_prefix_index`: the empty index with one- and
/// two-character prefix indexes the rebuild moves its result into, the
/// rebuild's state, and the log of changed threads. The rebuild itself
/// runs in the background; a store whose index is empty (a new one)
/// switches at once ([`complete_rebuild_if_empty`]).
pub(crate) const SEARCH_PREFIX_INDEX_SCHEMA: &str = r#"
DROP TABLE IF EXISTS search_documents_next;
CREATE VIRTUAL TABLE search_documents_next USING fts5(
    subject,
    participants,
    preview,
    body,
    senders,
    recipients,
    prefix='1 2'
);
INSERT INTO search_documents_next(search_documents_next, rank) VALUES ('automerge', 0);
INSERT INTO search_documents_next(search_documents_next, rank) VALUES ('crisismerge', 64);
CREATE TABLE IF NOT EXISTS search_index_rebuild (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    generation INTEGER NOT NULL,
    phase TEXT NOT NULL CHECK (phase IN ('copy', 'move', 'catchup', 'retire')),
    applied_seq INTEGER NOT NULL DEFAULT 0,
    move_table INTEGER NOT NULL DEFAULT 0,
    move_a,
    move_b,
    -- For Settings: how far it got (per mille), and the free space it
    -- waits for, when it does.
    progress INTEGER NOT NULL DEFAULT 0,
    needs_bytes INTEGER
);
CREATE TABLE IF NOT EXISTS search_rebuild_changes (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id INTEGER NOT NULL
);
INSERT OR REPLACE INTO search_index_rebuild(id, generation, phase)
VALUES (1, (random() & 4503599627370495) + 1, 'copy');
"#;

/// The columns of a search document, in table order.
const COLUMNS: &str = "subject, participants, preview, body, senders, recipients";

/// The scratch index and its progress.
const SCRATCH_SCHEMA: &str = r#"
CREATE VIRTUAL TABLE rebuild.search_documents_next USING fts5(
    subject,
    participants,
    preview,
    body,
    senders,
    recipients,
    prefix='1 2'
);
INSERT INTO rebuild.search_documents_next(search_documents_next, rank) VALUES ('automerge', 0);
INSERT INTO rebuild.search_documents_next(search_documents_next, rank) VALUES ('crisismerge', 64);
INSERT INTO rebuild.search_documents_next(search_documents_next, rank) VALUES ('usermerge', 16);
CREATE TABLE rebuild.search_rebuild_progress (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    generation INTEGER NOT NULL,
    copied_through INTEGER NOT NULL,
    applied_seq INTEGER NOT NULL,
    frozen INTEGER NOT NULL DEFAULT 0
);
"#;

/// An FTS5 table's own tables, in the order they are moved, with their
/// keys and, for those whose rows can be large, the size of a row.
struct Shadow {
    suffix: &'static str,
    key: Key,
    size: Option<&'static str>,
    /// Rows of a few bytes each: [`SMALL_ROWS_FACTOR`] times as many a
    /// step.
    small: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    /// `id INTEGER PRIMARY KEY`.
    Id,
    /// `(segid, term)`, without a rowid.
    SegidTerm,
    /// A handful of `(k, v)` settings, moved at once.
    All,
}

const SHADOWS: &[Shadow] = &[
    Shadow {
        suffix: "content",
        key: Key::Id,
        small: false,
        size: Some(
            "COALESCE(octet_length(c0), 0) + COALESCE(octet_length(c1), 0) \
             + COALESCE(octet_length(c2), 0) + COALESCE(octet_length(c3), 0) \
             + COALESCE(octet_length(c4), 0) + COALESCE(octet_length(c5), 0)",
        ),
    },
    Shadow {
        suffix: "docsize",
        key: Key::Id,
        size: None,
        small: true,
    },
    Shadow {
        suffix: "data",
        key: Key::Id,
        size: Some("COALESCE(octet_length(block), 0)"),
        small: false,
    },
    Shadow {
        suffix: "idx",
        key: Key::SegidTerm,
        size: None,
        small: true,
    },
    Shadow {
        suffix: "config",
        key: Key::All,
        size: None,
        small: true,
    },
];

/// Where the background rebuild of the search index stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchIndexRebuild {
    /// Nothing to do: search uses the index with prefix indexes.
    Done,
    /// The new index is being built outside the store; search uses the
    /// old one.
    Copying,
    /// The new index is being moved into the store and brought up to date;
    /// search still uses the old one.
    Moving,
    /// The new index is in use; the old one is being removed.
    Retiring,
}

impl SearchIndexRebuild {
    /// Whether search is still on the old index.
    pub fn is_optimising(self) -> bool {
        matches!(self, Self::Copying | Self::Moving)
    }
}

/// How much one step may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RebuildLimits {
    /// Most documents copied.
    pub documents: usize,
    /// Most bytes of text copied, or of documents moved or deleted (one
    /// larger document goes alone).
    pub bytes: usize,
    /// Most logged changes applied.
    pub changes: usize,
    /// Most rows moved into the store.
    pub move_rows: usize,
    /// Most rows of the old index removed, or pages given back.
    pub retire_rows: usize,
    /// Most bytes moved into or deleted from the store (one larger row
    /// goes alone).
    pub store_bytes: usize,
    /// Most pages of the scratch index's segments merged.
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
            store_bytes: STORE_BATCH_BYTES,
            merge_pages: REBUILD_MERGE_PAGES,
        }
    }
}

/// What one step did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebuildStep {
    /// No rebuild is pending.
    Done,
    /// A lock the step needs was held; it did nothing and did not wait.
    Contended,
    /// Copied documents into the scratch index (outside the store), and
    /// applied logged changes to it.
    Copied {
        /// Documents copied.
        documents: usize,
        /// Bytes of text copied.
        bytes: usize,
        /// Logged changes looked at.
        changes: usize,
    },
    /// Everything was copied: the scratch index is frozen for the move.
    Froze,
    /// Moved rows of the new index into the store.
    Moved {
        /// Rows moved.
        rows: usize,
    },
    /// Applied logged changes to the new index in the store.
    CaughtUp {
        /// Changes applied.
        changes: usize,
    },
    /// Applied the last changes and put the new index in place of the old.
    Switched,
    /// Removed rows of the old index, or gave pages back.
    Retired {
        /// Rows removed, or pages given back.
        rows: usize,
    },
    /// The old index is gone and the rebuild is over.
    Finished,
}

impl RebuildStep {
    /// Whether the step wrote the store, holding its write lock.
    pub fn held_store_lock(self) -> bool {
        matches!(
            self,
            Self::Froze
                | Self::Moved { .. }
                | Self::CaughtUp { .. }
                | Self::Switched
                | Self::Retired { .. }
                | Self::Finished
        )
    }
}

/// What the caller of [`LocalStore::run_search_index_rebuild`] says before
/// each step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Take the next step.
    Go,
    /// Ask again after this long.
    Wait(Duration),
    /// Stop; the rebuild resumes from here next time.
    Stop,
}

/// Decides, before each step, whether the rebuild may run now.
pub trait RebuildGate {
    /// Whether to take the next step.
    fn gate(&self) -> Gate;
}

/// Told what a run of the rebuild does, as it does it: for measuring it
/// (`cargo bench -p zmail-store --bench search_index`).
pub trait RebuildObserver {
    /// A step begins; `copying` when it is a copy step (which writes only
    /// the scratch database), otherwise it may write the store.
    fn step_begins(&self, copying: bool) {
        let _ = copying;
    }
    /// A step ended, after `took`.
    fn step_ended(&self, step: RebuildStep, took: Duration) {
        let _ = (step, took);
    }
    /// A checkpoint begins.
    fn checkpoint_begins(&self) {}
    /// A checkpoint ended, after `took`, having written about `bytes`.
    fn checkpoint_ended(&self, took: Duration, bytes: u64) {
        let _ = (took, bytes);
    }
    /// The run sleeps.
    fn sleeps(&self) {}
}

/// A [`RebuildObserver`] that takes no notice.
struct Unobserved;

impl RebuildObserver for Unobserved {}

/// How [`LocalStore::run_search_index_rebuild`] spaces its steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// Sleep after each step so it works at most [`REBUILD_DUTY_PERCENT`]
    /// of the time: in the background.
    DutyCycle,
    /// No sleeps: for `zmail-app index --search`, which the user waits for.
    /// Each step is as small as ever.
    Flat,
}

/// How far the background rebuild got ([`LocalStore::search_index_rebuild_progress`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RebuildProgress {
    /// The phase.
    pub state: SearchIndexRebuild,
    /// How far, in percent, while it builds the new index.
    pub percent: u8,
    /// The free space it waits for, when it does.
    pub needs_bytes: Option<u64>,
}

/// What a run of [`LocalStore::run_search_index_rebuild`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RebuildReport {
    /// Steps that did work.
    pub steps: usize,
    /// Documents copied.
    pub documents: usize,
    /// Steps that found a lock held and did nothing.
    pub contended: usize,
    /// Time spent working: in steps and the checkpoints after them.
    pub busy: Duration,
    /// The longest step that held the store's write lock.
    pub longest_store_lock: Duration,
    /// Time spent waiting because the gate said so, or for free space.
    pub held: Duration,
    /// About how many bytes the rebuild's checkpoints wrote.
    pub written: u64,
    /// Time from start to end.
    pub elapsed: Duration,
    /// Whether the rebuild is over.
    pub finished: bool,
}

/// How long to sleep after a step that took `busy`: long enough that the
/// rebuild works at most [`REBUILD_DUTY_PERCENT`] of the time, and at
/// least [`REBUILD_MIN_PAUSE`].
pub fn pause_after(busy: Duration) -> Duration {
    (busy.saturating_mul(100 - REBUILD_DUTY_PERCENT) / REBUILD_DUTY_PERCENT).max(REBUILD_MIN_PAUSE)
}

/// The scratch database's path: beside the store.
pub(crate) fn scratch_path(store: &Path) -> PathBuf {
    let mut path = OsString::from(store.as_os_str());
    path.push(".search-rebuild");
    PathBuf::from(path)
}

/// Deletes the scratch database and its journal files, if there.
fn remove_scratch(path: &Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut file = OsString::from(path.as_os_str());
        file.push(suffix);
        match fs::remove_file(PathBuf::from(&file)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to remove {}", Path::new(&file).display()));
            }
        }
    }
    Ok(())
}

/// The rebuild's state in the store, if one is pending.
struct State {
    generation: i64,
    phase: String,
    applied_seq: i64,
    move_table: usize,
    move_a: Value,
    move_b: Value,
}

fn state(conn: &Connection) -> Result<Option<State>> {
    conn.prepare_cached(
        "SELECT generation, phase, applied_seq, move_table, move_a, move_b \
         FROM main.search_index_rebuild WHERE id = 1",
    )?
    .query_row([], |row| {
        Ok(State {
            generation: row.get(0)?,
            phase: row.get(1)?,
            applied_seq: row.get(2)?,
            move_table: row.get(3)?,
            move_a: row.get(4)?,
            move_b: row.get(5)?,
        })
    })
    .optional()
    .context("failed to read the search index rebuild")
}

/// While a rebuild is pending, logs the dirty threads, so the rebuild can
/// bring the new index up to date with them. Part of
/// [`crate::flush_search_index`], in the writer's transaction.
pub(crate) fn log_dirty_threads(conn: &Connection) -> Result<()> {
    let pending = conn
        .prepare_cached("SELECT phase FROM main.search_index_rebuild WHERE id = 1")?
        .query_row([], |row| row.get::<_, String>(0))
        .optional()
        .context("failed to read the search index rebuild")?;
    if matches!(pending.as_deref(), Some("copy" | "move" | "catchup")) {
        conn.prepare_cached(
            "INSERT INTO main.search_rebuild_changes(thread_id) \
             SELECT thread_id FROM main.search_dirty_threads",
        )?
        .execute([])
        .context("failed to log the changed threads for the search index rebuild")?;
    }
    Ok(())
}

/// Finishes a pending rebuild at once when the index in use is empty (a
/// new store, or one older than migration 0014, whose index the flush
/// after the migrations fills): nothing to copy or retire.
pub(crate) fn complete_rebuild_if_empty(conn: &Connection) -> Result<()> {
    if !state(conn)?.is_some_and(|state| state.phase == "copy") {
        return Ok(());
    }
    let empty = conn
        .query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM main.search_documents) \
             AND NOT EXISTS (SELECT 1 FROM main.search_documents_next)",
            [],
            |row| row.get::<_, bool>(0),
        )
        .context("failed to look at the search index")?;
    if empty {
        conn.execute_batch(
            "DROP TABLE main.search_documents;
             ALTER TABLE main.search_documents_next RENAME TO search_documents;
             DELETE FROM main.search_index_rebuild;
             DELETE FROM main.search_rebuild_changes;",
        )
        .context("failed to switch to the new search index")?;
        restore_merging(conn)?;
    }
    Ok(())
}

/// Gives the index in use FTS5's own merging back.
fn restore_merging(conn: &Connection) -> Result<()> {
    for (setting, value) in [
        ("automerge", FTS5_AUTOMERGE),
        ("crisismerge", FTS5_CRISISMERGE),
    ] {
        conn.execute(
            "INSERT INTO main.search_documents(search_documents, rank) VALUES (?1, ?2)",
            params![setting, value],
        )
        .context("failed to configure the search index")?;
    }
    Ok(())
}

fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

fn busy_in(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.downcast_ref::<rusqlite::Error>().is_some_and(is_busy))
}

/// One document: thread id and its six columns.
struct Document {
    rowid: i64,
    columns: [Option<String>; 6],
}

impl Document {
    fn bytes(&self) -> usize {
        self.columns.iter().flatten().map(String::len).sum()
    }
}

fn limit(value: usize) -> i64 {
    i64::try_from(value.max(1)).unwrap_or(i64::MAX)
}

/// Rewrites `table`'s document for `thread_id` from the index in use (or
/// removes it, when the thread is gone).
fn recopy(conn: &Connection, table: &str, thread_id: i64) -> Result<()> {
    conn.prepare_cached(&format!("DELETE FROM {table} WHERE rowid = ?1"))?
        .execute(params![thread_id])?;
    conn.prepare_cached(&format!(
        "INSERT INTO {table}(rowid, {COLUMNS}) \
         SELECT rowid, {COLUMNS} FROM main.search_documents WHERE rowid = ?1"
    ))?
    .execute(params![thread_id])?;
    Ok(())
}

/// The rebuild's own connection to the store, with the scratch database
/// attached when it needs it. No other connection ever attaches it, so no
/// other transaction waits for its lock.
pub struct SearchRebuilder<'a> {
    store: &'a LocalStore,
    conn: Connection,
    scratch: PathBuf,
    /// The generation the attached scratch database belongs to.
    attached: Option<i64>,
    /// Frames each write-ahead log (the store's, the scratch database's)
    /// had checkpointed at the last checkpoint, to count what the next
    /// one copies; `None` until the first, which only takes the measure.
    checkpointed: [Option<i64>; 2],
}

/// The rebuild's own connection to the store: it never waits for a lock
/// (a step that finds one held does nothing), and it checkpoints only
/// when told to ([`SearchRebuilder::checkpoint`]), never inside a step,
/// so a step's time is the time it holds its locks.
fn rebuild_connection(store: &LocalStore) -> Result<Connection> {
    let conn = connection::open_keyed(store.path(), store.store_key())?;
    conn.busy_timeout(Duration::ZERO)?;
    conn.query_row("PRAGMA wal_autocheckpoint = 0", [], |_| Ok(()))
        .context("failed to configure the search index rebuild")?;
    Ok(conn)
}

impl<'a> SearchRebuilder<'a> {
    fn open(store: &'a LocalStore) -> Result<Self> {
        let conn = rebuild_connection(store)?;
        Ok(Self {
            store,
            conn,
            scratch: scratch_path(store.path()),
            attached: None,
            checkpointed: [None, None],
        })
    }

    fn detach(&mut self) {
        self.checkpointed[1] = None;
        if self.attached.take().is_some() || self.is_attached() {
            let _ = self.conn.execute_batch("DETACH DATABASE rebuild;");
        }
    }

    fn is_attached(&self) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM pragma_database_list WHERE name = ?1",
                [SCRATCH],
                |_| Ok(()),
            )
            .is_ok()
    }

    /// Attaches the scratch database, creating it, for `generation`. One
    /// that cannot be read, or belongs to another rebuild, is replaced.
    fn attach(&mut self, generation: i64) -> Result<()> {
        if self.attached == Some(generation) {
            return Ok(());
        }
        self.detach();
        for attempt in 0..2 {
            match self.try_attach(generation) {
                Ok(true) => {
                    self.attached = Some(generation);
                    return Ok(());
                }
                Err(error) if busy_in(&error) => return Err(error),
                // Another rebuild's, or unreadable: start again.
                Ok(false) | Err(_) if attempt == 0 => {
                    self.detach();
                    remove_scratch(&self.scratch)?;
                }
                Ok(false) => break,
                Err(error) => return Err(error),
            }
        }
        anyhow::bail!("could not set up the search index rebuild's scratch database")
    }

    /// Attaches the scratch database; `false` when it holds another
    /// rebuild's index.
    fn try_attach(&mut self, generation: i64) -> Result<bool> {
        if !self.scratch.exists() {
            // Private from the start, like the store.
            zmail_security::vault::private::private_file_options()
                .write(true)
                .create_new(true)
                .open(&self.scratch)
                .with_context(|| format!("failed to create {}", self.scratch.display()))?;
        }
        let target = self
            .scratch
            .to_str()
            .context("the store path must be valid UTF-8")?
            .replace('\'', "''");
        let literal = connection::key_literal(self.store.store_key())
            .context("failed to open the search index rebuild's scratch database")?;
        let attach = zeroize::Zeroizing::new(format!(
            "ATTACH DATABASE '{target}' AS rebuild KEY {};",
            *literal
        ));
        self.conn
            .execute_batch(&attach)
            .context("failed to open the search index rebuild's scratch database")?;
        self.conn
            .query_row("PRAGMA rebuild.journal_mode = WAL", [], |_| Ok(()))
            .context("failed to open the search index rebuild's scratch database")?;
        let progress = self
            .conn
            .query_row(
                "SELECT count(*) FROM rebuild.sqlite_master WHERE name = 'search_rebuild_progress'",
                [],
                |row| row.get::<_, bool>(0),
            )
            .context("failed to read the search index rebuild's scratch database")?;
        if !progress {
            // Deferred: this writes the scratch database alone.
            self.conn.execute_batch("BEGIN")?;
            let created = self
                .conn
                .execute_batch(SCRATCH_SCHEMA)
                .and_then(|()| {
                    self.conn.execute(
                        "INSERT INTO rebuild.search_rebuild_progress \
                         (id, generation, copied_through, applied_seq) VALUES (1, ?1, 0, 0)",
                        params![generation],
                    )
                })
                .and_then(|_| self.conn.execute_batch("COMMIT"));
            if let Err(error) = created {
                let _ = self.conn.execute_batch("ROLLBACK");
                return Err(error)
                    .context("failed to set up the search index rebuild's scratch database");
            }
            return Ok(true);
        }
        let theirs = self
            .conn
            .query_row(
                "SELECT generation FROM rebuild.search_rebuild_progress WHERE id = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        Ok(theirs == Some(generation))
    }

    /// Detaches and deletes the scratch database, once it is not needed.
    fn forget_scratch(&mut self) -> Result<()> {
        self.detach();
        remove_scratch(&self.scratch)
    }

    /// The copy's progress in the scratch database: the highest thread id
    /// copied and the last logged change applied.
    #[cfg(test)]
    pub(crate) fn copy_progress(&mut self) -> Result<Option<(i64, i64)>> {
        let Some(state) = state(&self.conn)? else {
            return Ok(None);
        };
        if state.phase != "copy" {
            return Ok(None);
        }
        self.attach(state.generation)?;
        Ok(self
            .conn
            .query_row(
                "SELECT copied_through, applied_seq FROM rebuild.search_rebuild_progress",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    /// This rebuilder's connection, for tests that count its work.
    #[cfg(test)]
    pub(crate) fn connection(&mut self) -> &mut Connection {
        &mut self.conn
    }

    /// Checkpoints the store's write-ahead log, and the scratch
    /// database's while it is attached, as far as readers allow, without
    /// waiting for anyone or taking a write lock: the store's when `store`
    /// (after a step that wrote it), the scratch database's when `scratch`
    /// and it is attached. Returns about how many bytes went to disk for
    /// what it copied: each page once into the log and once into the
    /// database. The first checkpoint of each after a gap only takes the
    /// measure, so the app's own pages are not counted as the rebuild's.
    pub fn checkpoint(&mut self, store: bool, scratch: bool) -> Result<u64> {
        let page =
            u64::try_from(pragma_number(&self.conn, "main.page_size")?.max(512)).unwrap_or(4096);
        let mut frames = 0;
        for (index, schema) in ["main", SCRATCH].into_iter().enumerate() {
            let wanted = if schema == SCRATCH {
                scratch && self.attached.is_some()
            } else {
                store
            };
            if !wanted {
                if schema == "main" || self.attached.is_none() {
                    self.checkpointed[index] = None;
                }
                continue;
            }
            let checkpointed = self
                .conn
                .query_row(
                    &format!("PRAGMA {schema}.wal_checkpoint(PASSIVE)"),
                    [],
                    |row| row.get::<_, i64>(2),
                )
                .with_context(|| format!("failed to checkpoint {schema}"))?
                .max(0);
            // The log starts again from its first frame once everything in
            // it is checkpointed and a writer comes along.
            let copied = match self.checkpointed[index] {
                None => 0,
                Some(before) if checkpointed >= before => checkpointed - before,
                Some(_) => checkpointed,
            };
            frames += copied;
            self.checkpointed[index] = Some(checkpointed);
        }
        Ok(u64::try_from(frames).unwrap_or(0) * page * 2)
    }

    /// How far the rebuild got, per mille: the copy is most of the work
    /// (up to 700), the move most of the rest (up to 950).
    fn progress_permille(&mut self) -> Result<Option<i64>> {
        let Some(state) = state(&self.conn)? else {
            return Ok(None);
        };
        Ok(Some(match state.phase.as_str() {
            "copy" => {
                if self.attach(state.generation).is_err() {
                    return Ok(None);
                }
                let copied: Option<i64> = self
                    .conn
                    .query_row(
                        "SELECT copied_through FROM rebuild.search_rebuild_progress",
                        [],
                        |row| row.get(0),
                    )
                    .optional()?;
                let last: Option<i64> = self
                    .conn
                    .query_row(
                        "SELECT rowid FROM main.search_documents ORDER BY rowid DESC LIMIT 1",
                        [],
                        |row| row.get(0),
                    )
                    .optional()?;
                match (copied, last) {
                    (Some(copied), Some(last)) if last > 0 => copied.clamp(0, last) * 700 / last,
                    _ => 0,
                }
            }
            "move" => {
                700 + i64::try_from(state.move_table).unwrap_or(0) * 250
                    / i64::try_from(SHADOWS.len()).unwrap_or(1)
            }
            "catchup" => 950,
            _ => 1000,
        }))
    }

    /// Records how far the rebuild got, for Settings, in a tiny write of
    /// its own; skipped when another writer holds the store.
    fn record_progress(&mut self, permille: i64) -> Result<()> {
        let recorded = self.transaction("BEGIN IMMEDIATE", |conn| {
            conn.execute(
                "UPDATE main.search_index_rebuild SET progress = ?1",
                params![permille],
            )?;
            Ok(())
        });
        match recorded {
            Err(error) if busy_in(&error) => Ok(()),
            other => other,
        }
    }

    /// Records the free space the rebuild waits for (none when it does
    /// not), for Settings; skipped when another writer holds the store.
    fn record_needs(&mut self, bytes: Option<u64>) -> Result<()> {
        let bytes = bytes.map(|bytes| i64::try_from(bytes).unwrap_or(i64::MAX));
        let recorded = self.transaction("BEGIN IMMEDIATE", |conn| {
            conn.execute(
                "UPDATE main.search_index_rebuild SET needs_bytes = ?1 \
                 WHERE needs_bytes IS NOT ?1",
                params![bytes],
            )?;
            Ok(())
        });
        match recorded {
            Err(error) if busy_in(&error) => Ok(()),
            other => other,
        }
    }

    /// The free space the next step needs, when it begins a phase that
    /// writes a copy of the index: the copy into a scratch database not
    /// yet made, or the move into the store not yet begun.
    fn space_needed(&mut self) -> Result<Option<u64>> {
        let Some(state) = state(&self.conn)? else {
            return Ok(None);
        };
        let copy_size = match state.phase.as_str() {
            "copy" if !self.scratch.exists() => estimate_index_bytes(&self.conn)?,
            "move" if state.move_table == 0 && state.move_a == Value::Null => {
                fs::metadata(&self.scratch)
                    .map(|metadata| metadata.len())
                    .unwrap_or(0)
            }
            _ => return Ok(None),
        };
        Ok(Some(
            copy_size.saturating_mul(REBUILD_SPACE_FACTOR_PERCENT) / 100 + REBUILD_SPACE_MARGIN,
        ))
    }

    /// Takes one bounded step of the rebuild (see the module
    /// documentation). It never waits for a lock: when one it needs is
    /// held, it does nothing and returns [`RebuildStep::Contended`].
    pub fn step(&mut self, limits: RebuildLimits) -> Result<RebuildStep> {
        let Some(state) = state(&self.conn)? else {
            self.forget_scratch()?;
            return Ok(RebuildStep::Done);
        };
        let step = match state.phase.as_str() {
            "copy" => self.copy_step(&state, limits),
            "move" => self.move_step(limits),
            "catchup" => self.catch_up_step(limits),
            _ => self.retire_step(limits),
        };
        match step {
            Err(error) if busy_in(&error) => Ok(RebuildStep::Contended),
            other => other,
        }
    }

    /// Runs `work` in a transaction that `begin` starts, committing it, or
    /// rolling it back when it fails.
    fn transaction<T>(
        &self,
        begin: &str,
        work: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        self.conn.execute_batch(begin)?;
        let result = work(&self.conn).and_then(|value| {
            self.conn.execute_batch("COMMIT")?;
            Ok(value)
        });
        if result.is_err() && !self.conn.is_autocommit() {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
        result
    }

    /// Copies documents and logged changes into the scratch index. Reads
    /// the store and writes only the scratch database.
    fn copy_step(&mut self, state: &State, limits: RebuildLimits) -> Result<RebuildStep> {
        self.attach(state.generation)?;
        let generation = state.generation;
        let copied =
            self.transaction("BEGIN", |conn| {
                let current = state_in(conn)?;
                if current != Some((generation, "copy".to_owned())) {
                    return Ok(None);
                }
                let (mut copied_through, mut applied_seq, frozen) = conn.query_row(
                "SELECT copied_through, applied_seq, frozen FROM rebuild.search_rebuild_progress",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, bool>(2)?)),
            )?;
                if frozen {
                    return Ok(None);
                }
                // Logged changes to documents already copied: copy them again.
                let changes = {
                    let mut statement = conn.prepare_cached(
                        "SELECT seq, thread_id FROM main.search_rebuild_changes \
                     WHERE seq > ?1 ORDER BY seq LIMIT ?2",
                    )?;
                    let rows = statement
                        .query_map(params![applied_seq, limit(limits.changes)], |row| {
                            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                        })?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                for (seq, thread_id) in &changes {
                    if *thread_id <= copied_through {
                        recopy(conn, "rebuild.search_documents_next", *thread_id)?;
                    }
                    applied_seq = *seq;
                }
                // The next documents.
                let mut batch: Vec<Document> = Vec::new();
                let mut bytes = 0;
                {
                    let mut statement = conn.prepare_cached(&format!(
                        "SELECT rowid, {COLUMNS} FROM main.search_documents \
                     WHERE rowid > ?1 ORDER BY rowid LIMIT ?2"
                    ))?;
                    let mut rows =
                        statement.query(params![copied_through, limit(limits.documents)])?;
                    while let Some(row) = rows.next()? {
                        let document = Document {
                            rowid: row.get(0)?,
                            columns: [
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                                row.get(5)?,
                                row.get(6)?,
                            ],
                        };
                        let size = document.bytes();
                        if !batch.is_empty() && bytes + size > limits.bytes {
                            break;
                        }
                        bytes += size;
                        batch.push(document);
                    }
                }
                {
                    let mut insert = conn.prepare_cached(&format!(
                        "INSERT INTO rebuild.search_documents_next(rowid, {COLUMNS}) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
                    ))?;
                    for document in &batch {
                        let [subject, participants, preview, body, senders, recipients] =
                            &document.columns;
                        insert.execute(params![
                            document.rowid,
                            subject,
                            participants,
                            preview,
                            body,
                            senders,
                            recipients
                        ])?;
                        copied_through = document.rowid;
                    }
                }
                if !batch.is_empty() || !changes.is_empty() {
                    conn.prepare_cached(
                        "INSERT INTO rebuild.search_documents_next(search_documents_next, rank) \
                     VALUES ('merge', ?1)",
                    )?
                    .execute(params![limit(limits.merge_pages)])?;
                    conn.prepare_cached(
                        "UPDATE rebuild.search_rebuild_progress \
                     SET copied_through = ?1, applied_seq = ?2",
                    )?
                    .execute(params![copied_through, applied_seq])?;
                }
                // Nothing left to copy: the copy is over, whatever the
                // log holds; the catch-up applies the rest after the move.
                // (Waiting for the log to drain here could wait for ever
                // while writes keep coming.)
                let caught_up = batch.is_empty();
                Ok(Some((
                    batch.len(),
                    bytes,
                    changes.len(),
                    caught_up,
                    applied_seq,
                )))
            })?;
        let Some((documents, bytes, changes, caught_up, applied_seq)) = copied else {
            return Ok(RebuildStep::Copied {
                documents: 0,
                bytes: 0,
                changes: 0,
            });
        };
        if !caught_up {
            return Ok(RebuildStep::Copied {
                documents,
                bytes,
                changes,
            });
        }
        // Everything up to `applied_seq` is in the scratch index: freeze it
        // and start moving. Later changes are applied after the move.
        self.transaction("BEGIN IMMEDIATE", |conn| {
            if state_in(conn)? != Some((generation, "copy".to_owned())) {
                return Ok(());
            }
            conn.execute(
                "UPDATE main.search_index_rebuild SET phase = 'move', applied_seq = ?1, \
                 move_table = 0, move_a = NULL, move_b = NULL",
                params![applied_seq],
            )?;
            conn.execute("UPDATE rebuild.search_rebuild_progress SET frozen = 1", [])?;
            Ok(())
        })?;
        Ok(RebuildStep::Froze)
    }

    /// Moves a few rows of the scratch index into the store's
    /// `search_documents_next`, which has the same definition.
    fn move_step(&mut self, limits: RebuildLimits) -> Result<RebuildStep> {
        let generation = state(&self.conn)?.map(|state| state.generation);
        let Some(generation) = generation else {
            return Ok(RebuildStep::Done);
        };
        let attached = match self.attach(generation) {
            Err(error) if busy_in(&error) => return Ok(RebuildStep::Contended),
            attached => attached.is_ok(),
        };
        if !attached || !self.scratch_frozen()? {
            // The scratch index is gone or unreadable (the key was rotated,
            // say): copy again into a fresh one.
            self.restart_copy()?;
            return Ok(RebuildStep::Copied {
                documents: 0,
                bytes: 0,
                changes: 0,
            });
        }
        self.transaction("BEGIN IMMEDIATE", |conn| {
            let Some(state) = state(conn)? else {
                return Ok(RebuildStep::Done);
            };
            if state.phase != "move" {
                return Ok(RebuildStep::Moved { rows: 0 });
            }
            let mut table = state.move_table;
            let (mut a, mut b) = (state.move_a, state.move_b);
            while let Some(shadow) = SHADOWS.get(table) {
                let moved = move_rows(conn, shadow, &mut a, &mut b, limits)?;
                if moved > 0 {
                    conn.execute(
                        "UPDATE main.search_index_rebuild SET move_table = ?1, move_a = ?2, \
                         move_b = ?3",
                        params![table, a, b],
                    )?;
                    return Ok(RebuildStep::Moved { rows: moved });
                }
                table += 1;
                (a, b) = (Value::Null, Value::Null);
            }
            conn.execute(
                "UPDATE main.search_index_rebuild SET phase = 'catchup', move_table = ?1, \
                 move_a = NULL, move_b = NULL",
                params![table],
            )?;
            Ok(RebuildStep::Moved { rows: 0 })
        })
    }

    fn scratch_frozen(&self) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT frozen FROM rebuild.search_rebuild_progress",
                [],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// Starts the copy again, into a fresh scratch database and an empty
    /// `search_documents_next`.
    fn restart_copy(&mut self) -> Result<()> {
        self.forget_scratch()?;
        self.transaction("BEGIN IMMEDIATE", |conn| {
            conn.execute_batch(
                "UPDATE main.search_index_rebuild SET generation = (random() & 4503599627370495) + 1, \
                 phase = 'copy', applied_seq = 0, move_table = 0, move_a = NULL, move_b = NULL;",
            )?;
            recreate_next(conn)
        })?;
        // FTS5 keeps what it read of a table per connection, and this one
        // has just made the store's `search_documents_next` afresh, which
        // the move will fill behind FTS5's back: start a new connection.
        self.conn = rebuild_connection(self.store)?;
        Ok(())
    }

    /// Applies logged changes to the new index in the store; with the last
    /// of them, switches it in.
    fn catch_up_step(&mut self, limits: RebuildLimits) -> Result<RebuildStep> {
        // The scratch index is not needed any more.
        self.forget_scratch()?;
        self.transaction("BEGIN IMMEDIATE", |conn| {
            let Some(state) = state(conn)? else {
                return Ok(RebuildStep::Done);
            };
            if state.phase != "catchup" {
                return Ok(RebuildStep::CaughtUp { changes: 0 });
            }
            let changes = {
                let mut statement = conn.prepare_cached(
                    "SELECT seq, thread_id FROM main.search_rebuild_changes \
                     WHERE seq > ?1 ORDER BY seq LIMIT ?2",
                )?;
                let rows = statement
                    .query_map(params![state.applied_seq, limit(limits.changes)], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                    })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut applied_seq = state.applied_seq;
            for (seq, thread_id) in &changes {
                recopy(conn, "main.search_documents_next", *thread_id)?;
                applied_seq = *seq;
            }
            if changes.len() >= limits.changes.max(1) {
                conn.execute(
                    "UPDATE main.search_index_rebuild SET applied_seq = ?1",
                    params![applied_seq],
                )?;
                return Ok(RebuildStep::CaughtUp {
                    changes: changes.len(),
                });
            }
            // Nothing more to apply, and no writer can log anything before
            // this commits: the two indexes hold the same documents.
            conn.execute_batch(
                "ALTER TABLE main.search_documents RENAME TO search_documents_retired;
                 ALTER TABLE main.search_documents_next RENAME TO search_documents;
                 UPDATE main.search_index_rebuild SET phase = 'retire', applied_seq = 0;",
            )
            .context("failed to switch to the new search index")?;
            restore_merging(conn)?;
            Ok(RebuildStep::Switched)
        })
    }

    /// Removes a few rows of the old index (and of the change log), gives
    /// freed pages back on an incrementally vacuumed store, and finally
    /// ends the rebuild.
    fn retire_step(&mut self, limits: RebuildLimits) -> Result<RebuildStep> {
        self.forget_scratch()?;
        self.transaction("BEGIN IMMEDIATE", |conn| {
            if state(conn)?.is_none_or(|state| state.phase != "retire") {
                return Ok(RebuildStep::Done);
            }
            let rows = limit(limits.retire_rows);
            if table_exists(conn, "search_documents_retired")? {
                let deleted = retire_rows(conn, limits)?;
                if deleted > 0 {
                    return Ok(RebuildStep::Retired { rows: deleted });
                }
                conn.execute_batch("DROP TABLE main.search_documents_retired;")
                    .context("failed to drop the old search index")?;
                return Ok(RebuildStep::Retired { rows: 0 });
            }
            let pruned = conn.execute(
                "DELETE FROM main.search_rebuild_changes WHERE seq IN \
                 (SELECT seq FROM main.search_rebuild_changes ORDER BY seq LIMIT ?1)",
                params![limit(limits.retire_rows.saturating_mul(SMALL_ROWS_FACTOR))],
            )?;
            if pruned > 0 {
                return Ok(RebuildStep::Retired { rows: pruned });
            }
            let incremental = pragma_number(conn, "main.auto_vacuum")? == 2;
            let free = pragma_number(conn, "main.freelist_count")?;
            if incremental && free > 0 {
                conn.execute_batch(&format!("PRAGMA main.incremental_vacuum({rows});"))?;
                return Ok(RebuildStep::Retired {
                    rows: usize::try_from(free.min(rows)).unwrap_or(0),
                });
            }
            conn.execute("DELETE FROM main.search_index_rebuild", [])?;
            Ok(RebuildStep::Finished)
        })
    }
}

/// A pragma's number (SQLCipher answers some as text).
pub(crate) fn pragma_number(conn: &Connection, pragma: &str) -> Result<i64> {
    let value = conn
        .query_row(&format!("PRAGMA {pragma}"), [], |row| {
            row.get::<_, Value>(0)
        })
        .with_context(|| format!("failed to read {pragma}"))?;
    Ok(match value {
        Value::Integer(number) => number,
        Value::Text(text) => text.trim().parse().unwrap_or(0),
        _ => 0,
    })
}

/// About how big the new index will be: the old index's documents, by
/// their number and the text of a sample of 64 spread over them, times
/// what the new index takes per byte of text.
fn estimate_index_bytes(conn: &Connection) -> Result<u64> {
    let documents: i64 = conn.query_row(
        "SELECT count(*) FROM main.search_documents_docsize",
        [],
        |row| row.get(0),
    )?;
    let (first, last): (Option<i64>, Option<i64>) = conn.query_row(
        "SELECT min(id), max(id) FROM main.search_documents_content",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let (Some(first), Some(last)) = (first, last) else {
        return Ok(0);
    };
    let size = SHADOWS[0].size.unwrap_or("0");
    let mut statement = conn.prepare_cached(&format!(
        "SELECT {size} FROM main.search_documents_content WHERE id >= ?1 ORDER BY id LIMIT 1"
    ))?;
    let (mut total, mut sampled) = (0_u64, 0_u64);
    for index in 0..64 {
        let at = first + (last - first) * index / 63;
        if let Some(bytes) = statement
            .query_row(params![at], |row| row.get::<_, i64>(0))
            .optional()?
        {
            total += u64::try_from(bytes).unwrap_or(0);
            sampled += 1;
        }
    }
    let average = total.checked_div(sampled).unwrap_or(0);
    Ok(u64::try_from(documents).unwrap_or(0) * average * INDEX_BYTES_PER_TEXT_BYTE_PERCENT / 100)
}

/// The free space on the disk that holds `path`, where the platform can
/// tell (Unix); `None` elsewhere, and unknown never holds the rebuild back.
pub fn available_bytes(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let directory = path.parent().unwrap_or(path);
        let stats = rustix::fs::statvfs(directory).ok()?;
        Some(stats.f_bavail.saturating_mul(stats.f_frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// How long writing `bytes` takes at [`REBUILD_IO_BYTES_PER_SECOND`].
pub fn io_pause(bytes: u64) -> Duration {
    Duration::from_secs_f64(bytes as f64 / REBUILD_IO_BYTES_PER_SECOND as f64)
}

/// `(generation, phase)` as this transaction sees it.
fn state_in(conn: &Connection) -> Result<Option<(i64, String)>> {
    Ok(state(conn)?.map(|state| (state.generation, state.phase)))
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM main.sqlite_master WHERE name = ?1",
            [name],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Drops and creates the store's empty `search_documents_next`.
fn recreate_next(conn: &Connection) -> Result<()> {
    let migration = SEARCH_PREFIX_INDEX_SCHEMA;
    // Only the index's part of the migration.
    let index = &migration[..migration
        .find("CREATE TABLE IF NOT EXISTS search_index_rebuild")
        .unwrap_or(migration.len())];
    conn.execute_batch(index)
        .context("failed to create the new search index")
}

/// Moves the next rows of one of the scratch index's tables into the
/// store's, after the cursor `(a, b)`, which it advances. Returns the rows
/// moved; none means the table is done.
fn move_rows(
    conn: &Connection,
    shadow: &Shadow,
    a: &mut Value,
    b: &mut Value,
    limits: RebuildLimits,
) -> Result<usize> {
    let rows = if shadow.small {
        limits.move_rows.saturating_mul(SMALL_ROWS_FACTOR)
    } else {
        limits.move_rows
    };
    let source = format!("rebuild.search_documents_next_{}", shadow.suffix);
    let target = format!("main.search_documents_next_{}", shadow.suffix);
    match shadow.key {
        Key::All => {
            if *a != Value::Null {
                return Ok(0);
            }
            let moved = conn.execute(
                &format!("INSERT OR REPLACE INTO {target} SELECT * FROM {source}"),
                [],
            )?;
            *a = Value::Integer(1);
            Ok(moved.max(1))
        }
        Key::Id => {
            let after = match a {
                Value::Integer(id) => *id,
                _ => i64::MIN,
            };
            let size = shadow.size.unwrap_or("0");
            let mut statement = conn.prepare_cached(&format!(
                "SELECT id, {size} FROM {source} WHERE id > ?1 ORDER BY id LIMIT ?2"
            ))?;
            let mut found = statement.query(params![after, limit(rows)])?;
            let mut last = None;
            let mut bytes = 0;
            while let Some(row) = found.next()? {
                let size = usize::try_from(row.get::<_, i64>(1)?).unwrap_or(0);
                if last.is_some() && bytes + size > limits.store_bytes {
                    break;
                }
                bytes += size;
                last = Some(row.get::<_, i64>(0)?);
            }
            let Some(last) = last else {
                return Ok(0);
            };
            let moved = conn.execute(
                &format!(
                    "INSERT OR REPLACE INTO {target} SELECT * FROM {source} \
                     WHERE id > ?1 AND id <= ?2"
                ),
                params![after, last],
            )?;
            *a = Value::Integer(last);
            Ok(moved)
        }
        Key::SegidTerm => {
            // Row-value ranges, `(segid, term) > (?, ?)`, read the whole
            // segment up to the cursor; this reads only what it moves.
            let (after_segid, after_term) = match (&*a, &*b) {
                (Value::Integer(segid), Value::Blob(term)) => (*segid, term.clone()),
                _ => (i64::MIN, Vec::new()),
            };
            let mut keys: Vec<(i64, Vec<u8>)> = conn
                .prepare_cached(&format!(
                    "SELECT segid, term FROM {source} WHERE segid = ?1 AND term > ?2 \
                     ORDER BY term LIMIT ?3"
                ))?
                .query_map(params![after_segid, after_term, limit(rows)], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if keys.len() < rows.max(1) {
                let more = conn
                    .prepare_cached(&format!(
                        "SELECT segid, term FROM {source} WHERE segid > ?1 \
                         ORDER BY segid, term LIMIT ?2"
                    ))?
                    .query_map(params![after_segid, limit(rows - keys.len())], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                keys.extend(more);
            }
            let Some((segid, term)) = keys.last().cloned() else {
                return Ok(0);
            };
            let mut insert = conn.prepare_cached(&format!(
                "INSERT OR REPLACE INTO {target} SELECT * FROM {source} \
                 WHERE segid = ?1 AND term = ?2"
            ))?;
            let mut moved = 0;
            for (key_segid, key_term) in &keys {
                moved += insert.execute(params![key_segid, key_term])?;
            }
            *a = Value::Integer(segid);
            *b = Value::Blob(term);
            Ok(moved)
        }
    }
}

/// Deletes the next rows of the old index's tables, within `limits`.
/// Returns how many; none means they are empty.
fn retire_rows(conn: &Connection, limits: RebuildLimits) -> Result<usize> {
    let rows = limit(limits.retire_rows);
    let small_rows = limit(limits.retire_rows.saturating_mul(SMALL_ROWS_FACTOR));
    // The documents: at most `rows`, and about `limits.store_bytes` of text
    // (`octet_length` reads a value's size without reading the value).
    let ids = {
        let size = SHADOWS[0].size.unwrap_or("0");
        let mut statement = conn.prepare_cached(&format!(
            "SELECT id, {size} FROM main.search_documents_retired_content ORDER BY id LIMIT ?1"
        ))?;
        let mut found = statement.query(params![rows])?;
        let mut ids: Vec<i64> = Vec::new();
        let mut bytes = 0;
        while let Some(row) = found.next()? {
            let size = usize::try_from(row.get::<_, i64>(1)?).unwrap_or(0);
            if !ids.is_empty() && bytes + size > limits.store_bytes {
                break;
            }
            bytes += size;
            ids.push(row.get(0)?);
        }
        ids
    };
    if let (Some(first), Some(last)) = (ids.first(), ids.last()) {
        return Ok(conn
            .prepare_cached(
                "DELETE FROM main.search_documents_retired_content WHERE id BETWEEN ?1 AND ?2",
            )?
            .execute(params![first, last])?);
    }
    for (suffix, key, rows) in [
        ("docsize", "id", small_rows),
        ("data", "id", rows),
        ("idx", "segid, term", small_rows),
    ] {
        let table = format!("main.search_documents_retired_{suffix}");
        let deleted = conn
            .prepare_cached(&format!(
                "DELETE FROM {table} WHERE ({key}) IN \
                 (SELECT {key} FROM {table} ORDER BY {key} LIMIT ?1)"
            ))?
            .execute(params![rows])?;
        if deleted > 0 {
            return Ok(deleted);
        }
    }
    Ok(0)
}

impl LocalStore {
    /// Where the background rebuild of the search index stands.
    pub fn search_index_rebuild(&self) -> Result<SearchIndexRebuild> {
        let conn = self.connection()?;
        Ok(
            match state(&conn)?.as_ref().map(|state| state.phase.as_str()) {
                None => SearchIndexRebuild::Done,
                Some("copy") => SearchIndexRebuild::Copying,
                Some("move" | "catchup") => SearchIndexRebuild::Moving,
                Some(_) => SearchIndexRebuild::Retiring,
            },
        )
    }

    /// How far the background rebuild got, for Settings: its phase, a
    /// percentage while it builds the new index, and the free space it
    /// waits for, if it does.
    pub fn search_index_rebuild_progress(&self) -> Result<RebuildProgress> {
        let conn = self.connection()?;
        let row = conn
            .prepare_cached(
                "SELECT phase, progress, needs_bytes FROM main.search_index_rebuild WHERE id = 1",
            )?
            .query_row([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                ))
            })
            .optional()?;
        Ok(match row {
            None => RebuildProgress {
                state: SearchIndexRebuild::Done,
                percent: 100,
                needs_bytes: None,
            },
            Some((phase, permille, needs)) => RebuildProgress {
                state: match phase.as_str() {
                    "copy" => SearchIndexRebuild::Copying,
                    "move" | "catchup" => SearchIndexRebuild::Moving,
                    _ => SearchIndexRebuild::Retiring,
                },
                percent: u8::try_from(permille.clamp(0, 999) / 10).unwrap_or(0),
                needs_bytes: needs.and_then(|bytes| u64::try_from(bytes).ok()),
            },
        })
    }

    /// Queues a rebuild of the search index into a fresh one, which
    /// [`LocalStore::run_search_index_rebuild`] then carries out, as after
    /// migration 0047. Does nothing while one is pending.
    pub fn begin_search_index_rebuild(&self) -> Result<()> {
        let mut conn = self.connection()?;
        let transaction = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .context("failed to begin the search index rebuild")?;
        if state(&transaction)?.is_none() {
            transaction
                .execute_batch(SEARCH_PREFIX_INDEX_SCHEMA)
                .context("failed to queue the search index rebuild")?;
            complete_rebuild_if_empty(&transaction)?;
        }
        transaction
            .commit()
            .context("failed to queue the search index rebuild")
    }

    /// The rebuild's own connection, to take steps with
    /// ([`SearchRebuilder::step`]). Keep it for many steps: it keeps its
    /// page cache. Blocking work: use it on a background thread.
    pub fn search_index_rebuilder(&self) -> Result<SearchRebuilder<'_>> {
        SearchRebuilder::open(self)
    }

    /// Takes one bounded step of the rebuild on a connection of its own
    /// (see [`SearchRebuilder::step`]).
    pub fn search_index_rebuild_step(&self, limits: RebuildLimits) -> Result<RebuildStep> {
        self.search_index_rebuilder()?.step(limits)
    }

    /// Runs the rebuild to its end, or until `gate` says stop. Before
    /// each step it asks `gate`, and checks there is free space for a
    /// phase that writes a copy of the index (waiting, and saying so for
    /// Settings, when there is not). After each step it checkpoints, and
    /// with [`Pace::DutyCycle`] sleeps for the longer of [`pause_after`]
    /// the step and [`io_pause`] what it wrote ([`REBUILD_CONTENDED_PAUSE`]
    /// when a lock was held). Blocks for as long as that takes: run it on
    /// a background thread.
    pub fn run_search_index_rebuild(
        &self,
        gate: &dyn RebuildGate,
        pace: Pace,
    ) -> Result<RebuildReport> {
        self.run_search_index_rebuild_with(gate, pace, &available_bytes, &Unobserved)
    }

    /// [`LocalStore::run_search_index_rebuild`] with the free space on the
    /// store's disk from `free_space`, telling `observer` what it does:
    /// for tests and the benchmark.
    pub fn run_search_index_rebuild_with(
        &self,
        gate: &dyn RebuildGate,
        pace: Pace,
        free_space: &dyn Fn(&Path) -> Option<u64>,
        observer: &dyn RebuildObserver,
    ) -> Result<RebuildReport> {
        let started = Instant::now();
        let mut report = RebuildReport::default();
        let mut rebuilder = self.search_index_rebuilder()?;
        // Copy steps since the scratch database's last checkpoint, and the
        // progress last recorded.
        let mut unchecked = 0;
        let mut recorded = -1;
        loop {
            match gate.gate() {
                Gate::Go => {}
                Gate::Wait(wait) => {
                    thread::sleep(wait);
                    report.held += wait;
                    continue;
                }
                Gate::Stop => break,
            }
            if let Some(needed) = rebuilder.space_needed()? {
                let short = free_space(self.path()).is_some_and(|free| free < needed);
                rebuilder.record_needs(short.then_some(needed))?;
                if short && pace == Pace::Flat {
                    // In the foreground, say so rather than wait.
                    anyhow::bail!(
                        "rebuilding the search index needs {} MB free on the store's disk",
                        needed.div_ceil(1_000_000)
                    );
                }
                if short {
                    thread::sleep(REBUILD_SPACE_RECHECK);
                    report.held += REBUILD_SPACE_RECHECK;
                    continue;
                }
            }
            let copying = self.search_index_rebuild()? == SearchIndexRebuild::Copying;
            if !copying {
                // Copy what the app wrote since the last checkpoint first
                // (as its own commits would), so that the checkpoint after
                // the step counts only what the step wrote.
                rebuilder.checkpoint(true, false)?;
            }
            observer.step_begins(copying);
            let step_started = Instant::now();
            let step = rebuilder.step(RebuildLimits::default())?;
            observer.step_ended(step, step_started.elapsed());
            if step.held_store_lock() {
                report.longest_store_lock = report.longest_store_lock.max(step_started.elapsed());
            }
            if matches!(step, RebuildStep::Copied { .. }) {
                unchecked += 1;
            }
            let store = step.held_store_lock();
            let scratch = unchecked >= REBUILD_SCRATCH_CHECKPOINT_EVERY
                || (unchecked > 0 && step == RebuildStep::Froze);
            let mut written = 0;
            if store || scratch {
                observer.checkpoint_begins();
                let checkpoint_started = Instant::now();
                written = rebuilder.checkpoint(store, scratch)?;
                observer.checkpoint_ended(checkpoint_started.elapsed(), written);
                if scratch {
                    unchecked = 0;
                }
            }
            if matches!(step, RebuildStep::Copied { .. } | RebuildStep::Moved { .. })
                && let Some(permille) = rebuilder.progress_permille()?
                && permille >= recorded + 10
            {
                rebuilder.record_progress(permille)?;
                recorded = permille;
            }
            let busy = step_started.elapsed();
            report.busy += busy;
            report.written += written;
            match step {
                RebuildStep::Done | RebuildStep::Finished => {
                    report.steps += usize::from(step == RebuildStep::Finished);
                    report.finished = true;
                    break;
                }
                RebuildStep::Contended => {
                    report.contended += 1;
                    observer.sleeps();
                    if pace == Pace::DutyCycle {
                        thread::sleep(REBUILD_CONTENDED_PAUSE);
                    } else {
                        thread::sleep(REBUILD_MIN_PAUSE);
                    }
                    continue;
                }
                RebuildStep::Copied { documents, .. } => {
                    report.steps += 1;
                    report.documents += documents;
                }
                _ => report.steps += 1,
            }
            observer.sleeps();
            if pace == Pace::DutyCycle {
                let pause = if matches!(step, RebuildStep::CaughtUp { .. }) {
                    // The catch-up has to outrun new writes to finish: its
                    // steps are short, so they take the shortest pause the
                    // disk budget allows.
                    REBUILD_MIN_PAUSE
                } else {
                    pause_after(busy)
                };
                thread::sleep(pause.max(io_pause(written)));
            } else if matches!(step, RebuildStep::CaughtUp { .. }) {
                thread::sleep(REBUILD_MIN_PAUSE);
            }
        }
        report.elapsed = started.elapsed();
        Ok(report)
    }
}
