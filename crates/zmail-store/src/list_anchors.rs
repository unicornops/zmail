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
//! A change moves anchors to other rows: a thread added, moved, removed,
//! flagged, read or re-sorted above an anchor moves it down or up. An
//! anchor is therefore a sort key and the number of rows before it, the
//! rows with a greater key, and a page seeks to the key and walks on
//! from it. The key needs no row of its own: when its thread goes, the
//! rows from its place on are still the rows at or below the key. Only
//! the count can go stale, and a change says by how much (#660).
//!
//! Every change to a thread's place in any list is written down where
//! every connection, in this process or another, can read it: triggers on
//! `threads` add a row to `thread_list_changes` ([`THREAD_LIST_CHANGES_SCHEMA`])
//! with the thread's mailbox, latest message time and marks (unread,
//! flagged, has attachments) before and after the change, in the
//! transaction that made it. A change to `mailboxes` that may change which
//! mailboxes a list shows (one added or removed, a role, sort order or
//! account changed) writes a row with no thread, which drops every anchor.
//!
//! A connection notices that the database has changed by a stamp of two
//! counters SQLite keeps for it:
//!
//! - `PRAGMA data_version` changes when any other connection, in this
//!   process or another, commits a change;
//! - `total_changes()` counts the rows this connection has changed itself.
//!
//! When the stamp has moved, it reads the changes since the last one it
//! applied and moves each anchor by the threads that came into the list
//! above it less those that left from above it. That works for the lists
//! whose rows are a function of a thread's own row: a mailbox, or the
//! Unified view of a role (each account's first mailbox with it), with or
//! without a filter. Flagged and Reminders also depend on other rows and
//! tables (a conversation's other copies, its reminder), so their anchors
//! are dropped at any change, as every anchor was before #660. So are all
//! of a connection's anchors when the changes it has not applied are more
//! than [`MAX_CHANGES`], or have been pruned from the table: a walk from
//! the top is then cheaper, or the only way.
//!
//! The stamp is the first thing read in the read transaction that then
//! reads the changes, finds the anchors and reads the page, and a read
//! transaction sees one snapshot from its first read, so a write that
//! lands while a page is read cannot be half seen: the changes and the
//! page are read from the same snapshot, and the changes are applied up to
//! the newest the snapshot holds. A missed change would cost a wrong page,
//! which `list_page_tests` checks against the `OFFSET` query under random
//! changes from every kind of writer.

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, types::Value};
use zmail_core::{MailboxSelection, ThreadFilter, VirtualMailbox};

/// Rows between anchors: a page walks fewer than this many rows from its
/// anchor. Tests use a small stride, so a list of a few hundred threads
/// has many anchors.
pub(crate) const STRIDE: usize = if cfg!(test) { 5 } else { 1_000 };

/// Anchor sets a connection keeps; the least recently used goes first.
const MAX_SETS: usize = 8;

/// The most changes a connection applies to its anchors at once; with
/// more it drops them and the next deep page walks from the top. Applying
/// a change costs about what walking a few rows does, and a sync's commit
/// writes a few thousand (a Proton stretch of 1,024 messages files each
/// in several mailboxes), so this stays well below the walk to the middle
/// of a large mailbox. Tests use a small number, so they reach it.
pub(crate) const MAX_CHANGES: i64 = if cfg!(test) { 100 } else { 20_000 };

/// The list changes the triggers write (see the module docs), migration
/// 0049. `marks` is 1 for unread (`unread_count > 0`), 2 for flagged
/// (`is_flagged = 1`) and 4 for attachments (`has_attachments = 1`), the
/// conditions `thread_filter_clause` filters on. The table keeps the last
/// 65,536 changes or so: one write in 1,024 prunes the older ones, which
/// is more than [`MAX_CHANGES`], so a connection only finds the changes
/// it needs gone when it would drop its anchors anyway. A later migration
/// that rebuilds `threads` or `mailboxes` must create the triggers again.
pub(crate) const THREAD_LIST_CHANGES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS thread_list_changes (
    seq INTEGER PRIMARY KEY,
    thread_id INTEGER,
    old_mailbox_id INTEGER,
    old_latest_message_at TEXT,
    old_marks INTEGER,
    new_mailbox_id INTEGER,
    new_latest_message_at TEXT,
    new_marks INTEGER
);

CREATE TRIGGER IF NOT EXISTS thread_list_changes_prune AFTER INSERT ON thread_list_changes
WHEN new.seq % 1024 = 0
BEGIN
    DELETE FROM thread_list_changes WHERE seq <= new.seq - 65536;
