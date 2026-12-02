//! Opening keyed SQLCipher connections, and keeping them per thread.
//!
//! Every store method takes a connection for its own work. Opening one
//! costs key setup and an empty page cache, so every page the next query
//! reads is decrypted and its MAC checked again (ADR 0005 §5). Each thread
//! therefore keeps the connections it has finished with, per store, and
//! the next call on that thread reuses one with its page cache still warm.
//! A connection is only kept when it is back in autocommit mode, so no
//! transaction outlives the call that began it. Each connection's page
//! cache is 16 MiB rather than SQLite's 2 MiB, so walking a 100k-thread
//! mailbox's indexes stays in decrypted pages. A kept connection also
//! keeps the thread list's anchors it found ([`ListAnchors`], #242), and a
//! thread reuses the connection it returned last, so the list's next page
//! finds them.
//!
//! No connection is opened before SQLCipher has finished setting itself up
//! ([`sqlcipher_ready`]), and no key reaches SQLCipher unless it is a full
//! raw key ([`key_literal`]).

use std::{
    cell::RefCell,
    ops::{Deref, DerefMut},
    path::Path,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use zeroize::Zeroizing;
use zmail_security::vault::StoreKey;

use crate::list_anchors::ListAnchors;

/// Connections a thread keeps per store: the UI thread nests at most one
/// read inside another, so two covers it.
const KEPT_PER_STORE: usize = 2;

/// Identifies one opened store across its clones. The cache holds it
/// weakly, so connections of a dropped store are closed on that thread's
/// next use of the cache.
pub(crate) type StoreToken = Arc<()>;

thread_local! {
    static KEPT: RefCell<Vec<Kept>> = const { RefCell::new(Vec::new()) };
}

#[cfg(feature = "test-support")]
thread_local! {
    /// Where this thread's connections count their VM steps, while a test
    /// counts them ([`count_vm_steps_on_this_thread`]).
    static VM_STEPS: RefCell<Option<Arc<std::sync::atomic::AtomicU64>>> =
        const { RefCell::new(None) };
}

#[cfg(feature = "test-support")]
thread_local! {
    /// Where this thread's connections count their commits, while a test
    /// counts them ([`count_commits_on_this_thread`]).
    static COMMITS: RefCell<Option<Arc<std::sync::atomic::AtomicU64>>> =
        const { RefCell::new(None) };
}

/// Test support: from now on, every connection this thread takes to any
/// store adds each transaction it commits to `counter` (one that wrote
/// nothing is not counted); `None` stops counting. A test holds a thread
/// to writing nothing with it: the window's UI thread, whose changes a
/// background writer makes (#629).
#[cfg(feature = "test-support")]
pub fn count_commits_on_this_thread(counter: Option<Arc<std::sync::atomic::AtomicU64>>) {
    let stopped = counter.is_none();
    COMMITS.with(|commits| *commits.borrow_mut() = counter);
    if stopped {
        let _ = KEPT.try_with(|kept| {
            if let Ok(mut kept) = kept.try_borrow_mut() {
                for kept in kept.iter_mut() {
                    let _ = kept.conn.commit_hook(None::<fn() -> bool>);
                }
            }
        });
    }
}

/// Points `conn`'s commit count at this thread's counter, if a test
/// counts.
#[cfg(feature = "test-support")]
fn count_commits(conn: &mut Connection) {
    COMMITS.with(|commits| {
        if let Some(counter) = commits.borrow().clone() {
            let _ = conn.commit_hook(Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }));
        }
    });
}

/// Test support: [`lock_waits`], for a test that waits until another
/// thread's connection has begun to wait for the write lock.
#[cfg(feature = "test-support")]
pub fn lock_waits_for_tests() -> u64 {
    lock_waits()
}

/// Test support: from now on, every connection this thread takes to any
/// store adds each SQLite virtual machine step it runs to `counter`;
/// `None` stops counting. The count is a measure of a read's work that
/// does not depend on the machine or on what else it is doing.
#[cfg(feature = "test-support")]
pub fn count_vm_steps_on_this_thread(counter: Option<Arc<std::sync::atomic::AtomicU64>>) {
    let stopped = counter.is_none();
    VM_STEPS.with(|steps| *steps.borrow_mut() = counter);
    if stopped {
        let _ = KEPT.try_with(|kept| {
            if let Ok(mut kept) = kept.try_borrow_mut() {
                for kept in kept.iter_mut() {
                    let _ = kept.conn.progress_handler(0, None::<fn() -> bool>);
                }
            }
        });
    }
}

