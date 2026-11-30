//! Compacting the store. Stub: the API the tests drive; implemented in the
//! next commit.

use anyhow::Result;

use crate::LocalStore;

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
        0
    }

    /// Gives the store file's free space back. Stub.
    pub fn compact(&self) -> Result<CompactReport> {
        Ok(CompactReport {
            before_bytes: 0,
            after_bytes: 0,
        })
    }
}
