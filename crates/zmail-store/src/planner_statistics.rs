//! The query planner's statistics (#650).
//!
//! SQLite chooses how to run a query from what it knows about the tables:
//! without `ANALYZE` statistics it guesses, and for #628's Reminders count
//! it guessed a walk of every conversation in the store. Statistics
//! (`sqlite_stat1`) tell it roughly how many rows each table holds and how
//! many share each value of an index's leading columns. They can also
//! lead it astray, so the queries the window runs on every refresh name
//! the index they read (`threads_source` in `lib.rs`, and the search in a
//! folder), and the tests run them with and without statistics
//! (`virtual_folder_scale_tests.rs`).
//!
//! SQLite's advice for connections that stay open as long as the app
//! does is `PRAGMA optimize=0x10002` when it starts and `PRAGMA optimize`
//! every so often, rather than on close. A store's connections are kept
//! per thread for as long as the thread runs (`connection.rs`), so they
//! close only when the app quits, on whichever thread held them, the UI
//! thread among them; work there would hold up quitting. So
//! [`LocalStore::optimize`] is called by the sync lock holder on a
//! background thread, a little after it starts and then every hour
//! (`zmail-sync`'s `maintenance.rs`).
//!
//! It is bounded three ways:
//!
//! - **Only what needs it.** `PRAGMA optimize` with the `0x10000` bit
//!   picks the tables to analyse: those with an index that has no
//!   statistics yet, and those that have grown or shrunk tenfold since
//!   they were last analysed. Most runs pick none and cost a few B-tree
//!   size estimates.
//! - **Counts, not samples.** Each index is read for the number of rows
//!   that share each value of its leading columns (`sqlite_stat1`), up to
//!   [`ANALYSIS_LIMIT`] rows an index. Any limit leaves out the
//!   `sqlite_stat4` samples a plain `ANALYZE` gathers, which cost more
//!   than the counts to gather (3.0 s rather than 2.5 s for the whole
//!   store at a million conversations), and with which SQLite prepares a
//!   statement again each time it binds a value it has samples for: a
//!   move of 200 conversations to Spam ran 5% more VM steps with them,
//!   and the 500 of the performance runs took a quarter longer. A small
//!   limit is no cheaper, and its counts are wrong where it matters: at
//!   400 it put 401 conversations in each mailbox of a store where a
//!   million share one, and the planner then walked the whole Inbox to
//!   find 500 selected conversations by id (215 ms rather than 27 at a
//!   million). The first run on a large store therefore takes a few
//!   seconds, on a background thread, and the next only comes after a
//!   tenfold change.
//! - **One index at a time, and never waiting.** Each index (or table
//!   without one) is analysed in its own write transaction, without
//!   waiting for the write lock: a sync or a window change holding it
//!   means the run stops there and the next one picks up the rest.
//!   Between them a writer that waited for the lock has it first.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rusqlite::{Connection, ErrorCode};

use crate::{LocalStore, connection};

/// `PRAGMA analysis_limit` for the run: the counts are exact up to this
/// many rows an index, and the run gathers no `sqlite_stat4` samples (see
/// the module docs).
pub(crate) const ANALYSIS_LIMIT: u32 = 1_000_000;

/// `PRAGMA optimize`'s mask: analyse the tables that need it (`0x02`),
/// checking every table's size, not only those this connection has read
/// (`0x10000`), and only list the `ANALYZE` statements (`0x01`).
const LIST_TABLES_TO_ANALYSE: &str = "PRAGMA optimize = 0x10003";

/// What a [`LocalStore::optimize`] run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlannerStatistics {
    /// The tables it analysed.
    pub analysed: Vec<String>,
    /// Whether it stopped early because another connection held the write
    /// lock, leaving what it had not done to the next run.
    pub stopped_by_lock: bool,
    /// The longest it held the write lock for, analysing one index.
    pub longest_transaction: Duration,
}

