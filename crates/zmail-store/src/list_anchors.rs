//! Finding a deep page of the thread list without walking to it (#242).
//!
//! A page of the list is the threads at rows `start..end` of a mailbox or
//! virtual mailbox, newest first (`latest_message_at DESC, id DESC`).
//! `LIMIT … OFFSET start` finds row `start` by walking the order index
//! entry by entry, about 3 ms at row 100,000, which a scrollbar drag pays
//! on every frame. So each connection keeps the sort keys of rows at
//! multiples of [`STRIDE`], per (selection, filter): its anchors. A page
//! at row `start` seeks to the anchor at row `start / STRIDE * STRIDE` and
//! walks fewer than `STRIDE` rows from there.
//!
//! An anchor is found the first time a page needs it, by walking from the
//! nearest anchor above it (or the top), so a page never costs more than
//! the plain `OFFSET` walk did, and the walks get shorter as a drag fills
//! the anchors in.
//!
//! An anchor is only right while nothing has changed: a thread added,
//! moved, removed, flagged, read or re-sorted above it moves it to another
//! row. A connection therefore keeps its anchors only while the database
//! is exactly as it was when it found them, which it tells by a stamp of
//! two counters SQLite keeps for it:
//!
//! - `PRAGMA data_version` changes when any other connection, in this
//!   process or another, commits a change;
//! - `total_changes()` counts the rows this connection has changed itself.
//!
//! Any change to the database at all, not only to threads, so drops every
//! anchor the connection holds. The stamp is the first thing read in the
//! read transaction that then finds the anchors and reads the page, and a
//! read transaction sees one snapshot from its first read, so a write that
//! lands while a page is read cannot be half seen: it either comes before
//! the snapshot, and the stamp shows it, or after, and the next read's
//! stamp does. A stale anchor therefore costs a walk, never a wrong page.

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, types::Value};
use zmail_core::{MailboxSelection, ThreadFilter};

/// Rows between anchors: a page walks fewer than this many rows from its
/// anchor. Tests use a small stride, so a list of a few hundred threads
/// has many anchors.
pub(crate) const STRIDE: usize = if cfg!(test) { 5 } else { 1_000 };

/// Anchor sets a connection keeps; the least recently used goes first.
const MAX_SETS: usize = 8;

/// A row's place in the list's order.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SortKey {
    latest_message_at: String,
    id: i64,
}

/// What a connection has seen of the database: equal stamps mean nothing
/// has changed in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    /// Changes when another connection commits.
    data_version: i64,
    /// Rows this connection has changed.
    total_changes: u64,
}

impl Stamp {
    fn read(conn: &Connection) -> Result<Self> {
        let data_version = conn
            .prepare_cached("PRAGMA data_version")?
            .query_row([], |row| row.get(0))
            .context("failed to read the database's data version")?;
        Ok(Self {
            data_version,
            total_changes: conn.total_changes(),
        })
    }
}

/// The anchors of one (selection, filter).
#[derive(Debug)]
struct AnchorSet {
    selection: MailboxSelection,
    filter: ThreadFilter,
    /// `(n, key)`: `key` is the sort key of row `n * STRIDE`, by `n`.
    anchors: Vec<(usize, SortKey)>,
    /// The list has fewer than `n * STRIDE + 1` rows, so there is no
    /// anchor `n` or later.
    end: Option<usize>,
    last_used: u64,
}

impl AnchorSet {
    /// The anchor nearest above or at anchor `n`, if any.
    fn at_or_before(&self, n: usize) -> Option<&(usize, SortKey)> {
        let after = self.anchors.partition_point(|(known, _)| *known <= n);
        after.checked_sub(1).map(|index| &self.anchors[index])
    }
}

/// A connection's anchors, kept with it between calls
/// ([`crate::connection::StoreConnection`]).
#[derive(Debug, Default)]
pub(crate) struct ListAnchors {
    stamp: Option<Stamp>,
    sets: Vec<AnchorSet>,
    uses: u64,
}

/// Where a page starts: `offset` rows on from the row with the sort key in
/// `clause` (that row is at offset 0).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Seek {
    /// `" AND (…) <= (…)"`, to append to the page's `WHERE`.
    pub(crate) clause: String,
    /// The clause's two parameters.
    pub(crate) values: [Value; 2],
    pub(crate) offset: usize,
}