/// Points `conn`'s step count at this thread's counter, if a test counts.
#[cfg(feature = "test-support")]
fn count_vm_steps(conn: &mut Connection) {
    VM_STEPS.with(|steps| {
        if let Some(counter) = steps.borrow().clone() {
            let _ = conn.progress_handler(
                1,
                Some(move || {
                    counter.fetch_add(1, Ordering::Relaxed);
                    false
                }),
            );
        }
    });
}

/// A connection a thread keeps for a store, with the list anchors it found.
struct Kept {
    store: Weak<()>,
    conn: Connection,
    anchors: ListAnchors,
}

/// A connection to a store, returned to its thread's cache when dropped.
pub(crate) struct StoreConnection {
    conn: Option<Connection>,
    anchors: ListAnchors,
    owner: Weak<()>,
}

impl StoreConnection {
    /// A kept connection for the store `token` identifies, or a new one
    /// opened at `path` with `key`.
    pub(crate) fn get(token: &StoreToken, path: &Path, key: &StoreKey) -> Result<Self> {
        let owner = Arc::downgrade(token);
        let kept = KEPT
            .try_with(|kept| {
                let mut kept = kept.borrow_mut();
                kept.retain(|kept| kept.store.strong_count() > 0);
                // The connection returned last: its page cache is the
                // warmest, and it holds the anchors the list found last.
                let index = kept
                    .iter()
                    .rposition(|kept| Weak::ptr_eq(&kept.store, &owner))?;
                Some(kept.remove(index))
            })
            .ok()
            .flatten();
        let (conn, anchors) = match kept {
            Some(kept) => (kept.conn, kept.anchors),
            None => (open_keyed(path, key)?, ListAnchors::default()),
        };
        #[cfg(feature = "test-support")]
        let conn = {
            let mut conn = conn;
            count_vm_steps(&mut conn);
            count_commits(&mut conn);
            conn
        };
        Ok(Self {
            conn: Some(conn),
            anchors,
            owner,
        })
    }

    /// The connection and the list anchors it keeps.
    pub(crate) fn with_anchors(&mut self) -> (&Connection, &mut ListAnchors) {
        (
            self.conn
                .as_ref()
                .expect("the connection is present until drop"),
            &mut self.anchors,
        )
    }
}

impl Deref for StoreConnection {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.conn
            .as_ref()
            .expect("the connection is present until drop")
    }
}

impl DerefMut for StoreConnection {
    fn deref_mut(&mut self) -> &mut Connection {
        self.conn
            .as_mut()
            .expect("the connection is present until drop")
    }
}

impl Drop for StoreConnection {
    fn drop(&mut self) {
        let Some(conn) = self.conn.take() else {
            return;
        };
        if self.owner.strong_count() == 0 || !conn.is_autocommit() {
            return;
        }
        let owner = self.owner.clone();
        let anchors = std::mem::take(&mut self.anchors);
        // During thread teardown the cache may be gone; the connection then
        // just closes.
        let _ = KEPT.try_with(move |kept| {
            let Ok(mut kept) = kept.try_borrow_mut() else {
                return;
            };
            let count = kept
                .iter()
                .filter(|kept| Weak::ptr_eq(&kept.store, &owner))
                .count();
            if count < KEPT_PER_STORE {
                kept.push(Kept {
                    store: owner,
                    conn,
                    anchors,
                });
            }
        });
    }
}

/// Closes this thread's kept connections of stores that have been dropped,
/// so their files can be deleted (Windows refuses while one is open).
pub(crate) fn close_dropped_store_connections() {
    let _ = KEPT.try_with(|kept| {
        if let Ok(mut kept) = kept.try_borrow_mut() {
            kept.retain(|kept| kept.store.strong_count() > 0);
        }
    });
}