END;

CREATE TRIGGER IF NOT EXISTS thread_list_changes_insert AFTER INSERT ON threads
BEGIN
    INSERT INTO thread_list_changes (
        thread_id, new_mailbox_id, new_latest_message_at, new_marks
    )
    VALUES (
        new.id, new.mailbox_id, new.latest_message_at,
        (new.unread_count > 0) + 2 * (new.is_flagged = 1) + 4 * (new.has_attachments = 1)
    );
END;

CREATE TRIGGER IF NOT EXISTS thread_list_changes_delete AFTER DELETE ON threads
BEGIN
    INSERT INTO thread_list_changes (
        thread_id, old_mailbox_id, old_latest_message_at, old_marks
    )
    VALUES (
        old.id, old.mailbox_id, old.latest_message_at,
        (old.unread_count > 0) + 2 * (old.is_flagged = 1) + 4 * (old.has_attachments = 1)
    );
END;

CREATE TRIGGER IF NOT EXISTS thread_list_changes_update
AFTER UPDATE OF mailbox_id, latest_message_at, unread_count, is_flagged, has_attachments
ON threads
WHEN old.mailbox_id IS NOT new.mailbox_id
    OR old.latest_message_at IS NOT new.latest_message_at
    OR (old.unread_count > 0) IS NOT (new.unread_count > 0)
    OR (old.is_flagged = 1) IS NOT (new.is_flagged = 1)
    OR (old.has_attachments = 1) IS NOT (new.has_attachments = 1)
BEGIN
    INSERT INTO thread_list_changes (
        thread_id,
        old_mailbox_id, old_latest_message_at, old_marks,
        new_mailbox_id, new_latest_message_at, new_marks
    )
    VALUES (
        new.id,
        old.mailbox_id, old.latest_message_at,
        (old.unread_count > 0) + 2 * (old.is_flagged = 1) + 4 * (old.has_attachments = 1),
        new.mailbox_id, new.latest_message_at,
        (new.unread_count > 0) + 2 * (new.is_flagged = 1) + 4 * (new.has_attachments = 1)
    );
END;

CREATE TRIGGER IF NOT EXISTS thread_list_changes_mailbox_insert AFTER INSERT ON mailboxes
BEGIN
    INSERT INTO thread_list_changes (thread_id) VALUES (NULL);
END;

CREATE TRIGGER IF NOT EXISTS thread_list_changes_mailbox_delete AFTER DELETE ON mailboxes
BEGIN
    INSERT INTO thread_list_changes (thread_id) VALUES (NULL);
END;

CREATE TRIGGER IF NOT EXISTS thread_list_changes_mailbox_update
AFTER UPDATE OF role, sort_order, account_id ON mailboxes
WHEN old.role IS NOT new.role
    OR old.sort_order IS NOT new.sort_order
    OR old.account_id IS NOT new.account_id
BEGIN
    INSERT INTO thread_list_changes (thread_id) VALUES (NULL);
END;
"#;

/// A row's place in the list's order. Ordered as the list is read
/// backwards (`latest_message_at`, then `id`, as SQLite compares them: the
/// text byte by byte), so a greater key is higher in the list.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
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

/// Which threads a list shows, for the lists whose rows depend only on
/// each thread's own row.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Members {
    /// The mailboxes it lists, sorted.
    mailboxes: Vec<i64>,
    /// The marks a thread needs one of (its filter), or 0 for any.
    marks: i64,
}

impl Members {
    /// Whether a thread in `mailbox_id` with `marks` is in the list.
    fn contains(&self, mailbox_id: i64, marks: i64) -> bool {
        self.mailboxes.binary_search(&mailbox_id).is_ok()
            && (self.marks == 0 || marks & self.marks != 0)
    }
}

/// The marks `filter` keeps, as the changes table writes them.
fn filter_marks(filter: ThreadFilter) -> i64 {
    match filter {
        ThreadFilter::All => 0,
        ThreadFilter::Unread => 1,
        ThreadFilter::Flagged => 2,
        ThreadFilter::HasAttachments => 4,
    }
}

