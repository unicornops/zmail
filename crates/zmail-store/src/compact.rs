//! Compacting the store: giving back the space deleted mail and replaced
//! search indexes leave in the database file.
//!
//! SQLite keeps a deleted row's pages as free pages inside the file and
//! reuses them as the store grows; it gives them back to the file system
//! only with `VACUUM`, which rewrites the whole file. That takes a while
//! on a large store (minutes at a million conversations), and other
//! writers wait for it, so it only ever runs when the user asks
//! (Settings → Mail, or `zmail-app compact`), never by itself.
//!
//! The same `VACUUM` turns on incremental auto-vacuum (it can only be
//! turned on by one). From then on the store records which pages are free
//! so they can be given back a few at a time: the search index rebuild
//! (`search_rebuild.rs`) does that for the old index it removes.
//!
//! `VACUUM` builds the new file in a temporary database. The store's
//! connections keep temporary data in memory (`temp_store = MEMORY`),
//! which here would need as much memory as the store is large, so this
//! connection keeps it in a file instead. SQLCipher encrypts that file
//! with the store's key (checked by `tests/compact.rs` on Linux).

use std::fs;

use anyhow::{Context, Result};

use crate::{LocalStore, connection};

/// How big the store's files were before and after compacting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactReport {
    /// The database file and its write-ahead log before, in bytes.
    pub before_bytes: u64,
    /// The same after.
    pub after_bytes: u64,
}

impl LocalStore {
    /// The size of the database file and its write-ahead log, in bytes.
    pub fn store_file_bytes(&self) -> u64 {
        ["", "-wal"]
            .iter()
            .filter_map(|suffix| {
                let mut path = self.path().as_os_str().to_owned();
                path.push(suffix);
                fs::metadata(&path).ok().map(|metadata| metadata.len())
            })
            .sum()
    }

    /// Rewrites the database file without its free pages (`VACUUM`), and
    /// turns on incremental auto-vacuum. Takes a while on a large store,
    /// and other writers (a sync, a change in a window) wait for it, for
    /// at most their busy timeout: run it only when the user asks, on a
    /// background thread.
    pub fn compact(&self) -> Result<CompactReport> {
        let before_bytes = self.store_file_bytes();
        // A connection of its own: its settings stay with it.
        let conn = connection::open_keyed(self.path(), self.store_key())?;
        conn.execute_batch(
            "PRAGMA temp_store = FILE;
             PRAGMA main.auto_vacuum = INCREMENTAL;
             VACUUM;",
        )
        .context("failed to compact the store")?;
        conn.query_row("PRAGMA main.wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .context("failed to checkpoint the store")?;
        drop(conn);
        Ok(CompactReport {
            before_bytes,
            after_bytes: self.store_file_bytes(),
        })
    }
}