/// Drops the list anchors this thread's kept connections of the store
/// `token` identifies hold, for the benchmarks' first deep read.
pub(crate) fn forget_list_anchors(token: &StoreToken) {
    let owner = Arc::downgrade(token);
    let _ = KEPT.try_with(|kept| {
        if let Ok(mut kept) = kept.try_borrow_mut() {
            for entry in kept
                .iter_mut()
                .filter(|entry| Weak::ptr_eq(&entry.store, &owner))
            {
                entry.anchors.clear();
            }
        }
    });
}

/// Set once a probe has shown SQLCipher fully set up in this process.
static SQLCIPHER_READY: AtomicBool = AtomicBool::new(false);

/// Held while probing, so a process's first opens wait for one probe.
static SQLCIPHER_SETUP: Mutex<()> = Mutex::new(());

/// How long to wait for another thread's SQLCipher set-up to finish.
const SQLCIPHER_SETUP_WAIT: Duration = Duration::from_secs(5);

/// Waits until SQLCipher has finished setting itself up in this process.
///
/// SQLite marks itself initialised, and lets other threads through, before
/// it runs SQLCipher's set-up (`SQLITE_EXTRA_INIT`). A connection keyed in
/// between is refused with SQLCipher's catch-all message, "PRAGMA key
/// requires a key of one or more characters", whatever the key (#514). So
/// the first open in a process goes through here alone: when it is the
/// process's first SQLite use, the probe's own open runs the whole set-up
/// before it returns; when another thread is part-way through it, the probe
/// is retried until the set-up is done.
pub(crate) fn sqlcipher_ready() -> Result<()> {
    if SQLCIPHER_READY.load(Ordering::Acquire) {
        return Ok(());
    }
    let _setup = SQLCIPHER_SETUP
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if SQLCIPHER_READY.load(Ordering::Acquire) {
        return Ok(());
    }
    let deadline = Instant::now() + SQLCIPHER_SETUP_WAIT;
    let mut pause = Duration::from_millis(1);
    loop {
        match probe_sqlcipher() {
            Ok(()) => {
                SQLCIPHER_READY.store(true, Ordering::Release);
                return Ok(());
            }
            Err(error) if Instant::now() >= deadline => {
                return Err(error.context("SQLCipher did not finish setting itself up"));
            }
            Err(_) => {
                thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(50));
            }
        }
    }
}

/// Whether SQLCipher is set up: it keys a throwaway in-memory database,
/// which fails until the set-up has begun, and has `sqlcipher_export`, the
/// last thing the set-up adds (new connections get it from then on).
fn probe_sqlcipher() -> Result<()> {
    let conn = Connection::open_in_memory().context("failed to open SQLite")?;
    conn.execute_batch("PRAGMA key = 'zmail-sqlcipher-probe';")
        .context("SQLCipher refused a key")?;
    let exports: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_function_list WHERE name = 'sqlcipher_export')",
            [],
            |row| row.get(0),
        )
        .context("failed to list SQLite's functions")?;
    if !exports {
        bail!("SQLCipher has not added sqlcipher_export yet");
    }
    Ok(())
}

/// Why a store key was refused before it reached SQLCipher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum UnusableStoreKey {
    /// No key material at all. SQLCipher would refuse it for `PRAGMA key`,
    /// and `ATTACH … KEY` with an empty key attaches a plaintext database.
    #[error("the store key for SQLCipher is empty")]
    Empty,
    /// Not SQLCipher's raw-key form, `"x'…'"` around 64 hexadecimal digits:
    /// SQLCipher would take it as a passphrase instead.
    #[error("the store key for SQLCipher is not a 32-byte raw key")]
    NotARawKey,
}

/// Length of a raw key in hexadecimal digits: 32 bytes.
const RAW_KEY_HEX_DIGITS: usize = 64;

/// `key` as the value of `PRAGMA key` or `ATTACH … KEY`, refused unless it
/// is a full raw key.
pub(crate) fn key_literal(key: &StoreKey) -> Result<Zeroizing<String>, UnusableStoreKey> {
    checked_key_literal(key.sqlcipher_key())
}