/// Which threads `selection` lists under `filter`, when that depends on
/// nothing but each thread's own row; `None` for Flagged and Reminders.
fn members(
    conn: &Connection,
    selection: &MailboxSelection,
    filter: ThreadFilter,
) -> Result<Option<Members>> {
    let mailboxes = match selection {
        MailboxSelection::Mailbox { mailbox_id, .. } => vec![*mailbox_id],
        // As `selection_filter` lists them: each account's first mailbox
        // with the role.
        MailboxSelection::Virtual(VirtualMailbox::Unified(role)) => {
            let mut mailboxes = conn
                .prepare_cached(
                    r#"
                    SELECT (
                        SELECT role_mailbox.id FROM mailboxes AS role_mailbox
                        WHERE role_mailbox.account_id = accounts.id
                          AND lower(role_mailbox.role) = ?1
                        ORDER BY role_mailbox.sort_order, role_mailbox.id
                        LIMIT 1
                    )
                    FROM accounts
                    "#,
                )?
                .query_map([role.as_str()], |row| row.get::<_, Option<i64>>(0))?
                .filter_map(Result::transpose)
                .collect::<rusqlite::Result<Vec<i64>>>()
                .context("failed to read a unified list's mailboxes")?;
            mailboxes.sort_unstable();
            mailboxes.dedup();
            mailboxes
        }
        MailboxSelection::Virtual(VirtualMailbox::Flagged | VirtualMailbox::Reminders) => {
            return Ok(None);
        }
    };
    Ok(Some(Members {
        mailboxes,
        marks: filter_marks(filter),
    }))
}

/// One row of `thread_list_changes`: where a thread was in the lists, and
/// where it is now; `None` for a thread added or removed. A change with no
/// thread (`thread` false) may have moved any list.
#[derive(Debug)]
struct ListChange {
    thread: bool,
    old: Option<(i64, i64, SortKey)>,
    new: Option<(i64, i64, SortKey)>,
}

/// The changes after `after` up to `through`, oldest first.
fn read_changes(conn: &Connection, after: i64, through: i64) -> Result<Vec<ListChange>> {
    let side = |row: &rusqlite::Row<'_>, first: usize, id: Option<i64>| {
        Ok::<_, rusqlite::Error>(
            match (
                id,
                row.get::<_, Option<i64>>(first)?,
                row.get::<_, Option<String>>(first + 1)?,
            ) {
                (Some(id), Some(mailbox_id), Some(latest_message_at)) => Some((
                    mailbox_id,
                    row.get::<_, Option<i64>>(first + 2)?.unwrap_or(0),
                    SortKey {
                        latest_message_at,
                        id,
                    },
                )),
                _ => None,
            },
        )
    };
    conn.prepare_cached(
        r#"
        SELECT
            thread_id,
            old_mailbox_id, old_latest_message_at, old_marks,
            new_mailbox_id, new_latest_message_at, new_marks
        FROM thread_list_changes
        WHERE seq > ?1 AND seq <= ?2
        ORDER BY seq
        "#,
    )?
    .query_map([after, through], |row| {
        let id = row.get::<_, Option<i64>>(0)?;
        Ok(ListChange {
            thread: id.is_some(),
            old: side(row, 1, id)?,
            new: side(row, 4, id)?,
        })
    })?
    .collect::<rusqlite::Result<Vec<_>>>()
    .context("failed to read the thread list's changes")
}

/// The anchors of one (selection, filter).
#[derive(Debug)]
struct AnchorSet {
    selection: MailboxSelection,
    filter: ThreadFilter,
    /// Which threads the list shows, when changes can move its anchors;
    /// `None` drops them at any change.
    members: Option<Members>,
    /// `(row, key)` by row: `row` threads of the list come before `key`'s
    /// place, so a walk from `key` starts at row `row`.
    anchors: Vec<(usize, SortKey)>,
    /// The list has no row `end` (it has `end` rows or fewer), as a walk
    /// found. Dropped at any change.
    end: Option<usize>,
    last_used: u64,
}

impl AnchorSet {
    /// The anchor nearest above or at row `row`, if any.
    fn at_or_before(&self, row: usize) -> Option<&(usize, SortKey)> {
        let after = self.anchors.partition_point(|(known, _)| *known <= row);
        after.checked_sub(1).map(|index| &self.anchors[index])
    }