/// The clause that starts a walk at `key`, numbering its two parameters
/// from `first`.
fn seek_clause(key: &SortKey, first: usize) -> (String, [Value; 2]) {
    (
        format!(
            " AND (threads.latest_message_at, threads.id) <= (?{first}, ?{})",
            first + 1
        ),
        [key.latest_message_at.clone().into(), key.id.into()],
    )
}

impl ListAnchors {
    /// Where the page at row `start` of `selection` under `filter` starts,
    /// finding the anchor it needs; `None` to walk from the top.
    /// `selection_filter` is the page's `WHERE` clause for them, with its
    /// anonymous parameters' `selection_values`.
    ///
    /// `conn` must be in a read transaction, begun with this call as its
    /// first read, that then reads the page, so the stamp, the anchors and
    /// the page see one snapshot of the database.
    pub(crate) fn seek(
        &mut self,
        conn: &Connection,
        selection: &MailboxSelection,
        filter: ThreadFilter,
        selection_filter: &str,
        selection_values: &[Value],
        start: usize,
    ) -> Result<Option<Seek>> {
        let wanted = start / STRIDE;
        if wanted == 0 {
            return Ok(None);
        }
        let stamp = Stamp::read(conn)?;
        if self.stamp != Some(stamp) {
            self.sets.clear();
            self.stamp = Some(stamp);
        }
        let set = self.set(selection, filter);
        let first = selection_values.len() + 1;
        let mut nearest = set.at_or_before(wanted).cloned();
        let found = nearest.as_ref().is_some_and(|(n, _)| *n == wanted);
        let beyond_end = set.end.is_some_and(|end| wanted >= end);
        if !found && !beyond_end {
            // Walk from the nearest anchor above (offset 0 of the walk is
            // that anchor's row) or from the top.
            let (from, clause, mut values) = match &nearest {
                Some((n, key)) => {
                    let (clause, key) = seek_clause(key, first);
                    let mut values = selection_values.to_vec();
                    values.extend(key);
                    (*n, clause, values)
                }
                None => (0, String::new(), selection_values.to_vec()),
            };
            values.push((((wanted - from) * STRIDE) as i64).into());
            let sql = format!(
                r#"
                SELECT threads.latest_message_at, threads.id
                FROM threads
                WHERE {selection_filter}{clause}
                ORDER BY threads.latest_message_at DESC, threads.id DESC
                LIMIT 1 OFFSET ?{}
                "#,
                values.len()
            );
            let key = conn
                .prepare_cached(&sql)?
                .query_row(rusqlite::params_from_iter(values), |row| {
                    Ok(SortKey {
                        latest_message_at: row.get(0)?,
                        id: row.get(1)?,
                    })
                })
                .optional()
                .context("failed to find a list anchor")?;
            match key {
                Some(key) => {
                    let index = set.anchors.partition_point(|(n, _)| *n < wanted);
                    set.anchors.insert(index, (wanted, key.clone()));
                    nearest = Some((wanted, key));
                }
                None => {
                    set.end = Some(set.end.map_or(wanted, |end| end.min(wanted)));
                }
            }
        }
        Ok(nearest.map(|(n, key)| {
            let (clause, values) = seek_clause(&key, first);
            Seek {
                clause,
                values,
                offset: start - n * STRIDE,
            }
        }))
    }

    /// The anchor set of `selection` under `filter`, made if need be.
    fn set(&mut self, selection: &MailboxSelection, filter: ThreadFilter) -> &mut AnchorSet {
        self.uses += 1;
        let uses = self.uses;
        let index = match self
            .sets
            .iter()
            .position(|set| set.selection == *selection && set.filter == filter)
        {
            Some(index) => index,
            None => {
                if self.sets.len() >= MAX_SETS
                    && let Some(oldest) = self
                        .sets
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, set)| set.last_used)
                        .map(|(index, _)| index)
                {
                    self.sets.swap_remove(oldest);
                }
                self.sets.push(AnchorSet {
                    selection: *selection,
                    filter,
                    anchors: Vec::new(),
                    end: None,
                    last_used: uses,
                });
                self.sets.len() - 1
            }
        };
        let set = &mut self.sets[index];
        set.last_used = uses;
        set
    }

    /// How many anchors this connection holds, over all its sets.
    #[cfg(test)]
    pub(crate) fn anchor_count(&self) -> usize {
        self.sets.iter().map(|set| set.anchors.len()).sum()
    }

    /// Drops every anchor, as a change to the database would.
    pub(crate) fn clear(&mut self) {
        self.sets.clear();
        self.stamp = None;
    }
}