/// `literal` when it is SQLCipher's raw-key form, `"x'…'"` around exactly
/// [`RAW_KEY_HEX_DIGITS`] hexadecimal digits.
fn checked_key_literal(literal: Zeroizing<String>) -> Result<Zeroizing<String>, UnusableStoreKey> {
    let digits = literal
        .strip_prefix("\"x'")
        .and_then(|rest| rest.strip_suffix("'\""));
    match digits {
        _ if literal.is_empty() => Err(UnusableStoreKey::Empty),
        Some("") => Err(UnusableStoreKey::Empty),
        Some(digits)
            if digits.len() == RAW_KEY_HEX_DIGITS
                && digits.bytes().all(|digit| digit.is_ascii_hexdigit()) =>
        {
            Ok(literal)
        }
        _ => Err(UnusableStoreKey::NotARawKey),
    }
}

/// Opens a connection to the encrypted database at `path` with `key`, and
/// configures it. A wrong key, or a database that isn't encrypted, fails
/// here rather than at the first query.
pub(crate) fn open_keyed(path: &Path, key: &StoreKey) -> Result<Connection> {
    sqlcipher_ready()?;
    let mut conn =
        Connection::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    apply_key(&conn, key)?;
    configure_connection(&mut conn).map_err(|error| {
        if is_not_a_database(&error) {
            error.context(format!(
                "{} can't be decrypted with the store key",
                path.display()
            ))
        } else {
            error
        }
    })?;
    Ok(conn)
}

/// Opens the plaintext store at `path` to encrypt it (ADR 0005), with the
/// same wait for another connection's write lock as every keyed one.
/// `ATTACH` inherits its flags, and it has to create the encrypted copy.
pub(crate) fn open_plaintext(path: &Path) -> Result<Connection> {
    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("failed to open {}", path.display()))?;
    set_busy_handler(&mut conn)?;
    Ok(conn)
}

/// Keys a connection: SQLCipher needs this before anything reads the file.
/// An empty or malformed key is refused here and never reaches SQLCipher.
pub(crate) fn apply_key(conn: &Connection, key: &StoreKey) -> Result<()> {
    let literal = key_literal(key).context("failed to key the store connection")?;
    let statement = Zeroizing::new(format!("PRAGMA key = {};", *literal));
    conn.execute_batch(&statement)
        .context("failed to key the store connection")
}

/// How long a connection waits for another's write lock before it gives
/// up with "database is locked".
///
/// The window's changes (archive, flag, a draft) and the sync runtime
/// write from separate connections. Some sync writes held the lock for
/// seconds: a full snapshot of a 100,000-conversation IMAP account took
/// 6.4 s, and a Proton write that rebuilt the address history about 6 s
/// at a million conversations (#624). A full snapshot is now written in
/// short transactions and only a change to the account's own addresses
/// rebuilds the history (#629), but the window still waits for whatever
/// holds the lock; at 5 s it used to fail instead of saving the change.
/// This leaves room for the longest of those; a lock held past it is
/// taken to be stuck. Every connection to a store file has it, the
/// plaintext one opened to encrypt a store too (#629).
const BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// How often a connection waiting for the write lock tries again.
///
/// SQLite's own busy timeout tries again after 1, 2, 5, 10, 15, 20, 25,
/// 25, 25, 50, 50 and then every 100 ms, so a change made in the window
/// woke up to 100 ms after the lock was free, and a sync writing in short
/// transactions back to back took it again first (#629).
const LOCK_POLL: Duration = Duration::from_millis(1);

/// How many times this process's store connections have found the write
/// lock taken and waited. A writer that holds the lock compares it before
/// and after, to know that someone waited for it
/// ([`let_waiting_writers_in`]).
static LOCK_WAITS: AtomicU64 = AtomicU64::new(0);

/// [`LOCK_WAITS`] now.
pub(crate) fn lock_waits() -> u64 {
    LOCK_WAITS.load(Ordering::Relaxed)
}

/// Pauses after a commit that another connection of this process waited
/// for, until it has taken the lock: a pause of two polls, repeated while
/// connections are still waiting, at most eight times (16 ms). SQLite's
/// lock is not fair, so a writer that begins its next transaction at once
/// takes it again before a waiting connection wakes up.
pub(crate) fn let_waiting_writers_in() {
    let mut seen = lock_waits();
    for _ in 0..8 {
        thread::sleep(2 * LOCK_POLL);
        let now = lock_waits();
        if now == seen {
            return;
        }
        seen = now;
    }
}