    /// Moves the anchors by `changes`, if the list's rows depend only on
    /// each thread's own row. Returns whether the set still holds.
    fn apply(&mut self, changes: &[ListChange]) -> bool {
        let Some(members) = &self.members else {
            return false;
        };
        // The keys of threads that left the list and came into it.
        let mut left = Vec::new();
        let mut came = Vec::new();
        for change in changes {
            if !change.thread {
                return false;
            }
            if let Some((mailbox_id, marks, key)) = &change.old
                && members.contains(*mailbox_id, *marks)
            {
                left.push(key);
            }
            if let Some((mailbox_id, marks, key)) = &change.new
                && members.contains(*mailbox_id, *marks)
            {
                came.push(key);
            }
        }
        if left.is_empty() && came.is_empty() {
            return true;
        }
        left.sort_unstable();
        came.sort_unstable();
        self.end = None;
        for (row, key) in &mut self.anchors {
            let key = &*key;
            // Rows before an anchor have greater keys than it.
            let above =
                |keys: &[&SortKey]| keys.len() - keys.partition_point(|other| *other <= key);
            let moved = row
                .checked_add(above(&came))
                .and_then(|row| row.checked_sub(above(&left)));
            match moved {
                Some(moved) => *row = moved,
                // A change the anchors cannot have seen come in.
                None => return false,
            }
        }
        // Counts kept in step stay in order; anything else is a change
        // this set did not see, so it goes rather than mislead.
        self.anchors
            .is_sorted_by(|(a, a_key), (b, b_key)| a <= b && a_key >= b_key)
    }
}

/// A connection's anchors, kept with it between calls
/// ([`crate::connection::StoreConnection`]).
#[derive(Debug, Default)]
pub(crate) struct ListAnchors {
    stamp: Option<Stamp>,
    /// The newest `thread_list_changes` row the anchors have taken in.
    seen: i64,
    sets: Vec<AnchorSet>,
    uses: u64,
}

/// Where a page starts: `offset` rows on from the place of the sort key in
/// `clause` (the first row at or below it is at offset 0).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Seek {
    /// `" AND (…) <= (…)"`, to append to the page's `WHERE`.
    pub(crate) clause: String,
    /// The clause's two parameters.
    pub(crate) values: [Value; 2],
    pub(crate) offset: usize,
}

/// A walk along a list's order to the row an anchor goes at.
enum Walk<'a> {
    /// `rows` rows down from `key`'s place (the first row at or below it
    /// is 0), or from the top.
    Down {
        key: Option<&'a SortKey>,
        rows: usize,
    },
    /// `rows` rows up from `key`'s place: the row just above it is 1.
    Up { key: &'a SortKey, rows: usize },
}