impl LocalStore {
    /// Brings the query planner's statistics up to date (see the module
    /// docs): analyses the tables that have none, or have grown or shrunk
    /// tenfold since, an index at a time, and stops when another
    /// connection holds the write lock, leaving the rest to the next run.
    /// Call it on a background thread, never the UI thread: the first run
    /// on a large store reads every index.
    pub fn optimize(&self) -> Result<PlannerStatistics> {
        let mut conn = self.connection()?;
        let mut statistics = PlannerStatistics::default();
        // Listing them takes the write lock too (`PRAGMA optimize` begins a
        // write transaction once two tables might need analysing).
        let tables = match connection::without_waiting(&mut conn, tables_to_analyse)? {
            Ok(tables) => tables,
            Err(error) if is_busy(&error) => {
                statistics.stopped_by_lock = true;
                return Ok(statistics);
            }
            Err(error) => {
                return Err(anyhow::Error::from(error)
                    .context("failed to ask which tables need statistics"));
            }
        };
        if tables.is_empty() {
            return Ok(statistics);
        }
        conn.pragma_update(None, "analysis_limit", ANALYSIS_LIMIT)
            .context("failed to set the analysis limit")?;
        let analysed = analyse(&mut conn, &tables, &mut statistics);
        conn.pragma_update(None, "analysis_limit", 0)
            .context("failed to lift the analysis limit")?;
        analysed.map(|()| statistics)
    }

    /// Whether the query planner has statistics on the store's tables:
    /// [`Self::optimize`] has analysed at least one of them.
    pub fn planner_statistics_gathered(&self) -> Result<bool> {
        let conn = self.connection()?;
        let exists = conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'sqlite_stat1')",
                [],
                |row| row.get::<_, bool>(0),
            )
            .context("failed to look for the planner statistics")?;
        if !exists {
            return Ok(false);
        }
        conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_stat1)", [], |row| {
            row.get::<_, bool>(0)
        })
        .context("failed to read the planner statistics")
    }
}

/// Analyses `tables`, an index per write transaction (see [`parts`]),
/// recording in `statistics` what it did, until another connection holds
/// the write lock.
fn analyse(
    conn: &mut Connection,
    tables: &[String],
    statistics: &mut PlannerStatistics,
) -> Result<()> {
    let mut first = true;
    for table in tables {
        for part in parts(conn, table)? {
            if !first {
                connection::let_waiting_writers_in();
            }
            first = false;
            let started = Instant::now();
            let analysed = connection::without_waiting(conn, |conn| {
                conn.execute_batch(&format!("ANALYZE main.{}", quoted(&part)))
            })?;
            match analysed {
                Ok(()) => {
                    statistics.longest_transaction =
                        statistics.longest_transaction.max(started.elapsed());
                }
                Err(error) if is_busy(&error) => {
                    statistics.stopped_by_lock = true;
                    return Ok(());
                }
                Err(error) => {
                    return Err(anyhow::Error::from(error)
                        .context(format!("failed to analyse {part} of {table}")));
                }
            }
        }
        statistics.analysed.push(table.clone());
    }
    Ok(())
}

/// The tables `PRAGMA optimize` would analyse now, from the `ANALYZE`
/// statements it lists (`ANALYZE "main"."threads"`), less the empty ones.
/// An empty table without an index gets no statistics from `ANALYZE`, so
/// `PRAGMA optimize` would list it on every run; it needs none.
fn tables_to_analyse(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let statements = conn
        .prepare(LIST_TABLES_TO_ANALYSE)?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut tables = Vec::new();
    for table in statements
        .iter()
        .filter_map(|statement| table_of(statement))
    {
        let has_rows = conn.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM main.{})", quoted(&table)),
            [],
            |row| row.get::<_, bool>(0),
        )?;
        if has_rows {
            tables.push(table);
        }
    }
    Ok(tables)
}