/// Whether a connection that has waited `waited` for the write lock
/// keeps waiting.
fn keeps_waiting(waited: Duration) -> bool {
    waited < BUSY_TIMEOUT
}

/// The busy handler of every store connection: polls for the write lock
/// every [`LOCK_POLL`] until [`BUSY_TIMEOUT`], counting each wait in
/// [`LOCK_WAITS`]. `attempts` is how many times it was called before for
/// the same lock, 0 when a wait begins.
fn wait_for_write_lock(attempts: i32) -> bool {
    thread_local! {
        static WAITING_SINCE: std::cell::Cell<Option<Instant>> =
            const { std::cell::Cell::new(None) };
    }
    let now = Instant::now();
    let since = WAITING_SINCE.with(|since| match since.get() {
        Some(started) if attempts > 0 => started,
        _ => {
            since.set(Some(now));
            now
        }
    });
    if !keeps_waiting(now.saturating_duration_since(since)) {
        return false;
    }
    LOCK_WAITS.fetch_add(1, Ordering::Relaxed);
    thread::sleep(LOCK_POLL);
    true
}

/// Sets [`wait_for_write_lock`] as a store connection's busy handler.
/// Every connection to a store file is opened by [`open_keyed`] or
/// [`open_plaintext`], which call this; `connection_tests` holds the
/// crate to that (#629).
fn set_busy_handler(conn: &mut Connection) -> Result<()> {
    conn.busy_handler(Some(wait_for_write_lock))
        .context("failed to configure the SQLite busy handler")
}

/// Runs `call` on `conn` with no wait for the lock: what finds it taken
/// fails at once with "database is locked" (or does what it can, as a
/// checkpoint does), then the store's wait is set again.
pub(crate) fn without_waiting<T>(
    conn: &mut Connection,
    call: impl FnOnce(&Connection) -> T,
) -> Result<T> {
    conn.busy_handler(None::<fn(i32) -> bool>)
        .context("failed to stop waiting for the lock")?;
    let result = call(conn);
    set_busy_handler(conn)?;
    Ok(result)
}

fn configure_connection(conn: &mut Connection) -> Result<()> {
    set_busy_handler(conn)?;
    // The snapshot merge alone runs some 25 statements per thread; with
    // SQLite's default of 16 kept, each would be prepared again (#629).
    conn.set_prepared_statement_cache_capacity(64);
    conn.execute_batch(
        r#"
        PRAGMA foreign_keys = ON;
        PRAGMA journal_mode = WAL;
        PRAGMA synchronous = NORMAL;
        PRAGMA temp_store = MEMORY;
        PRAGMA cache_size = -16384;
        "#,
    )
    .context("failed to configure SQLite pragmas")
}