impl Walk<'_> {
    /// The sort key of the row the walk ends on, if the list has it.
    /// `source` is the page's `FROM` clause (`threads_source`), so the walk
    /// reads the index the page does.
    fn find(
        &self,
        conn: &Connection,
        source: &str,
        selection_filter: &str,
        selection_values: &[Value],
    ) -> Result<Option<SortKey>> {
        let first = selection_values.len() + 1;
        let mut values = selection_values.to_vec();
        let (clause, order, offset) = match self {
            Walk::Down { key: None, rows } => (String::new(), "DESC", *rows),
            Walk::Down {
                key: Some(key),
                rows,
            } => {
                let (clause, key) = seek_clause(key, first);
                values.extend(key);
                (clause, "DESC", *rows)
            }
            Walk::Up { key, rows } => {
                values.extend([key.latest_message_at.clone().into(), key.id.into()]);
                (
                    format!(
                        " AND (threads.latest_message_at, threads.id) > (?{first}, ?{})",
                        first + 1
                    ),
                    "ASC",
                    rows.saturating_sub(1),
                )
            }
        };
        values.push((offset as i64).into());
        let sql = format!(
            r#"
            SELECT threads.latest_message_at, threads.id
            FROM {source}
            WHERE {selection_filter}{clause}
            ORDER BY threads.latest_message_at {order}, threads.id {order}
            LIMIT 1 OFFSET ?{}
            "#,
            values.len()
        );
        conn.prepare_cached(&sql)?
            .query_row(rusqlite::params_from_iter(values), |row| {
                Ok(SortKey {
                    latest_message_at: row.get(0)?,
                    id: row.get(1)?,
                })
            })
            .optional()
            .context("failed to find a list anchor")
    }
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
    /// first read, that then reads the page, so the stamp, the changes,
    /// the anchors and the page see one snapshot of the database.
    pub(crate) fn seek(
        &mut self,
        conn: &Connection,
        selection: &MailboxSelection,
        filter: ThreadFilter,
        selection_filter: &str,
        selection_values: &[Value],
        start: usize,
    ) -> Result<Option<Seek>> {
        if start < STRIDE {
            return Ok(None);
        }
        let stamp = Stamp::read(conn)?;
        if self.stamp != Some(stamp) {
            self.catch_up(conn)?;
            self.stamp = Some(stamp);
        }
        let set = self.set(conn, selection, filter)?;
        let first = selection_values.len() + 1;
        let mut nearest = set.at_or_before(start).cloned();
        let near = nearest
            .as_ref()
            .is_some_and(|(row, _)| start - row < STRIDE);
        // The anchor a walk finds: the row at the last multiple of STRIDE.
        let wanted = start / STRIDE * STRIDE;
        let beyond_end = set.end.is_some_and(|end| wanted >= end);
        if !near && !beyond_end {
            // Walk to row `wanted` from the nearest anchor above it (or the
            // top), or back up from the nearest anchor below it when that
            // is closer: after new mail arrives above a page, the anchor
            // that was at its row is a few rows further down.
            let from = nearest.as_ref().map_or(0, |(row, _)| *row);
            let below = set
                .anchors
                .get(set.anchors.partition_point(|(row, _)| *row <= start))
                .filter(|(row, _)| row - wanted < wanted - from)
                .cloned();
            let walk = match &below {
                Some((row, key)) => Walk::Up {
                    key,
                    rows: row - wanted,
                },
                None => Walk::Down {
                    key: nearest.as_ref().map(|(_, key)| key),
                    rows: wanted - from,
                },
            };
            let source = crate::threads_source(selection, filter);
            match walk.find(conn, source, selection_filter, selection_values)? {
                Some(key) => {
                    let index = set.anchors.partition_point(|(row, _)| *row < wanted);
                    set.anchors.insert(index, (wanted, key.clone()));
                    nearest = Some((wanted, key));
                }
                None if below.is_none() => {
                    set.end = Some(set.end.map_or(wanted, |end| end.min(wanted)));
                }
                // An anchor below with no row above it: the anchors are
                // wrong, so they go, and the page walks from the top.
                None => {
                    set.anchors.clear();
                    nearest = None;
                }
            }
        }
        Ok(nearest.map(|(row, key)| {
            let (clause, values) = seek_clause(&key, first);
            Seek {
                clause,
                values,
                offset: start - row,
            }
        }))
    }

    /// Brings the anchors up to the snapshot `conn` reads: moves them by
    /// the changes since they were last brought up to date, or drops the
    /// sets that cannot be moved (all of them, when there are too many
    /// changes or they have been pruned).
    fn catch_up(&mut self, conn: &Connection) -> Result<()> {
        let (oldest, newest): (Option<i64>, Option<i64>) = conn
            // Apart, so each is one look at an end of the table (together
            // they would read all of it).
            .prepare_cached(
                "SELECT (SELECT MIN(seq) FROM thread_list_changes), \
                 (SELECT MAX(seq) FROM thread_list_changes)",
            )?
            .query_row([], |row| Ok((row.get(0)?, row.get(1)?)))
            .context("failed to read the thread list's changes")?;
        let newest = newest.unwrap_or(0);
        let seen = std::mem::replace(&mut self.seen, newest);
        if self.sets.is_empty() || newest == seen {
            // Nothing a thread list shows has changed (or nothing to move);
            // Flagged and Reminders also depend on other tables.
            self.sets.retain(|set| set.members.is_some());
            return Ok(());
        }
        let pruned = oldest.is_some_and(|oldest| oldest > seen + 1);
        if newest < seen || pruned || newest - seen > MAX_CHANGES {
            self.sets.clear();
            return Ok(());
        }
        let changes = read_changes(conn, seen, newest)?;
        if changes.len() as i64 != newest - seen {
            // A change missing from the middle: not one to guess about.
            self.sets.clear();
            return Ok(());
        }
        self.sets.retain_mut(|set| set.apply(&changes));
        Ok(())
    }

    /// The anchor set of `selection` under `filter`, made if need be.
    fn set(
        &mut self,
        conn: &Connection,
        selection: &MailboxSelection,
        filter: ThreadFilter,
    ) -> Result<&mut AnchorSet> {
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
                    members: members(conn, selection, filter)?,
                    anchors: Vec::new(),
                    end: None,
                    last_used: uses,
                });
                self.sets.len() - 1
            }
        };
        let set = &mut self.sets[index];
        set.last_used = uses;
        Ok(set)
    }

    /// How many anchors this connection holds, over all its sets.
    #[cfg(test)]
    pub(crate) fn anchor_count(&self) -> usize {
        self.sets.iter().map(|set| set.anchors.len()).sum()
    }

    /// How many anchors this connection holds outside `selection`'s sets.
    #[cfg(test)]
    pub(crate) fn anchor_count_without(&self, selection: &MailboxSelection) -> usize {
        self.sets
            .iter()
            .filter(|set| set.selection != *selection)
            .map(|set| set.anchors.len())
            .sum()
    }

    /// Drops every anchor, for the benchmarks' first deep read.
    pub(crate) fn clear(&mut self) {
        self.sets.clear();
        self.stamp = None;
    }
}