/// What analysing `table` takes, one write transaction each: each of its
/// indexes, or the table itself when it has none, so the write lock is
/// held for one index at a time.
fn parts(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let indexes = conn
        .prepare_cached("SELECT name FROM pragma_index_list(?1) ORDER BY name")?
        .query_map([table], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .with_context(|| format!("failed to list the indexes of {table}"))?;
    Ok(if indexes.is_empty() {
        vec![table.to_owned()]
    } else {
        indexes
    })
}

/// `name` as a quoted SQL identifier.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The table an `ANALYZE "main"."name"` statement names.
fn table_of(statement: &str) -> Option<String> {
    let quoted = statement.strip_prefix("ANALYZE \"main\".\"")?;
    let name = quoted.strip_suffix('"')?;
    Some(name.replace("\"\"", "\""))
}

/// Whether `error` is SQLite's "database is locked": another connection
/// holds the write lock.
fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

#[cfg(test)]
mod tests {
    use zmail_core::{
        AccountSyncSnapshot, MailboxSnapshot, MessageSnapshot, ProtocolKind, ThreadSnapshot,
    };

    use super::table_of;
    use crate::{LocalStore, connection::open_keyed};

    /// `count` one-message conversations in an Inbox, numbered from
    /// `first`.
    fn inbox(first: usize, count: usize) -> AccountSyncSnapshot {
        let threads = (first..first + count)
            .map(|index| {
                let at = format!(
                    "2026-02-{:02}T{:02}:{:02}:00Z",
                    1 + index / 1_440 % 28,
                    index / 60 % 24,
                    index % 60
                );
                ThreadSnapshot {
                    remote_thread_id: format!("thread-{index}"),
                    subject: format!("Report {index}"),
                    participants: "Kai Santos".to_owned(),
                    preview: "Numbers attached".to_owned(),
                    is_flagged: index % 20 == 0,
                    has_attachments: false,
                    unread_count: usize::from(index % 3 == 0),
                    latest_message_at: at.clone(),
                    messages: vec![MessageSnapshot {
                        remote_id: format!("message-{index}"),
                        identity_email: "ops1@zmail.dev".to_owned(),
                        sender: "Kai Santos <kai@example.com>".to_owned(),
                        reply_to: None,
                        recipients: "ops1@zmail.dev".to_owned(),
                        subject: format!("Report {index}"),
                        body_preview: "Numbers attached".to_owned(),
                        body_text: None,
                        sanitized_html: None,
                        raw_html: None,
                        has_remote_content: false,
                        is_read: index % 3 != 0,
                        is_flagged: index % 20 == 0,
                        received_at: at,
                        attachments: Vec::new(),
                        headers: Default::default(),
                    }],
                }
            })
            .collect();
        AccountSyncSnapshot {
            checkpoint: "test".to_owned(),
            detail: "test".to_owned(),
            identities: None,
            mailboxes: vec![MailboxSnapshot {
                name: "INBOX".to_owned(),
                role: Some("inbox".to_owned()),
                threads,
                ..Default::default()
            }],
        }
    }

    /// The tables the planner has statistics on.
    fn analysed_tables(store: &LocalStore) -> Vec<String> {
        let conn = store.connection().expect("connection");
        let mut statement = conn
            .prepare("SELECT DISTINCT tbl FROM sqlite_stat1 ORDER BY tbl")
            .expect("the statistics are read");
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .expect("the statistics are read")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("the statistics are read")
    }

    #[test]
    fn the_first_run_analyses_the_tables_and_the_next_finds_nothing_to_do() {
        let store = LocalStore::open_ephemeral().expect("store opens");
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account");
        store
            .replace_account_snapshot(account_id, &inbox(0, 300))
            .expect("the mail is written");
        assert!(!store.planner_statistics_gathered().expect("looked up"));

        let first = store.optimize().expect("the first run works");
        for table in ["threads", "messages", "mailboxes", "accounts", "identities"] {
            assert!(
                first.analysed.iter().any(|analysed| analysed == table),
                "the first run analyses {table}: {first:?}"
            );
        }
        assert!(!first.stopped_by_lock);
        assert!(store.planner_statistics_gathered().expect("looked up"));
        let tables = analysed_tables(&store);
        assert!(tables.contains(&"threads".to_owned()), "{tables:?}");
        let conn = store.connection().expect("connection");
        // Counts: all 300 conversations in the one mailbox, and no
        // samples.
        let by_mailbox: String = conn
            .query_row(
                "SELECT stat FROM sqlite_stat1 WHERE idx = 'idx_threads_mailbox_order'",
                [],
                |row| row.get(0),
            )
            .expect("the index has statistics");
        assert!(by_mailbox.starts_with("300 300 "), "{by_mailbox}");
        let samples: i64 = conn
            .query_row(
                "SELECT CASE WHEN EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'sqlite_stat4') \
                 THEN (SELECT COUNT(*) FROM sqlite_stat4) ELSE 0 END",
                [],
                |row| row.get(0),
            )
            .expect("the samples are counted");
        assert_eq!(samples, 0);
        // The limit is the run's alone.
        let limit: i64 = conn
            .query_row("PRAGMA analysis_limit", [], |row| row.get(0))
            .expect("the limit reads");
        assert_eq!(limit, 0);
        drop(conn);

        assert_eq!(
            store.optimize().expect("the second run works"),
            super::PlannerStatistics::default(),
            "nothing has changed tenfold, so nothing is analysed again"
        );
    }

    #[test]
    fn a_table_that_grows_tenfold_is_analysed_again() {
        let store = LocalStore::open_ephemeral().expect("store opens");
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account");
        store
            .replace_account_snapshot(account_id, &inbox(0, 100))
            .expect("the mail is written");
        store.optimize().expect("the first run works");
        store
            .merge_account_snapshot(account_id, &inbox(100, 1_400))
            .expect("more mail is written");
        let again = store.optimize().expect("the run works");
        assert!(
            again.analysed.iter().any(|table| table == "threads"),
            "fifteen times the conversations: {again:?}"
        );
        assert!(
            !again.analysed.iter().any(|table| table == "accounts"),
            "the accounts did not change: {again:?}"
        );
    }

    #[test]
    fn a_run_never_waits_for_the_write_lock_and_leaves_the_tables_for_the_next() {
        let store = LocalStore::open_ephemeral().expect("store opens");
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account");
        store
            .replace_account_snapshot(account_id, &inbox(0, 300))
            .expect("the mail is written");
        let holder = open_keyed(store.path(), store.store_key()).expect("opens");
        holder
            .execute_batch("BEGIN IMMEDIATE")
            .expect("another connection takes the write lock");
        let started = std::time::Instant::now();
        let blocked = store.optimize().expect("the run works");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "the run did not wait for the lock"
        );
        assert!(blocked.analysed.is_empty(), "{blocked:?}");
        assert!(blocked.stopped_by_lock, "{blocked:?}");
        assert!(!store.planner_statistics_gathered().expect("looked up"));

        holder
            .execute_batch("COMMIT")
            .expect("the lock is released");
        let next = store.optimize().expect("the next run works");
        assert!(!next.stopped_by_lock);
        assert!(next.analysed.iter().any(|table| table == "threads"));
    }

    #[test]
    fn the_table_is_read_from_the_analyze_statement() {
        assert_eq!(
            table_of("ANALYZE \"main\".\"threads\"").as_deref(),
            Some("threads")
        );
        assert_eq!(
            table_of("ANALYZE \"main\".\"odd\"\"name\"").as_deref(),
            Some("odd\"name")
        );
        assert_eq!(table_of("ANALYZE \"temp\".\"threads\""), None);
        assert_eq!(table_of("SELECT 1"), None);
    }
}