/// Whether `error` is SQLite's "file is not a database": a wrong key, or a
/// file that isn't encrypted (or isn't SQLite at all).
pub(crate) fn is_not_a_database(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code)
            == Some(ErrorCode::NotADatabase)
    })
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;
    use zeroize::Zeroizing;
    use zmail_security::vault::StoreKey;

    use super::{
        BUSY_TIMEOUT, UnusableStoreKey, apply_key, checked_key_literal, key_literal, open_keyed,
        sqlcipher_ready,
    };
    use crate::LocalStore;

    fn literal(value: &str) -> Result<Zeroizing<String>, UnusableStoreKey> {
        checked_key_literal(Zeroizing::new(value.to_owned()))
    }

    #[test]
    fn an_empty_key_never_reaches_sqlcipher() {
        assert_eq!(literal("").err(), Some(UnusableStoreKey::Empty));
        assert_eq!(literal("\"x''\"").err(), Some(UnusableStoreKey::Empty));
    }

    #[test]
    fn only_a_full_raw_key_reaches_sqlcipher() {
        let hex = "0123456789abcdefABCDEF0123456789".repeat(2);
        assert!(literal(&format!("\"x'{hex}'\"")).is_ok());
        for refused in [
            // A passphrase, short raw keys, a raw key with a salt, other quoting.
            "passphrase".to_owned(),
            "\"x'00'\"".to_owned(),
            format!("\"x'{}'\"", &hex[..62]),
            format!("\"x'{hex}{}'\"", &hex[..32]),
            format!("\"x'{}zz'\"", &hex[..62]),
            format!("x'{hex}'"),
            format!("'x'{hex}''"),
        ] {
            assert_eq!(
                literal(&refused).err(),
                Some(UnusableStoreKey::NotARawKey),
                "{refused}"
            );
        }
    }

    #[test]
    fn every_store_key_is_a_full_raw_key() {
        for _ in 0..64 {
            key_literal(&StoreKey::generate()).expect("a generated key is a raw key");
        }
    }

    #[test]
    fn a_refused_key_is_a_typed_error_naming_the_cause() {
        // As `apply_key` reports it.
        let error = anyhow::Error::from(literal("").expect_err("refused"))
            .context("failed to key the store connection");
        assert_eq!(
            error.downcast_ref::<UnusableStoreKey>(),
            Some(&UnusableStoreKey::Empty)
        );
        assert!(format!("{error:#}").contains("the store key for SQLCipher is empty"));
    }

    #[test]
    fn sqlcipher_is_set_up_before_a_connection_is_keyed() {
        sqlcipher_ready().expect("SQLCipher is set up");
        sqlcipher_ready().expect("and stays so");
        let conn = Connection::open_in_memory().expect("opens");
        apply_key(&conn, &StoreKey::generate()).expect("keys");
        let exports: bool = conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM pragma_function_list WHERE name = 'sqlcipher_export')",
                [],
                |row| row.get(0),
            )
            .expect("lists functions");
        assert!(exports);
    }

    /// Whether `conn` waits for the write lock with the store's busy
    /// handler: `holder`, another connection to the same file, holds the
    /// lock for 30 ms, and `conn` takes it once it is free, having polled
    /// for it ([`super::lock_waits`]). Without a handler it fails at once;
    /// with SQLite's own it does not count its waits.
    fn waits_for_the_lock(conn: &rusqlite::Connection, holder: rusqlite::Connection) -> bool {
        holder
            .execute_batch("BEGIN IMMEDIATE")
            .expect("the holder takes the lock");
        let before = super::lock_waits();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(30));
                holder.execute_batch("COMMIT").expect("the holder commits");
            });
            let took = conn.execute_batch("BEGIN IMMEDIATE; COMMIT").is_ok();
            took && super::lock_waits() > before
        })
    }

    #[test]
    fn a_waiting_connection_gives_up_after_the_busy_timeout() {
        assert!(super::keeps_waiting(std::time::Duration::ZERO));
        assert!(super::keeps_waiting(
            BUSY_TIMEOUT - std::time::Duration::from_millis(1)
        ));
        assert!(!super::keeps_waiting(BUSY_TIMEOUT));
        assert_eq!(BUSY_TIMEOUT, std::time::Duration::from_secs(30));
    }

    /// The code of `source` outside its inline test modules, which come
    /// last in each file.
    fn non_test_code(source: &str) -> &str {
        let lines: Vec<&str> = source.lines().collect();
        let start = lines.windows(2).position(|pair| {
            pair[0].trim() == "#[cfg(test)]"
                && pair[1].starts_with("mod ")
                && pair[1].trim_end().ends_with('{')
        });
        match start {
            Some(line) => {
                let offset: usize = lines[..line].iter().map(|text| text.len() + 1).sum();
                &source[..offset.min(source.len())]
            }
            None => source,
        }
    }

    /// The `.rs` files under `directory`, recursively.
    fn rust_files(directory: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(directory).expect("the source folder lists") {
            let path = entry.expect("the entry reads").path();
            if path.is_dir() {
                rust_files(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }

    /// #629: every connection to a store file waits up to
    /// [`BUSY_TIMEOUT`] for another's write lock, polling for it every
    /// millisecond, so a window change made during a sync write waits for
    /// it instead of failing with "database is locked", and takes the lock
    /// as soon as it is free. The connections the store hands out and the
    /// plaintext store opened for encrypting have it, and no other code in
    /// the crate opens a connection or sets a wait of its own: a new one
    /// has to go through [`open_keyed`] or [`super::open_plaintext`].
    #[test]
    fn every_store_connection_waits_as_long_for_the_write_lock() {
        let store = LocalStore::open_ephemeral().expect("store opens");
        let holder = || open_keyed(store.path(), store.store_key()).expect("opens");
        {
            let conn = store.connection().expect("connection");
            assert!(waits_for_the_lock(&conn, holder()));
        }
        let keyed = open_keyed(store.path(), store.store_key()).expect("opens");
        assert!(waits_for_the_lock(&keyed, holder()));
        let plaintext_path = store
            .path()
            .with_file_name(format!("plaintext-{}.sqlite3", std::process::id()));
        {
            let plaintext = super::open_plaintext(&plaintext_path).expect("opens");
            plaintext
                .execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE IF NOT EXISTS t (x);")
                .expect("the plaintext store is written");
            let other = super::open_plaintext(&plaintext_path).expect("opens");
            assert!(waits_for_the_lock(&plaintext, other));
        }
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", plaintext_path.display()));
        }

        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&source, &mut files);
        assert!(files.len() > 20, "the crate's sources were found");
        let mut offenders = Vec::new();
        for file in files {
            let name = file
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if name == "connection.rs" || name.ends_with("_tests.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&file).expect("the source reads");
            for opening in [
                "Connection::open",
                "open_with_flags",
                ".busy_timeout(",
                ".busy_handler(",
            ] {
                if non_test_code(&text).contains(opening) {
                    offenders.push(format!("{} uses {opening}", file.display()));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "store connections are opened only in connection.rs: {offenders:?}"
        );
    }

    /// Whether this connection has the marker temp table: temp tables live
    /// in one connection only, so they show which connection a call got.
    fn has_marker(conn: &rusqlite::Connection) -> bool {
        conn.query_row(
            "SELECT COUNT(*) FROM temp.sqlite_master WHERE name = 'marker'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .expect("temp schema reads")
            == 1
    }

    #[test]
    fn a_thread_reuses_its_connection() {
        let store = LocalStore::open_ephemeral().expect("store opens");
        {
            let conn = store.connection().expect("connection");
            conn.execute_batch("CREATE TEMP TABLE marker (x)")
                .expect("marker");
        }
        let conn = store.connection().expect("connection");
        assert!(has_marker(&conn), "the kept connection comes back");
        // A nested call gets a second connection, not the one in use.
        let nested = store.connection().expect("connection");
        assert!(!has_marker(&nested));
    }

    #[test]
    fn a_connection_inside_a_transaction_is_not_kept() {
        let store = LocalStore::open_ephemeral().expect("store opens");
        {
            let conn = store.connection().expect("connection");
            conn.execute_batch("CREATE TEMP TABLE marker (x); BEGIN;")
                .expect("marker and an open transaction");
        }
        let conn = store.connection().expect("connection");
        assert!(!has_marker(&conn), "a connection mid-transaction is closed");
        assert!(conn.is_autocommit());
    }

    #[test]
    fn other_threads_and_other_stores_get_their_own_connections() {
        let store = LocalStore::open_ephemeral().expect("store opens");
        let other = LocalStore::open_ephemeral().expect("store opens");
        {
            let conn = store.connection().expect("connection");
            conn.execute_batch("CREATE TEMP TABLE marker (x)")
                .expect("marker");
        }
        assert!(!has_marker(&other.connection().expect("connection")));
        std::thread::scope(|scope| {
            scope
                .spawn(|| assert!(!has_marker(&store.connection().expect("connection"))))
                .join()
                .expect("thread");
        });
        assert!(has_marker(&store.connection().expect("connection")));
    }

    #[test]
    fn dropping_a_store_closes_its_kept_connections() {
        let store = LocalStore::open_ephemeral().expect("store opens");
        let directory = store.path().parent().expect("parent").to_owned();
        store.list_accounts().expect("reads");
        assert!(directory.exists());
        drop(store);
        assert!(!directory.exists(), "nothing held the files open");
    }
}
