//! Address history for recipient autocomplete.
//!
//! Compose suggests addresses the user has corresponded with, ranked by
//! frecency: how often and how recently. The history is built only from
//! local state and never leaves the device.
//!
//! Each `address_history` row is one address of one account, with two
//! groups of counts:
//!
//! - **Mirror counts** follow the mirrored mail. A message whose sender is
//!   one of the account's identities counts as *sent* to each of its
//!   recipients; any other message counts as *received* from its sender.
//!   Junk is skipped, so spam senders are never suggested. The counts are
//!   always what [`rebuild_account_address_history`] would work out from
//!   the mirror as it stands, which is how a moved or re-synced message,
//!   back under a new remote id, never counts twice: nothing is counted
//!   for a message, only for the rows the mirror holds.
//!
//!   That rebuild reads all of the account's mail, so writes do not run
//!   it: each one hands the message rows it added to what the history
//!   counts, and those it took away, to [`apply_mirror_changes`] (a sync's
//!   write) or [`follow_local_changes`] (the user's change), which adjust
//!   only the addresses of those rows, so the cost follows the change and
//!   not the mirror (#478, #629). Counts are sums, so they move by what
//!   was added and taken away. The last use and the display name are
//!   maxima, which taking a row away can lower, so `address_history_times`
//!   ([`ADDRESS_HISTORY_TIMES_SCHEMA`]) keeps how many of each address's
//!   uses there are at each time and under each name, and each touched
//!   address reads its newest use and newest name back from it through
//!   its primary key.
//!
//!   What takes rows away: a conversation deleted here for good, moved
//!   into junk (and moving one out adds its rows), a sync that removes
//!   mail or a mailbox, and a conversation a sync rewrites with fewer or
//!   other rows. A move between two mailboxes that both count, such as an
//!   Archive, changes nothing the history counts (#624).
//!
//!   What still rebuilds is a change to the account's own addresses,
//!   which decide what counts as sent (triggers, see
//!   [`ADDRESS_HISTORY_INCREMENTAL_SCHEMA`]): it marks the account's
//!   history stale, and the next sync that changes mail rebuilds it. So
//!   does a write that would take away a use the history never counted,
//!   which can only mean the history had drifted from the mirror.
//! - **Outbox counts** go up by one for every recipient of each message
//!   delivered from this device ([`record_outbox_recipients`]), so a
//!   recipient is suggested at once, before the sent copy syncs back.
//!   The name a recipient was given there competes with the mirror's
//!   newest name, the newer shown ([`shown_name`]), as the copy's would
//!   if it were counted (#709).
//!   That copy is the same message, so the mirror counts leave it out: a
//!   mirrored message with the Message-ID of a draft this device is
//!   sending or has sent ([`SENT_FROM_HERE`]) counts nothing (#205). A
//!   draft that stops sending without being sent adds its copies that
//!   synced back to the mirror counts, and its retry takes them away
//!   again ([`DraftSend`]).
//!
//! [`LocalStore::address_suggestions`] ranks matching addresses across
//! every account with Firefox-style frecency: sent mail weighs more than
//! received mail, and the weight decays in steps with the age of the last
//! use. The account's own addresses are never suggested.

use std::collections::{HashMap, HashSet};

use anyhow::{Context as _, Result};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use zmail_core::{
    AddressSuggestion, MessageSnapshot,
    participants::{Participant, parse_address_list},
    time::{Stamp, parse_timestamp},
};

use crate::LocalStore;

/// Creates the history and asks [`LocalStore::open`] to build it from the
/// mail already mirrored.
pub(crate) const ADDRESS_HISTORY_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS address_history (
    account_id INTEGER NOT NULL,
    address TEXT NOT NULL,
    display_name TEXT NOT NULL DEFAULT '',
    sent_count INTEGER NOT NULL DEFAULT 0,
    received_count INTEGER NOT NULL DEFAULT 0,
    mirror_last_used_at TEXT,
    outbox_sent_count INTEGER NOT NULL DEFAULT 0,
    outbox_last_used_at TEXT,
    PRIMARY KEY (account_id, address),
    FOREIGN KEY(account_id) REFERENCES accounts(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_address_history_address ON address_history(address);

INSERT OR REPLACE INTO app_settings(key, value) VALUES ('address_history_rebuild', 'pending');
"#;

/// `app_settings` key set while the history still has to be built from
/// the existing mirror.
const REBUILD_PENDING_KEY: &str = "address_history_rebuild";

/// Lets partial writes add to the history instead of rebuilding it (#478).
///
/// `mirror_named_at` is when the mail that gave `display_name` was
/// received. An `address_history_stale:<account id>` row in `app_settings`
/// marks a history that no longer matches the mirror, for the next sync
/// that changes mail to rebuild: the triggers set it when the account's
/// own addresses change (they decide what counts as sent). They also set
/// it when a conversation was deleted or moved, until
/// [`ADDRESS_HISTORY_TIMES_SCHEMA`] dropped those two (#629).
/// Every existing account starts stale, so its first such sync fills in
/// `mirror_named_at`. The mark goes with the account.
pub(crate) const ADDRESS_HISTORY_INCREMENTAL_SCHEMA: &str = r#"
ALTER TABLE address_history ADD COLUMN mirror_named_at TEXT;

INSERT OR REPLACE INTO app_settings(key, value)
SELECT 'address_history_stale:' || id, '1' FROM accounts;

CREATE TRIGGER IF NOT EXISTS address_history_stale_thread_delete AFTER DELETE ON threads
BEGIN
    INSERT OR REPLACE INTO app_settings(key, value)
    SELECT 'address_history_stale:' || account_id, '1' FROM mailboxes WHERE id = old.mailbox_id;
END;
CREATE TRIGGER IF NOT EXISTS address_history_stale_thread_move
AFTER UPDATE OF mailbox_id ON threads
BEGIN
    INSERT OR REPLACE INTO app_settings(key, value)
    SELECT 'address_history_stale:' || account_id, '1' FROM mailboxes WHERE id = new.mailbox_id;
END;
CREATE TRIGGER IF NOT EXISTS address_history_stale_identity_insert AFTER INSERT ON identities
BEGIN
    INSERT OR REPLACE INTO app_settings(key, value)
    VALUES ('address_history_stale:' || new.account_id, '1');
END;
CREATE TRIGGER IF NOT EXISTS address_history_stale_identity_update
AFTER UPDATE OF email_address ON identities
BEGIN
    INSERT OR REPLACE INTO app_settings(key, value)
    VALUES ('address_history_stale:' || new.account_id, '1');
END;
CREATE TRIGGER IF NOT EXISTS address_history_stale_identity_delete AFTER DELETE ON identities
BEGIN
    INSERT OR REPLACE INTO app_settings(key, value)
    SELECT 'address_history_stale:' || id, '1' FROM accounts WHERE id = old.account_id;
END;
CREATE TRIGGER IF NOT EXISTS address_history_stale_account_delete AFTER DELETE ON accounts
BEGIN
    DELETE FROM app_settings WHERE key = 'address_history_stale:' || old.id;
END;
"#;

/// Marks the history stale on a conversation's move only when the move
/// changes what it counts: into or out of junk, which the history skips
/// as [`rebuild_account_address_history`] does (#624).
///
/// The trigger [`ADDRESS_HISTORY_INCREMENTAL_SCHEMA`] made marked it on
/// every move, so an Archive, a Delete into the Trash or the undo of
/// either made the next sync write rebuild the history from the whole
/// mirror: 0.8 s at 100,000 conversations and 5.8 s at a million, all of
/// it holding the store's write lock. Between two mailboxes that both
/// count, the move leaves every message row the history counts as it
/// was, so the rebuild would give the same history.
/// [`ADDRESS_HISTORY_TIMES_SCHEMA`] drops this trigger too.
pub(crate) const ADDRESS_HISTORY_JUNK_MOVES_SCHEMA: &str = r#"
DROP TRIGGER IF EXISTS address_history_stale_thread_move;
CREATE TRIGGER address_history_stale_thread_move
AFTER UPDATE OF mailbox_id ON threads
WHEN (SELECT lower(COALESCE(role, '')) IN ('junk', 'spam') FROM mailboxes WHERE id = old.mailbox_id)
    IS NOT (SELECT lower(COALESCE(role, '')) IN ('junk', 'spam') FROM mailboxes WHERE id = new.mailbox_id)
BEGIN
    INSERT OR REPLACE INTO app_settings(key, value)
    SELECT 'address_history_stale:' || account_id, '1' FROM mailboxes WHERE id = new.mailbox_id;
END;
"#;

/// Lets a write that takes mail away adjust the history instead of
/// rebuilding it (#629).
///
/// Each row is how many of an address's counted uses (one per message row,
/// as the mirror counts are) were at `used_at` under `name`: the time as
/// the history writes it, to the second in UTC, or empty when the
/// message's time does not parse; the display name the use gave, trimmed,
/// or empty, with `named` set when it is not, so an address's newest use
/// and newest name are each one step down its primary key. Taking a use
/// away takes one from its row.
///
/// The two triggers that marked the history stale when a conversation was
/// deleted or moved into or out of junk go: those writes now adjust it
/// themselves. Every account starts stale, so its next sync that changes
/// mail rebuilds the history and fills this table in.
pub(crate) const ADDRESS_HISTORY_TIMES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS address_history_times (
    account_id INTEGER NOT NULL,
    address TEXT NOT NULL,
    named INTEGER NOT NULL,
    used_at TEXT NOT NULL,
    name TEXT NOT NULL,
    uses INTEGER NOT NULL,
    PRIMARY KEY (account_id, address, named, used_at, name),
    FOREIGN KEY(account_id) REFERENCES accounts(id) ON DELETE CASCADE
) WITHOUT ROWID;

DROP TRIGGER IF EXISTS address_history_stale_thread_delete;
DROP TRIGGER IF EXISTS address_history_stale_thread_move;

INSERT OR REPLACE INTO app_settings(key, value)
SELECT 'address_history_stale:' || id, '1' FROM accounts;
"#;

/// Lets a send that stops without being sent, and its retry, adjust the
/// history instead of rebuilding it (#629).
///
/// A mirrored message with the Message-ID of a draft this device is
/// sending counts nothing ([`SENT_FROM_HERE`]); once the draft stops
/// without being sent it counts again, and a retry stops it counting.
/// Finding those copies by their Message-ID would read every message of
/// the account (`message_id_header` has no index, and one would cost
/// every message a sync writes), so `draft_copies` keeps them as they are
/// written: each message row whose Message-ID is that of a draft not yet
/// sent, found through a new index on `drafts`, which syncs never write.
/// A row goes with its message or its draft, and a draft's rows go once
/// it is sent, when its copies never count again.
///
/// `copies_tracked` is unset for a draft that already had a Message-ID
/// and was not sent when this table was made, since its copies were not
/// kept: its send stopping, or a retry, still marks the history stale.
pub(crate) const ADDRESS_HISTORY_DRAFT_COPIES_SCHEMA: &str = r#"
ALTER TABLE drafts ADD COLUMN copies_tracked INTEGER NOT NULL DEFAULT 1;
UPDATE drafts SET copies_tracked = 0
WHERE message_id_header IS NOT NULL AND state <> 'sent';

CREATE INDEX IF NOT EXISTS idx_drafts_message_id ON drafts(message_id_header);

CREATE TABLE IF NOT EXISTS draft_copies (
    message_id INTEGER NOT NULL,
    draft_id INTEGER NOT NULL,
    PRIMARY KEY (message_id, draft_id),
    FOREIGN KEY(message_id) REFERENCES messages(id) ON DELETE CASCADE,
    FOREIGN KEY(draft_id) REFERENCES drafts(id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_draft_copies_draft ON draft_copies(draft_id);

CREATE TRIGGER IF NOT EXISTS draft_copies_message_insert AFTER INSERT ON messages
WHEN new.message_id_header IS NOT NULL
BEGIN
    INSERT OR IGNORE INTO draft_copies(message_id, draft_id)
    SELECT new.id, id FROM drafts
    WHERE message_id_header = new.message_id_header AND state <> 'sent';
END;
CREATE TRIGGER IF NOT EXISTS draft_copies_message_update
AFTER UPDATE OF message_id_header ON messages
WHEN old.message_id_header IS NOT new.message_id_header
BEGIN
    DELETE FROM draft_copies WHERE message_id = old.id;
    INSERT OR IGNORE INTO draft_copies(message_id, draft_id)
    SELECT new.id, id FROM drafts
    WHERE message_id_header = new.message_id_header AND state <> 'sent';
END;
CREATE TRIGGER IF NOT EXISTS draft_copies_draft_sent AFTER UPDATE OF state ON drafts
WHEN new.state = 'sent'
BEGIN
    DELETE FROM draft_copies WHERE draft_id = new.id;
END;
"#;

/// The part of [`ADDRESS_HISTORY_OUTBOX_NAMES_SCHEMA`] that works out the
/// new columns for the rows already there, so a test can run it on rows
/// made as they were before.
macro_rules! outbox_names_backfill {
    () => {
        r#"
UPDATE address_history
SET outbox_display_name = display_name, outbox_named_at = outbox_last_used_at
WHERE outbox_sent_count > 0 AND display_name <> ''
  AND NOT EXISTS (
      SELECT 1 FROM app_settings
      WHERE key = 'address_history_stale:' || address_history.account_id)
  AND display_name IS NOT (
      SELECT name FROM address_history_times AS times
      WHERE times.account_id = address_history.account_id
        AND times.address = address_history.address AND times.named = 1
      ORDER BY times.used_at DESC, times.name DESC LIMIT 1);

UPDATE address_history
SET display_name = (
    SELECT name FROM address_history_times AS times
    WHERE times.account_id = address_history.account_id
      AND times.address = address_history.address AND times.named = 1
    ORDER BY times.used_at DESC, times.name DESC LIMIT 1)
WHERE outbox_display_name <> ''
  AND (SELECT used_at, name FROM address_history_times AS times
       WHERE times.account_id = address_history.account_id
         AND times.address = address_history.address AND times.named = 1
       ORDER BY times.used_at DESC, times.name DESC LIMIT 1)
      > (COALESCE(outbox_named_at, ''), outbox_display_name);
"#
    };
}

/// Keeps the display name the outbox gives an address apart from the
/// mirror's, so the name shown is the newest of the two and a rebuild
/// gives the same one (#709).
///
/// The outbox counts a send from this device in place of its Sent copy,
/// which the mirror counts leave out (#205), so the name the user gave a
/// recipient there is a use like any other: the newest named use wins,
/// whether it is a message in the mirror or a send from the outbox
/// ([`shown_name`]). `outbox_display_name` is the name of the newest send
/// that gave one, and `outbox_named_at` when it was made. Before, the
/// outbox wrote its name over `display_name`, where it stayed until the
/// address was next touched, and a rebuild put the mirror's back.
///
/// A row of an account whose history matches its mirror, written to from
/// the outbox, whose name is not the mirror's newest one, had it from the
/// outbox: it is kept as the outbox's, as of the last send. Rows of a
/// stale account are left for its next rebuild, which reads the mirror
/// again. Only rows sent to from this device are read.
pub(crate) const ADDRESS_HISTORY_OUTBOX_NAMES_SCHEMA: &str = concat!(
    r#"
ALTER TABLE address_history ADD COLUMN outbox_display_name TEXT NOT NULL DEFAULT '';
ALTER TABLE address_history ADD COLUMN outbox_named_at TEXT;
"#,
    outbox_names_backfill!()
);

#[cfg(test)]
const OUTBOX_NAMES_BACKFILL: &str = outbox_names_backfill!();

/// The `app_settings` key that marks an account's history stale.
fn stale_key(account_id: i64) -> String {
    format!("address_history_stale:{account_id}")
}

/// Marks an account's history stale: the next sync that changes mail
/// rebuilds it.
pub(crate) fn mark_stale(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO app_settings(key, value) VALUES (?1, '1')",
        params![stale_key(account_id)],
    )
    .context("failed to mark the address history stale")?;
    Ok(())
}

/// The Message-IDs of account `?1`'s messages sent, or being sent, from
/// this device. The outbox counts their recipients, so their copies in
/// the mirror do not.
const SENT_FROM_HERE: &str = r#"
    SELECT message_id_header FROM drafts
    WHERE account_id = ?1 AND state IN ('sending', 'sent') AND message_id_header IS NOT NULL
"#;

/// Whether Message-ID `?2` is one of account `?1`'s messages sent, or
/// being sent, from this device ([`SENT_FROM_HERE`]). [`adjust`] asks it
/// for every message row a write adds or takes away, so it looks the
/// Message-ID up in `idx_drafts_message_id` (#709): one index step
/// however many drafts the account has sent, where reading the
/// account's drafts would cost every sync write more with each message
/// sent from this device.
const SENT_FROM_HERE_PROBE: &str = r#"
    SELECT EXISTS(
        SELECT 1 FROM drafts
        WHERE message_id_header = ?2 AND account_id = ?1 AND state IN ('sending', 'sent')
    )
"#;

/// Whether the account's history may no longer match its mirror.
fn is_stale(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM app_settings WHERE key = ?1)")?
        .query_row(params![stale_key(account_id)], |row| row.get(0))?)
}

/// Weight of one message sent to an address.
const SENT_WEIGHT: f64 = 4.0;
/// Weight of one message received from an address.
const RECEIVED_WEIGHT: f64 = 1.0;

/// How much a use counts, by the age of the last use (Firefox's frecency
/// buckets).
fn recency_weight(age_days: i64) -> f64 {
    match age_days {
        ..=4 => 100.0,
        5..=14 => 70.0,
        15..=31 => 50.0,
        32..=90 => 30.0,
        _ => 10.0,
    }
}

/// What one address has accumulated, while rebuilding or across accounts.
#[derive(Default)]
struct Tally {
    display_name: String,
    /// The timestamp `display_name` came from, so the newest name wins.
    named_at: Option<Stamp>,
    sent: i64,
    received: i64,
    last_used_at: Option<Stamp>,
}

impl Tally {
    fn add(&mut self, name: Option<&str>, at: Option<Stamp>, sent: i64, received: i64) {
        self.sent += sent;
        self.received += received;
        self.last_used_at = self.last_used_at.max(at);
        // The newest name wins, and of two equally new the greater one, so
        // the result never depends on the order the uses come in.
        if let Some(name) = name.map(str::trim).filter(|name| !name.is_empty())
            && (self.display_name.is_empty()
                || (at, name) > (self.named_at, self.display_name.as_str()))
        {
            self.display_name = name.to_owned();
            self.named_at = at;
        }
    }
}

/// The lowercased addresses of an account's identities.
fn own_addresses(conn: &Connection, account_id: Option<i64>) -> Result<Vec<String>> {
    let mut statement = conn.prepare(
        "SELECT lower(trim(email_address)) FROM identities WHERE ?1 IS NULL OR account_id = ?1",
    )?;
    let rows = statement.query_map(params![account_id], |row| row.get::<_, String>(0))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("failed to load the identity addresses")
}

/// The first and last second of the years 0000 to 9999.
const FOUR_DIGIT_YEARS: std::ops::RangeInclusive<i64> = -62_167_219_200..=253_402_300_799;

/// A message's `received_at` as the history counts it: to the second, as
/// it is written back ([`format_utc`]), so two uses in the same second
/// are equally new however their times were written. A time outside the
/// years 0000 to 9999 counts as none: written back, it would not sort
/// with the others as text, which is how `address_history_times` finds
/// an address's newest use.
fn parse_utc(value: &str) -> Option<Stamp> {
    parse_timestamp(value)
        .filter(|at| FOUR_DIGIT_YEARS.contains(&at.seconds()))
        .map(Stamp::whole_second)
}

fn format_utc(at: Option<Stamp>) -> Option<String> {
    at.map(Stamp::format_utc)
}

/// One counted use of an address by a message: the address, the display
/// name it was given there (trimmed, or empty), and whether it was sent
/// to (otherwise received from).
struct Use {
    address: String,
    name: String,
    sent: bool,
}

/// The uses one message with these address headers makes: sent to each
/// recipient when the sender is one of the account's own addresses,
/// otherwise received from the sender. Participants without an address,
/// and the account's own, are left out.
fn uses_of(own: &[String], sender: &str, recipients: &str) -> Vec<Use> {
    let senders = parse_address_list(sender);
    let is_outgoing = senders
        .iter()
        .any(|participant| own.contains(&participant.key()));
    let (participants, sent) = if is_outgoing {
        (parse_address_list(recipients), true)
    } else {
        (senders, false)
    };
    participants
        .iter()
        .filter_map(|participant| use_of(own, participant, sent))
        .collect()
}

fn use_of(own: &[String], participant: &Participant, sent: bool) -> Option<Use> {
    let address = participant.email.as_deref()?.trim().to_ascii_lowercase();
    if !address.contains('@') || own.contains(&address) {
        return None;
    }
    let name = participant
        .name
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    Some(Use {
        address,
        name,
        sent,
    })
}

/// A use counted in the rebuild's per-time counts: the address's and the
/// name's numbers ([`Interner`]) and the time.
type TimedUse = (u32, u32, Option<Stamp>);

/// The last pair of address headers the rebuild parsed, with their uses
/// and the numbers of their addresses and names.
struct ParsedHeaders {
    sender: String,
    recipients: String,
    uses: Vec<(Use, u32, u32)>,
}

/// Gives each distinct string a small number, so the rebuild's per-time
/// counts hold numbers rather than copies of addresses and names.
#[derive(Default)]
struct Interner {
    ids: HashMap<String, u32>,
    values: Vec<String>,
}

impl Interner {
    fn id(&mut self, value: &str) -> u32 {
        if let Some(id) = self.ids.get(value) {
            return *id;
        }
        let id = self.values.len() as u32;
        self.values.push(value.to_owned());
        self.ids.insert(value.to_owned(), id);
        id
    }

    /// Each id's place when the values are sorted.
    fn ranks(&self) -> Vec<u32> {
        let mut order: Vec<u32> = (0..self.values.len() as u32).collect();
        order.sort_unstable_by(|left, right| {
            self.values[*left as usize].cmp(&self.values[*right as usize])
        });
        let mut ranks = vec![0; order.len()];
        for (rank, id) in order.into_iter().enumerate() {
            ranks[id as usize] = rank as u32;
        }
        ranks
    }
}

/// Rebuilds an account's mirror counts, and its `address_history_times`,
/// from its mirrored mail.
///
/// Messages are grouped by their address headers and time in SQL, which
/// hands them over sorted by their headers, so each distinct pair of
/// headers is parsed once, not every message.
pub(crate) fn rebuild_account_address_history(
    transaction: &Transaction<'_>,
    account_id: i64,
) -> Result<()> {
    let own = own_addresses(transaction, Some(account_id))?;
    let mut addresses = Interner::default();
    let mut names = Interner::default();
    // Each address's tally, by its number.
    let mut tallies: Vec<Tally> = Vec::new();
    let mut times: HashMap<TimedUse, i64> = HashMap::new();
    {
        let mut statement = transaction.prepare(&format!(
            r#"
            SELECT messages.sender, messages.recipients, messages.received_at, COUNT(*)
            FROM messages
            JOIN threads ON threads.id = messages.thread_id
            JOIN mailboxes ON mailboxes.id = threads.mailbox_id
            WHERE mailboxes.account_id = ?1
              AND lower(COALESCE(mailboxes.role, '')) NOT IN ('junk', 'spam')
              AND (messages.message_id_header IS NULL
                   OR messages.message_id_header NOT IN ({SENT_FROM_HERE}))
            GROUP BY messages.sender, messages.recipients, messages.received_at
            "#
        ))?;
        let mut rows = statement.query(params![account_id])?;
        let mut last: Option<ParsedHeaders> = None;
        while let Some(row) = rows.next()? {
            let sender = row.get_ref(0)?.as_str()?;
            let recipients = row.get_ref(1)?.as_str()?;
            let count: i64 = row.get(3)?;
            if last
                .as_ref()
                .is_none_or(|last| last.sender != sender || last.recipients != recipients)
            {
                let uses = uses_of(&own, sender, recipients)
                    .into_iter()
                    .map(|found| {
                        let address = addresses.id(&found.address);
                        let name = names.id(&found.name);
                        (found, address, name)
                    })
                    .collect();
                tallies.resize_with(addresses.values.len(), Tally::default);
                last = Some(ParsedHeaders {
                    sender: sender.to_owned(),
                    recipients: recipients.to_owned(),
                    uses,
                });
            }
            let at = row.get_ref(2)?.as_str().ok().and_then(parse_utc);
            let Some(last) = &last else {
                continue;
            };
            for (found, address, name) in &last.uses {
                let (sent, received) = if found.sent { (count, 0) } else { (0, count) };
                tallies[*address as usize].add(Some(&found.name), at, sent, received);
                *times.entry((*address, *name, at)).or_default() += count;
            }
        }
    }

    transaction.execute(
        r#"
        UPDATE address_history
        SET sent_count = 0, received_count = 0, mirror_last_used_at = NULL, mirror_named_at = NULL,
            -- An address the mirror no longer names shows the outbox's
            -- name, as `adjust` leaves it (#709).
            display_name = CASE WHEN outbox_display_name = ''
                THEN display_name ELSE outbox_display_name END
        WHERE account_id = ?1
        "#,
        params![account_id],
    )?;
    {
        let mut upsert = transaction.prepare(UPSERT_MIRROR_COUNTS)?;
        for (address, tally) in addresses.values.iter().zip(&tallies) {
            upsert.execute(params![
                account_id,
                address,
                tally.display_name,
                tally.sent,
                tally.received,
                format_utc(tally.last_used_at),
                format_utc(tally.named_at),
            ])?;
        }
    }
    transaction.execute(
        r#"
        DELETE FROM address_history
        WHERE account_id = ?1 AND sent_count = 0 AND received_count = 0 AND outbox_sent_count = 0
        "#,
        params![account_id],
    )?;

    write_time_counts(transaction, account_id, &addresses, &names, times)?;
    transaction.execute(
        "DELETE FROM app_settings WHERE key = ?1",
        params![stale_key(account_id)],
    )?;
    #[cfg(test)]
    REBUILDS.with(|rebuilds| rebuilds.set(rebuilds.get() + 1));
    Ok(())
}

/// One row of `address_history_times` as the rebuild works it out: the
/// address's and the name's places in sorted order, whether there is a
/// name, the time as written, and the number of uses.
struct TimeRow {
    address: u32,
    address_rank: u32,
    name: u32,
    name_rank: u32,
    named: bool,
    used_at: String,
    uses: i64,
}

/// A [`TimeRow`]'s key in `address_history_times`.
fn time_key<'a>(
    addresses: &'a Interner,
    names: &'a Interner,
    row: &'a TimeRow,
) -> (&'a str, bool, &'a str, &'a str) {
    (
        addresses.values[row.address as usize].as_str(),
        row.named,
        row.used_at.as_str(),
        names.values[row.name as usize].as_str(),
    )
}

/// Brings an account's `address_history_times` to the rebuild's `times`,
/// writing only the rows that differ: the stored rows are read in the
/// order of the table's key and compared with the new ones sorted the
/// same way. After a change to the account's own addresses most rows
/// stay as they were, so the rebuild reads the table rather than
/// rewriting all of it; the first rebuild after the upgrade that adds
/// the table writes every row, in key order.
fn write_time_counts(
    transaction: &Transaction<'_>,
    account_id: i64,
    addresses: &Interner,
    names: &Interner,
    times: HashMap<TimedUse, i64>,
) -> Result<()> {
    let address_ranks = addresses.ranks();
    let name_ranks = names.ranks();
    let mut rows: Vec<TimeRow> = times
        .into_iter()
        .map(|((address, name, at), uses)| TimeRow {
            address,
            address_rank: address_ranks[address as usize],
            name,
            name_rank: name_ranks[name as usize],
            named: !names.values[name as usize].is_empty(),
            used_at: format_utc(at).unwrap_or_default(),
            uses,
        })
        .collect();
    // Strings sort here as SQLite's BINARY collation sorts them, byte by
    // byte, and the ranks follow the strings, so this is the key's order.
    rows.sort_unstable_by(|left, right| {
        (left.address_rank, left.named, &left.used_at, left.name_rank).cmp(&(
            right.address_rank,
            right.named,
            &right.used_at,
            right.name_rank,
        ))
    });

    // The rows to insert or update (by their place in `rows`), and the
    // stored keys to delete.
    let mut write: Vec<usize> = Vec::new();
    let mut delete: Vec<(String, bool, String, String)> = Vec::new();
    {
        let mut statement = transaction.prepare(
            r#"
            SELECT address, named, used_at, name, uses FROM address_history_times
            WHERE account_id = ?1
            ORDER BY address, named, used_at, name
            "#,
        )?;
        let mut stored = statement.query(params![account_id])?;
        let mut next = 0;
        while let Some(row) = stored.next()? {
            let old = (
                row.get_ref(0)?.as_str()?,
                row.get::<_, bool>(1)?,
                row.get_ref(2)?.as_str()?,
                row.get_ref(3)?.as_str()?,
            );
            while next < rows.len() && time_key(addresses, names, &rows[next]) < old {
                write.push(next);
                next += 1;
            }
            if next < rows.len() && time_key(addresses, names, &rows[next]) == old {
                if rows[next].uses != row.get::<_, i64>(4)? {
                    write.push(next);
                }
                next += 1;
            } else {
                delete.push((old.0.to_owned(), old.1, old.2.to_owned(), old.3.to_owned()));
            }
        }
        write.extend(next..rows.len());
    }

    let mut drop_time = transaction.prepare(
        r#"
        DELETE FROM address_history_times
        WHERE account_id = ?1 AND address = ?2 AND named = ?3 AND used_at = ?4 AND name = ?5
        "#,
    )?;
    for (address, named, used_at, name) in &delete {
        drop_time.execute(params![account_id, address, named, used_at, name])?;
    }
    let mut set_time = transaction.prepare(
        r#"
        INSERT INTO address_history_times(account_id, address, named, used_at, name, uses)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ON CONFLICT(account_id, address, named, used_at, name)
            DO UPDATE SET uses = excluded.uses
        "#,
    )?;
    for index in write {
        let row = &rows[index];
        let (address, named, used_at, name) = time_key(addresses, names, row);
        set_time.execute(params![account_id, address, named, used_at, name, row.uses])?;
    }
    Ok(())
}

/// Writes an address's mirror counts, last use and newest name. The
/// name shown is the newer of the mirror's and the outbox's
/// ([`shown_name`], which this follows in SQL); with neither, the
/// display name stays as it was.
const UPSERT_MIRROR_COUNTS: &str = r#"
    INSERT INTO address_history(
        account_id, address, display_name, sent_count, received_count,
        mirror_last_used_at, mirror_named_at
    )
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
    ON CONFLICT(account_id, address) DO UPDATE SET
        display_name = CASE
            WHEN address_history.outbox_display_name <> ''
                AND (excluded.display_name = ''
                    OR (COALESCE(address_history.outbox_named_at, ''),
                        address_history.outbox_display_name)
                        > (COALESCE(excluded.mirror_named_at, ''), excluded.display_name))
                THEN address_history.outbox_display_name
            WHEN excluded.display_name <> '' THEN excluded.display_name
            ELSE address_history.display_name
        END,
        sent_count = excluded.sent_count,
        received_count = excluded.received_count,
        mirror_last_used_at = excluded.mirror_last_used_at,
        mirror_named_at = excluded.mirror_named_at
"#;

#[cfg(test)]
thread_local! {
    /// Rebuilds run on this thread, for tests that a write did or did not
    /// need one.
    pub(crate) static REBUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The time the outbox records a send at, in place of the clock's,
    /// for tests that need it among the mirror's times.
    pub(crate) static OUTBOX_NOW: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
    /// Makes every write that changes mail rebuild the history, and every
    /// partial write count its mailboxes again, as all of them did before
    /// #478 and #629, for tests that compare the two.
    pub(crate) static ALWAYS_REBUILD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// One message row the history counts: its address headers, when it was
/// received and its Message-ID, so the sent copy of a message from this
/// device is left out as the rebuild leaves it out.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct AddressUse {
    pub(crate) sender: String,
    pub(crate) recipients: String,
    pub(crate) received_at: String,
    pub(crate) message_id: Option<String>,
}

impl AddressUse {
    fn of(message: &MessageSnapshot) -> Self {
        Self {
            sender: message.sender.clone(),
            recipients: message.recipients.clone(),
            received_at: message.received_at.clone(),
            message_id: message
                .headers
                .message_id
                .clone()
                .filter(|id| !id.is_empty()),
        }
    }

    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            sender: row.get(0)?,
            recipients: row.get(1)?,
            received_at: row.get(2)?,
            message_id: row.get::<_, Option<String>>(3)?.filter(|id| !id.is_empty()),
        })
    }
}

/// What a write did to the mail the history counts: the message rows it
/// added and took away, or that only a rebuild can follow it.
#[derive(Debug, Default)]
pub(crate) struct MirrorChanges {
    added: Vec<AddressUse>,
    removed: Vec<AddressUse>,
    rebuild: bool,
}

impl MirrorChanges {
    /// The write changed mail in a way adding and taking away rows cannot
    /// express.
    pub(crate) fn needs_rebuild(&mut self) {
        self.rebuild = true;
    }

    /// The messages of a conversation new to a mailbox. Junk is not
    /// counted.
    pub(crate) fn added<'a>(
        &mut self,
        junk: bool,
        messages: impl IntoIterator<Item = &'a MessageSnapshot>,
    ) {
        if junk || self.rebuild {
            return;
        }
        self.added.extend(messages.into_iter().map(AddressUse::of));
    }

    /// Stored message rows the write took away, or moved into junk. Junk
    /// was not counted.
    pub(crate) fn removed(&mut self, junk: bool, rows: impl IntoIterator<Item = AddressUse>) {
        if junk || self.rebuild {
            return;
        }
        self.removed.extend(rows);
    }

    /// Stored message rows moved out of junk, which now count.
    pub(crate) fn restored(&mut self, rows: impl IntoIterator<Item = AddressUse>) {
        if self.rebuild {
            return;
        }
        self.added.extend(rows);
    }

    /// A stored conversation rewritten: `stored` are the rows it had and
    /// `messages` the rows it has now. Rows it kept change nothing; a row
    /// it lost is taken away, and a new one added.
    pub(crate) fn rewritten<'a>(
        &mut self,
        junk: bool,
        stored: Vec<AddressUse>,
        messages: impl IntoIterator<Item = &'a MessageSnapshot>,
    ) {
        if junk || self.rebuild {
            return;
        }
        let mut kept: HashMap<AddressUse, usize> = HashMap::new();
        for row in stored {
            *kept.entry(row).or_default() += 1;
        }
        for message in messages {
            let row = AddressUse::of(message);
            match kept.get_mut(&row) {
                Some(count) if *count > 0 => *count -= 1,
                _ => self.added.push(row),
            }
        }
        for (row, count) in kept {
            self.removed.extend(std::iter::repeat_n(row, count));
        }
    }
}

/// The address headers of a mailbox's stored conversation, for
/// [`MirrorChanges::rewritten`] and [`MirrorChanges::removed`].
pub(crate) fn stored_address_uses(conn: &Connection, thread_id: i64) -> Result<Vec<AddressUse>> {
    conn.prepare_cached(
        "SELECT sender, recipients, received_at, message_id_header FROM messages \
         WHERE thread_id = ?1",
    )?
    .query_map(params![thread_id], AddressUse::from_row)?
    .collect::<rusqlite::Result<Vec<_>>>()
    .context("failed to load a conversation's address headers")
}

/// The address headers of one stored message row, and whether its mailbox
/// is junk, which the history does not count.
pub(crate) fn stored_message_use(
    conn: &Connection,
    message_id: i64,
) -> Result<Option<(bool, AddressUse)>> {
    conn.prepare_cached(
        r#"
        SELECT messages.sender, messages.recipients, messages.received_at,
               messages.message_id_header,
               lower(COALESCE(mailboxes.role, '')) IN ('junk', 'spam')
        FROM messages
        JOIN threads ON threads.id = messages.thread_id
        JOIN mailboxes ON mailboxes.id = threads.mailbox_id
        WHERE messages.id = ?1
        "#,
    )?
    .query_row(params![message_id], |row| {
        Ok((row.get(4)?, AddressUse::from_row(row)?))
    })
    .optional()
    .context("failed to load a message's address headers")
}

/// Message row `message_id`'s Message-ID changing as its headers are
/// read again (a body fetched, or a JMAP account's headers read for mail
/// stored before Zmail kept them), read before the row is written so
/// [`MessageIdChange::after`] can follow it (#709). The history leaves
/// out a message sent from this device by its Message-ID
/// ([`SENT_FROM_HERE`]), so the change can put the row in or take it out.
pub(crate) struct MessageIdChange {
    account_id: i64,
    changes: MirrorChanges,
}

impl MessageIdChange {
    /// Reads message row `message_id` before its Message-ID becomes
    /// `now`. `None` when the Message-ID stays as it was, or the row is
    /// in junk, which the history does not count: nothing else is read.
    pub(crate) fn before(
        conn: &Connection,
        message_id: i64,
        now: Option<&str>,
    ) -> Result<Option<Self>> {
        let Some((account_id, junk, row)) = conn
            .prepare_cached(
                r#"
                SELECT messages.sender, messages.recipients, messages.received_at,
                       messages.message_id_header, mailboxes.account_id,
                       lower(COALESCE(mailboxes.role, '')) IN ('junk', 'spam')
                FROM messages
                JOIN threads ON threads.id = messages.thread_id
                JOIN mailboxes ON mailboxes.id = threads.mailbox_id
                WHERE messages.id = ?1
                "#,
            )?
            .query_row(params![message_id], |row| {
                Ok((
                    row.get::<_, i64>(4)?,
                    row.get::<_, bool>(5)?,
                    AddressUse::from_row(row)?,
                ))
            })
            .optional()
            .context("failed to load a message's address headers")?
        else {
            return Ok(None);
        };
        let now = now.filter(|id| !id.is_empty()).map(str::to_owned);
        if junk || row.message_id == now {
            return Ok(None);
        }
        // The row as it was is taken away and the row as it will be is
        // added; each counts unless its Message-ID is one sent from here.
        let mut changes = MirrorChanges::default();
        changes.restored([AddressUse {
            message_id: now,
            ..row.clone()
        }]);
        changes.removed(false, [row]);
        Ok(Some(Self {
            account_id,
            changes,
        }))
    }

    /// Follows the change once the row is written, through
    /// [`follow_local_changes`].
    pub(crate) fn after(self, transaction: &Transaction<'_>) -> Result<()> {
        follow_local_changes(transaction, self.account_id, self.changes)
    }
}

/// The address headers of every message row of a mailbox, for a write
/// that removes the mailbox.
pub(crate) fn mailbox_address_uses(conn: &Connection, mailbox_id: i64) -> Result<Vec<AddressUse>> {
    conn.prepare_cached(
        r#"
        SELECT messages.sender, messages.recipients, messages.received_at,
               messages.message_id_header
        FROM messages
        JOIN threads ON threads.id = messages.thread_id
        WHERE threads.mailbox_id = ?1
        "#,
    )?
    .query_map(params![mailbox_id], AddressUse::from_row)?
    .collect::<rusqlite::Result<Vec<_>>>()
    .context("failed to load a mailbox's address headers")
}

/// Whether the history skips the mail of a mailbox with this role.
pub(crate) fn is_junk_role(role: Option<&str>) -> bool {
    role.is_some_and(|role| role.eq_ignore_ascii_case("junk") || role.eq_ignore_ascii_case("spam"))
}

/// Brings an account's mirror counts up to date after a sync's write that
/// changed mail: adjusts the addresses of the rows it added and took away,
/// or rebuilds when the write asked for it, the history was already
/// stale, or the history turns out not to have counted a row taken away.
pub(crate) fn apply_mirror_changes(
    transaction: &Transaction<'_>,
    account_id: i64,
    changes: MirrorChanges,
) -> Result<()> {
    #[cfg(test)]
    let changes = MirrorChanges {
        rebuild: changes.rebuild || ALWAYS_REBUILD.with(std::cell::Cell::get),
        ..changes
    };
    if changes.rebuild
        || is_stale(transaction, account_id)?
        || !adjust(transaction, account_id, &changes)?
    {
        return rebuild_account_address_history(transaction, account_id);
    }
    Ok(())
}

/// Brings an account's mirror counts up to date after a change that is
/// not a sync's: the user's (a conversation deleted for good, moved into
/// or out of junk), which runs on the window's writer, the outbox's (a
/// send that stopped or started again, [`DraftSend`]), or a message's
/// Message-ID changing as its headers are read again
/// ([`MessageIdChange`]). It adjusts the
/// addresses of the rows the change added or took away, and never
/// rebuilds. A history already stale is left for the next sync that
/// changes mail to rebuild, and so is one that turns out not to have
/// counted a row taken away.
pub(crate) fn follow_local_changes(
    transaction: &Transaction<'_>,
    account_id: i64,
    changes: MirrorChanges,
) -> Result<()> {
    #[cfg(test)]
    if ALWAYS_REBUILD.with(std::cell::Cell::get) {
        return rebuild_account_address_history(transaction, account_id);
    }
    if changes.rebuild {
        return mark_stale(transaction, account_id);
    }
    if is_stale(transaction, account_id)? || adjust(transaction, account_id, &changes)? {
        return Ok(());
    }
    mark_stale(transaction, account_id)
}

/// A use's time and name, as `address_history_times` keys it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TimeKey {
    address: String,
    used_at: String,
    name: String,
}

/// An address's newest named use in the mirror: its time as written
/// (empty when it has none) and its name.
const NEWEST_NAMED: &str = r#"
    SELECT used_at, name FROM address_history_times
    WHERE account_id = ?1 AND address = ?2 AND named = 1
    ORDER BY used_at DESC, name DESC LIMIT 1
"#;

/// The name an address is shown under: of its newest named use in the
/// mirror and the outbox's newest name, each a time as written (empty
/// when there is none) and a name, the newer, and of two equally new the
/// greater, as [`Tally::add`] chooses among the mirror's uses. With
/// neither, `stored` stays. [`UPSERT_MIRROR_COUNTS`] follows the same
/// rule in SQL.
fn shown_name(stored: &str, mirror: (&str, &str), outbox: (&str, &str)) -> String {
    [mirror, outbox]
        .into_iter()
        .filter(|(_, name)| !name.is_empty())
        .max()
        .map_or(stored, |(_, name)| name)
        .to_owned()
}

/// Adjusts the history by the rows `changes` added and took away, and
/// returns whether it could: `false` when a row taken away was not
/// counted, so the history no longer matches the mirror (its rows may
/// then be half-adjusted, for the caller's rebuild to replace).
fn adjust(transaction: &Transaction<'_>, account_id: i64, changes: &MirrorChanges) -> Result<bool> {
    if changes.added.is_empty() && changes.removed.is_empty() {
        return Ok(true);
    }
    let own = own_addresses(transaction, Some(account_id))?;
    let mut sent_from_here = transaction.prepare_cached(SENT_FROM_HERE_PROBE)?;
    // Each address's change in sent and received counts, and each time
    // and name's change in uses.
    let mut counts: HashMap<String, (i64, i64)> = HashMap::new();
    let mut times: HashMap<TimeKey, i64> = HashMap::new();
    for (rows, sign) in [(&changes.added, 1), (&changes.removed, -1)] {
        for row in rows {
            if let Some(message_id) = &row.message_id
                && sent_from_here
                    .query_row(params![account_id, message_id], |found| found.get(0))?
            {
                continue;
            }
            let used_at = format_utc(parse_utc(&row.received_at)).unwrap_or_default();
            for found in uses_of(&own, &row.sender, &row.recipients) {
                let count = counts.entry(found.address.clone()).or_default();
                if found.sent {
                    count.0 += sign;
                } else {
                    count.1 += sign;
                }
                *times
                    .entry(TimeKey {
                        address: found.address,
                        used_at: used_at.clone(),
                        name: found.name,
                    })
                    .or_default() += sign;
            }
        }
    }

    // A message moved between two mailboxes that both count, such as a
    // label taken off and another put on, adds and takes away the same
    // uses: nothing is written for it.
    let mut touched: HashSet<&str> = HashSet::new();
    {
        let mut write_time = transaction.prepare_cached(
            r#"
            INSERT INTO address_history_times(account_id, address, named, used_at, name, uses)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(account_id, address, named, used_at, name)
                DO UPDATE SET uses = uses + excluded.uses
            RETURNING uses
            "#,
        )?;
        let mut drop_time = transaction.prepare_cached(
            r#"
            DELETE FROM address_history_times
            WHERE account_id = ?1 AND address = ?2 AND named = ?3 AND used_at = ?4 AND name = ?5
            "#,
        )?;
        // In the order of the table's key, so neighbouring rows are
        // written together.
        let mut ordered: Vec<(&TimeKey, &i64)> = times.iter().collect();
        ordered.sort_unstable_by(|(left, _), (right, _)| {
            (
                &left.address,
                !left.name.is_empty(),
                &left.used_at,
                &left.name,
            )
                .cmp(&(
                    &right.address,
                    !right.name.is_empty(),
                    &right.used_at,
                    &right.name,
                ))
        });
        for (key, change) in ordered {
            if *change == 0 {
                continue;
            }
            touched.insert(&key.address);
            let named = !key.name.is_empty();
            let uses: i64 = write_time.query_row(
                params![
                    account_id,
                    key.address,
                    named,
                    key.used_at,
                    key.name,
                    change
                ],
                |row| row.get(0),
            )?;
            if uses < 0 {
                return Ok(false);
            }
            if uses == 0 {
                drop_time.execute(params![
                    account_id,
                    key.address,
                    named,
                    key.used_at,
                    key.name
                ])?;
            }
        }
    }
    touched.extend(
        counts
            .iter()
            .filter(|(_, (sent, received))| *sent != 0 || *received != 0)
            .map(|(address, _)| address.as_str()),
    );

    let mut stored = transaction.prepare_cached(
        r#"
        SELECT sent_count, received_count, outbox_sent_count FROM address_history
        WHERE account_id = ?1 AND address = ?2
        "#,
    )?;
    let mut last_unnamed = transaction.prepare_cached(
        r#"
        SELECT used_at FROM address_history_times
        WHERE account_id = ?1 AND address = ?2 AND named = 0
        ORDER BY used_at DESC LIMIT 1
        "#,
    )?;
    let mut newest_named = transaction.prepare_cached(NEWEST_NAMED)?;
    let mut upsert = transaction.prepare_cached(UPSERT_MIRROR_COUNTS)?;
    let mut delete = transaction
        .prepare_cached("DELETE FROM address_history WHERE account_id = ?1 AND address = ?2")?;
    for address in touched {
        let (sent_change, received_change) = counts.get(address).copied().unwrap_or_default();
        let (sent, received, outbox) = stored
            .query_row(params![account_id, address], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .optional()?
            .unwrap_or_default();
        let (sent, received) = (sent + sent_change, received + received_change);
        let unnamed: Option<String> = last_unnamed
            .query_row(params![account_id, address], |row| row.get(0))
            .optional()?;
        let named: Option<(String, String)> = newest_named
            .query_row(params![account_id, address], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?;
        let counted = sent + received > 0;
        if sent < 0 || received < 0 || counted != (unnamed.is_some() || named.is_some()) {
            return Ok(false);
        }
        if !counted && outbox == 0 {
            delete.execute(params![account_id, address])?;
            continue;
        }
        // Times are stored as UTC seconds, so they compare as text; a use
        // with no time is stored as empty, which every time follows.
        let last_used = unnamed
            .into_iter()
            .chain(named.as_ref().map(|(used_at, _)| used_at.clone()))
            .max()
            .filter(|used_at| !used_at.is_empty());
        let (display_name, named_at) = match named {
            Some((used_at, name)) => (name, Some(used_at).filter(|used_at| !used_at.is_empty())),
            None => (String::new(), None),
        };
        upsert.execute(params![
            account_id,
            address,
            display_name,
            sent,
            received,
            last_used,
            named_at,
        ])?;
    }
    Ok(true)
}

/// A draft's place in what the history leaves out, read before a write
/// changes its state, so [`DraftSend::after`] can follow the change.
///
/// While a draft is sending its mirrored copies count nothing
/// ([`SENT_FROM_HERE`]); the outbox counts the send once it is made. When
/// the send stops without being sent (it failed, or went back to the
/// queue) a copy that synced meanwhile counts again, and when a retry
/// starts sending, a copy that synced since stops counting. Each adjusts
/// the history by the draft's copies (`draft_copies`), so the cost
/// follows the copies and not the mirror.
pub(crate) struct DraftSend {
    draft_id: i64,
    account_id: i64,
    message_id: Option<String>,
    state: String,
    copies_tracked: bool,
}

impl DraftSend {
    /// Reads draft `draft_id` before its state changes.
    pub(crate) fn before(conn: &Connection, draft_id: i64) -> Result<Self> {
        conn.prepare_cached(
            "SELECT account_id, message_id_header, state, copies_tracked FROM drafts WHERE id = ?1",
        )?
        .query_row(params![draft_id], |row| {
            Ok(Self {
                draft_id,
                account_id: row.get(0)?,
                message_id: row.get(1)?,
                state: row.get(2)?,
                copies_tracked: row.get(3)?,
            })
        })
        .context("failed to load the draft's send")
    }

    /// Follows the draft's change of state: when it started or stopped
    /// sending, its copies stop or start counting. A draft whose copies
    /// were not kept marks the history stale instead, as every such change
    /// did before.
    pub(crate) fn after(self, transaction: &Transaction<'_>) -> Result<()> {
        let Some(message_id) = &self.message_id else {
            // A draft is given its Message-ID as it first starts sending,
            // so nothing synced can carry it yet.
            return Ok(());
        };
        let state: String = transaction
            .prepare_cached("SELECT state FROM drafts WHERE id = ?1")?
            .query_row(params![self.draft_id], |row| row.get(0))
            .context("failed to load the draft's state")?;
        let left_out = |state: &str| matches!(state, "sending" | "sent");
        let (was, now) = (left_out(&self.state), left_out(&state));
        if was == now {
            return Ok(());
        }
        // A sent draft's copies are not kept, as they never count again.
        if !self.copies_tracked || self.state == "sent" {
            transaction.execute(
                "UPDATE drafts SET copies_tracked = 0 WHERE id = ?1",
                params![self.draft_id],
            )?;
            return mark_stale(transaction, self.account_id);
        }
        let copies = counted_copies(transaction, self.draft_id, self.account_id)?;
        let mut changes = MirrorChanges::default();
        if now {
            // The copies counted unless another of the account's drafts
            // was sending the same message. They are taken away without
            // their Message-ID, which now marks them sent from here.
            let held_elsewhere: bool = transaction
                .prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM drafts WHERE message_id_header = ?2 \
                     AND account_id = ?1 AND id <> ?3 AND state IN ('sending', 'sent'))",
                )?
                .query_row(params![self.account_id, message_id, self.draft_id], |row| {
                    row.get(0)
                })?;
            if !held_elsewhere {
                changes.removed(
                    false,
                    copies.into_iter().map(|copy| AddressUse {
                        message_id: None,
                        ..copy
                    }),
                );
            }
        } else {
            // Each copy counts now, unless another draft still sends it.
            changes.restored(copies);
        }
        follow_local_changes(transaction, self.account_id, changes)
    }
}

/// The address headers of draft `draft_id`'s copies in its account's
/// mail that the history counts (not junk).
fn counted_copies(conn: &Connection, draft_id: i64, account_id: i64) -> Result<Vec<AddressUse>> {
    conn.prepare_cached(
        r#"
        SELECT messages.sender, messages.recipients, messages.received_at,
               messages.message_id_header
        FROM draft_copies
        JOIN messages ON messages.id = draft_copies.message_id
        JOIN threads ON threads.id = messages.thread_id
        JOIN mailboxes ON mailboxes.id = threads.mailbox_id
        WHERE draft_copies.draft_id = ?1 AND mailboxes.account_id = ?2
          AND lower(COALESCE(mailboxes.role, '')) NOT IN ('junk', 'spam')
        "#,
    )?
    .query_map(params![draft_id, account_id], AddressUse::from_row)?
    .collect::<rusqlite::Result<Vec<_>>>()
    .context("failed to load a draft's copies")
}

/// Counts one message delivered from this device to each of `recipients`
/// (address list entries such as `Alice <alice@example.com>`), at `now`.
/// A recipient given a name keeps it as the outbox's newest name, and is
/// shown under it unless the mirror has a newer one ([`shown_name`]).
pub(crate) fn record_outbox_recipients(
    transaction: &Transaction<'_>,
    account_id: i64,
    recipients: &[String],
    now: &str,
) -> Result<()> {
    #[cfg(test)]
    let now_for_tests = OUTBOX_NOW.with(|now| now.borrow().clone());
    #[cfg(test)]
    let now = now_for_tests.as_deref().unwrap_or(now);
    let own = own_addresses(transaction, Some(account_id))?;
    // To the second, as the mirror's times are written, so the two
    // compare as text.
    let named_at = format_utc(parse_utc(now)).unwrap_or_default();
    let mut seen = Vec::new();
    let mut stored = transaction.prepare_cached(
        r#"
        SELECT display_name, outbox_display_name, COALESCE(outbox_named_at, '')
        FROM address_history WHERE account_id = ?1 AND address = ?2
        "#,
    )?;
    let mut newest_named = transaction.prepare_cached(NEWEST_NAMED)?;
    let mut upsert = transaction.prepare_cached(
        r#"
        INSERT INTO address_history(
            account_id, address, display_name, outbox_sent_count, outbox_last_used_at,
            outbox_display_name, outbox_named_at
        )
        VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6)
        ON CONFLICT(account_id, address) DO UPDATE SET
            display_name = excluded.display_name,
            outbox_sent_count = address_history.outbox_sent_count + 1,
            outbox_last_used_at = excluded.outbox_last_used_at,
            outbox_display_name = excluded.outbox_display_name,
            outbox_named_at = excluded.outbox_named_at
        "#,
    )?;
    for participant in recipients
        .iter()
        .flat_map(|recipient| parse_address_list(recipient))
    {
        let Some(email) = participant.email.as_deref().map(str::trim) else {
            continue;
        };
        let address = email.to_ascii_lowercase();
        if !address.contains('@') || own.contains(&address) || seen.contains(&address) {
            continue;
        }
        let name = participant
            .name
            .as_deref()
            .map(str::trim)
            .unwrap_or_default();
        let (shown, outbox_name, outbox_at) = stored
            .query_row(params![account_id, address], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .optional()?
            .unwrap_or_default();
        // The outbox's newest name, as the mirror's is chosen.
        let (outbox_at, outbox_name) = if !name.is_empty()
            && (outbox_name.is_empty()
                || (named_at.as_str(), name) > (outbox_at.as_str(), outbox_name.as_str()))
        {
            (named_at.clone(), name.to_owned())
        } else {
            (outbox_at, outbox_name)
        };
        let mirror: Option<(String, String)> = newest_named
            .query_row(params![account_id, address], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?;
        let mirror = mirror
            .as_ref()
            .map_or(("", ""), |(at, name)| (at.as_str(), name.as_str()));
        let shown = shown_name(&shown, mirror, (&outbox_at, &outbox_name));
        upsert.execute(params![
            account_id,
            address,
            shown,
            now,
            outbox_name,
            Some(outbox_at).filter(|at| !at.is_empty()),
        ])?;
        seen.push(address);
    }
    Ok(())
}

/// Escapes `%`, `_` and the escape character itself for a `LIKE … ESCAPE
/// '\'` pattern.
fn escape_like(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

impl LocalStore {
    /// Builds the history from the mirrored mail once, after the migration
    /// that adds it.
    pub(crate) fn rebuild_address_history_if_pending(&self) -> Result<()> {
        let mut conn = self.connection()?;
        let transaction = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .context("failed to begin the address history transaction")?;
        let pending = transaction
            .query_row(
                "SELECT 1 FROM app_settings WHERE key = ?1",
                params![REBUILD_PENDING_KEY],
                |_| Ok(()),
            )
            .is_ok();
        if pending {
            let account_ids = {
                let mut statement = transaction.prepare("SELECT id FROM accounts")?;
                let rows = statement.query_map([], |row| row.get::<_, i64>(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for account_id in account_ids {
                rebuild_account_address_history(&transaction, account_id)?;
            }
            transaction.execute(
                "DELETE FROM app_settings WHERE key = ?1",
                params![REBUILD_PENDING_KEY],
            )?;
        }
        transaction
            .commit()
            .context("failed to commit the address history build")
    }

    /// Up to `limit` addresses for recipient autocomplete, best first.
    ///
    /// `query` matches the start of the address, of its domain, or of any
    /// word of the display name, ignoring case. An empty query lists the
    /// most used addresses. Every account's history is searched; the
    /// user's own addresses are left out.
    pub fn address_suggestions(&self, query: &str, limit: usize) -> Result<Vec<AddressSuggestion>> {
        self.address_suggestions_at(query, limit, Stamp::now())
    }

    /// [`Self::address_suggestions`] ranked as of `now`.
    pub(crate) fn address_suggestions_at(
        &self,
        query: &str,
        limit: usize,
        now: Stamp,
    ) -> Result<Vec<AddressSuggestion>> {
        let conn = self.connection()?;
        let query = query.trim().to_lowercase();
        let prefix = format!("{}%", escape_like(&query));
        let word = format!("% {}%", escape_like(&query));
        let domain = format!("%@{}%", escape_like(&query));
        let mut statement = conn.prepare(
            r#"
            SELECT address, display_name, sent_count + outbox_sent_count, received_count,
                   mirror_last_used_at, outbox_last_used_at
            FROM address_history
            WHERE address LIKE ?1 ESCAPE '\'
               OR address LIKE ?3 ESCAPE '\'
               OR lower(display_name) LIKE ?1 ESCAPE '\'
               OR lower(display_name) LIKE ?2 ESCAPE '\'
            "#,
        )?;
        let rows = statement.query_map(params![prefix, word, domain], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        })?;

        // One entry per address across accounts.
        let mut merged: HashMap<String, Tally> = HashMap::new();
        for row in rows {
            let (address, name, sent, received, mirror_at, outbox_at) =
                row.context("failed to read the address history")?;
            let last = mirror_at
                .as_deref()
                .and_then(parse_utc)
                .max(outbox_at.as_deref().and_then(parse_utc));
            merged
                .entry(address)
                .or_default()
                .add(Some(&name), last, sent, received);
        }

        let own = own_addresses(&conn, None)?;
        let mut ranked: Vec<(f64, AddressSuggestion)> = merged
            .into_iter()
            .filter(|(address, _)| !own.contains(address))
            .map(|(address, tally)| {
                let age_days = tally
                    .last_used_at
                    .map_or(i64::MAX, |last| now.seconds_since(last) / 86_400);
                let score = (SENT_WEIGHT * tally.sent as f64
                    + RECEIVED_WEIGHT * tally.received as f64)
                    * recency_weight(age_days);
                let name = tally.display_name;
                (
                    score,
                    AddressSuggestion {
                        name: (!name.is_empty()).then_some(name),
                        email: address,
                    },
                )
            })
            .collect();
        ranked.sort_by(|(left_score, left), (right_score, right)| {
            right_score
                .total_cmp(left_score)
                .then_with(|| left.email.cmp(&right.email))
        });
        Ok(ranked
            .into_iter()
            .take(limit)
            .map(|(_, suggestion)| suggestion)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use zmail_core::{
        AccountSyncSnapshot, MailboxSnapshot, MessageSnapshot, NewDraft, ProtocolKind,
        ThreadSnapshot,
        time::{Stamp, parse_timestamp},
    };

    use crate::LocalStore;

    fn message(remote_id: &str, sender: &str, recipients: &str, at: &str) -> MessageSnapshot {
        MessageSnapshot {
            remote_id: remote_id.to_owned(),
            identity_email: String::new(),
            sender: sender.to_owned(),
            reply_to: None,
            recipients: recipients.to_owned(),
            subject: "Hello".to_owned(),
            body_preview: String::new(),
            body_text: None,
            sanitized_html: None,
            raw_html: None,
            has_remote_content: false,
            is_read: true,
            is_flagged: false,
            received_at: at.to_owned(),
            attachments: Vec::new(),
            headers: Default::default(),
        }
    }

    fn thread(id: &str, messages: Vec<MessageSnapshot>) -> ThreadSnapshot {
        ThreadSnapshot {
            remote_thread_id: id.to_owned(),
            subject: "Hello".to_owned(),
            participants: String::new(),
            preview: String::new(),
            is_flagged: false,
            has_attachments: false,
            unread_count: 0,
            latest_message_at: messages
                .last()
                .map(|message| message.received_at.clone())
                .unwrap_or_default(),
            messages,
        }
    }

    fn mailbox(name: &str, role: &str, threads: Vec<ThreadSnapshot>) -> MailboxSnapshot {
        MailboxSnapshot {
            name: name.to_owned(),
            role: Some(role.to_owned()),
            threads,
            ..Default::default()
        }
    }

    fn snapshot(mailboxes: Vec<MailboxSnapshot>) -> AccountSyncSnapshot {
        AccountSyncSnapshot {
            checkpoint: "history:test".to_owned(),
            detail: "history test sync".to_owned(),
            identities: None,
            mailboxes,
        }
    }

    fn at(value: &str) -> Stamp {
        parse_timestamp(value).expect("a valid timestamp")
    }

    // Characterisation (issue #489): how the history reads `received_at`
    // and writes its own times, as it did before the workspace moved off
    // chrono.
    #[test]
    fn last_used_times_are_written_as_before() {
        let cases: &[(&str, Option<&str>)] = &[
            ("2026-10-15T10:42:00+00:00", Some("2026-10-15T10:42:00Z")),
            ("2026-10-15T10:42:00Z", Some("2026-10-15T10:42:00Z")),
            ("2026-10-15 10:42:00", Some("2026-10-15T10:42:00Z")),
            ("2026-10-15T16:12:00+05:30", Some("2026-10-15T10:42:00Z")),
            ("2026-10-15T02:42:00-08:00", Some("2026-10-15T10:42:00Z")),
            ("2026-10-15T00:30:00+01:00", Some("2026-10-14T23:30:00Z")),
            ("2027-01-01T00:30:00+01:00", Some("2026-12-31T23:30:00Z")),
            ("2026-10-15T10:42:00.999Z", Some("2026-10-15T10:42:00Z")),
            ("2026-12-31T23:59:60Z", Some("2026-12-31T23:59:60Z")),
            ("2026-10-15T10:42:60.5+05:30", Some("2026-10-15T05:12:60Z")),
            ("1969-12-31T23:59:59Z", Some("1969-12-31T23:59:59Z")),
            ("0000-01-01T00:00:00Z", Some("0000-01-01T00:00:00Z")),
            // Outside the years 0000 to 9999 a time counts as none (#629);
            // these were "-0001-12-31T23:00:00Z" and
            // "+10000-01-01T00:59:59Z", which do not sort as text.
            ("0000-01-01T00:00:00+01:00", None),
            ("9999-12-31T23:59:59Z", Some("9999-12-31T23:59:59Z")),
            ("9999-12-31T23:59:59-01:00", None),
            ("2026-10-15T10:42:00", None),
            ("Thu, 15 Oct 2026 10:42:00 +0000", None),
            ("", None),
        ];
        for (value, expected) in cases {
            assert_eq!(
                super::format_utc(super::parse_utc(value)).as_deref(),
                *expected,
                "{value:?}"
            );
        }
        // Equal instants are equal however they were written, and a leap
        // second comes after the second before it. Times count to the
        // second, as they are written (#629).
        let order = [
            "2026-12-31T23:59:59Z",
            "2026-12-31T23:59:60Z",
            "2027-01-01T00:00:00Z",
        ];
        assert_eq!(
            super::parse_utc("2026-12-31T23:59:59Z"),
            super::parse_utc("2026-12-31T23:59:59.5Z")
        );
        assert_eq!(
            super::parse_utc("2026-12-31T23:59:60Z"),
            super::parse_utc("2027-01-01T00:59:60.5+01:00")
        );
        for pair in order.windows(2) {
            assert!(
                super::parse_utc(pair[0]) < super::parse_utc(pair[1]),
                "{pair:?}"
            );
        }
        assert_eq!(
            super::parse_utc("2026-10-15T10:42:00Z"),
            super::parse_utc("2026-10-15T12:42:00+02:00")
        );
    }

    /// An account whose Inbox has three messages from Alice and one from
    /// Bob, whose Sent has one message to Carol and Alice, and whose Junk
    /// has a spammer. Returns the store, the account and its own address.
    fn store_with_mail() -> (LocalStore, i64, String) {
        let store = LocalStore::open_ephemeral().expect("store should open");
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        let me = store.list_identities(account_id).expect("identities load")[0]
            .email_address
            .clone();
        let alice = "Alice Johnson <Alice@Example.com>";
        store
            .replace_account_snapshot(
                account_id,
                &snapshot(vec![
                    mailbox(
                        "INBOX",
                        "inbox",
                        vec![
                            thread(
                                "t1",
                                vec![
                                    message("1", alice, &me, "2026-03-01T09:00:00Z"),
                                    message("2", alice, &me, "2026-03-02T09:00:00Z"),
                                ],
                            ),
                            thread("t2", vec![message("3", alice, &me, "2026-03-03T09:00:00Z")]),
                            thread(
                                "t3",
                                vec![message(
                                    "4",
                                    "bob@example.org",
                                    &format!("{me}, Dan <dan@example.net>"),
                                    "2026-03-04T09:00:00Z",
                                )],
                            ),
                        ],
                    ),
                    mailbox(
                        "Sent",
                        "sent",
                        vec![thread(
                            "t4",
                            vec![message(
                                "5",
                                &format!("Me <{me}>"),
                                "\"Lee, Carol\" <carol@example.com>, alice@example.com",
                                "2026-03-05T09:00:00Z",
                            )],
                        )],
                    ),
                    mailbox(
                        "Junk",
                        "junk",
                        vec![thread(
                            "t5",
                            vec![message(
                                "6",
                                "spam@example.biz",
                                &me,
                                "2026-03-05T09:00:00Z",
                            )],
                        )],
                    ),
                ]),
            )
            .expect("snapshot should apply");
        (store, account_id, me)
    }

    fn emails(store: &LocalStore, query: &str, now: &str) -> Vec<String> {
        store
            .address_suggestions_at(query, 10, at(now))
            .expect("suggestions load")
            .into_iter()
            .map(|suggestion| suggestion.email)
            .collect()
    }

    #[test]
    fn mirrored_mail_ranks_sent_and_frequent_addresses_first() {
        let (store, _, me) = store_with_mail();
        // Alice: 3 received + 1 sent = 7; Carol: 1 sent = 4; Bob: 1.
        // Dan was only copied on Bob's message; the spammer is in Junk and
        // my own address is never offered.
        assert_eq!(
            emails(&store, "", "2026-03-06T00:00:00Z"),
            ["alice@example.com", "carol@example.com", "bob@example.org"]
        );
        assert!(!emails(&store, "", "2026-03-06T00:00:00Z").contains(&me));

        let suggestions = store
            .address_suggestions_at("ali", 10, at("2026-03-06T00:00:00Z"))
            .expect("suggestions load");
        assert_eq!(suggestions.len(), 1);
        assert_eq!(suggestions[0].name.as_deref(), Some("Alice Johnson"));
        assert_eq!(
            suggestions[0].to_header_value(),
            "Alice Johnson <alice@example.com>"
        );
    }

    #[test]
    fn queries_match_address_name_words_and_domain_only_at_the_start() {
        let (store, _, _) = store_with_mail();
        let now = "2026-03-06T00:00:00Z";
        assert_eq!(emails(&store, "CAR", now), ["carol@example.com"]);
        // The second word of a display name.
        assert_eq!(emails(&store, "johns", now), ["alice@example.com"]);
        assert_eq!(emails(&store, "lee", now), ["carol@example.com"]);
        assert_eq!(emails(&store, "example.org", now), ["bob@example.org"]);
        // Mid-word text does not match.
        assert!(emails(&store, "lice", now).is_empty());
        // LIKE wildcards are plain text.
        assert!(emails(&store, "%", now).is_empty());
        assert!(emails(&store, "_", now).is_empty());
    }

    #[test]
    fn recent_use_outranks_old_frequent_use() {
        let (store, _, _) = store_with_mail();
        // Long after: everyone decays to the same bucket, so frequency
        // decides.
        assert_eq!(
            emails(&store, "", "2027-01-01T00:00:00Z")[0],
            "alice@example.com"
        );
        // A send to Bob today beats Alice's older, more frequent mail.
        let account_id = store.list_accounts().expect("accounts load")[0].id;
        let mut conn = store.connection().expect("connection opens");
        let transaction = conn.transaction().expect("transaction begins");
        super::record_outbox_recipients(
            &transaction,
            account_id,
            &["bob@example.org".to_owned()],
            "2026-12-31T12:00:00Z",
        )
        .expect("the send is recorded");
        transaction.commit().expect("commit");
        assert_eq!(
            emails(&store, "", "2027-01-01T00:00:00Z")[0],
            "bob@example.org"
        );
    }

    #[test]
    fn resyncing_moved_mail_does_not_count_it_twice() {
        let (store, account_id, me) = store_with_mail();
        let before = emails(&store, "", "2026-03-06T00:00:00Z");
        // Bob's message moves to Archive and comes back with a new uid;
        // the Inbox loses it.
        store
            .replace_account_snapshot(
                account_id,
                &snapshot(vec![
                    mailbox(
                        "INBOX",
                        "inbox",
                        vec![
                            thread(
                                "t1",
                                vec![
                                    message(
                                        "1",
                                        "Alice Johnson <Alice@Example.com>",
                                        &me,
                                        "2026-03-01T09:00:00Z",
                                    ),
                                    message(
                                        "2",
                                        "Alice Johnson <Alice@Example.com>",
                                        &me,
                                        "2026-03-02T09:00:00Z",
                                    ),
                                ],
                            ),
                            thread(
                                "t2",
                                vec![message(
                                    "3",
                                    "Alice Johnson <Alice@Example.com>",
                                    &me,
                                    "2026-03-03T09:00:00Z",
                                )],
                            ),
                        ],
                    ),
                    mailbox(
                        "Archive",
                        "archive",
                        vec![thread(
                            "t3",
                            vec![message(
                                "99",
                                "bob@example.org",
                                &me,
                                "2026-03-04T09:00:00Z",
                            )],
                        )],
                    ),
                    mailbox(
                        "Sent",
                        "sent",
                        vec![thread(
                            "t4",
                            vec![message(
                                "5",
                                &format!("Me <{me}>"),
                                "\"Lee, Carol\" <carol@example.com>, alice@example.com",
                                "2026-03-05T09:00:00Z",
                            )],
                        )],
                    ),
                ]),
            )
            .expect("snapshot should apply");
        assert_eq!(emails(&store, "", "2026-03-06T00:00:00Z"), before);
        let bob = store
            .connection()
            .expect("connection opens")
            .query_row(
                "SELECT received_count FROM address_history WHERE address = 'bob@example.org'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("bob is in the history");
        assert_eq!(bob, 1);
    }

    #[test]
    fn sending_from_the_outbox_adds_the_recipients_at_once() {
        let (store, account_id, _) = store_with_mail();
        let identity_id = store.list_identities(account_id).expect("identities load")[0].id;
        let draft_id = store
            .create_draft(&NewDraft {
                account_id,
                identity_id,
                to: vec!["Dana Scully <dana@example.gov>".to_owned()],
                cc: vec!["carol@example.com".to_owned()],
                bcc: vec!["eve@example.net".to_owned()],
                subject: "Files".to_owned(),
                body: "Attached.".to_owned(),
                threading: Default::default(),
            })
            .expect("draft should be created");
        store.queue_draft(draft_id).expect("draft should queue");
        let job = store
            .claim_due_outbox_job(Some(account_id))
            .expect("claim works")
            .expect("the job is due");
        // Nothing is recorded until the message is actually delivered.
        assert!(emails(&store, "dana", "2026-03-06T00:00:00Z").is_empty());
        store
            .record_outbox_sent(job.job_id)
            .expect("the send is recorded");

        let dana = store
            .address_suggestions("dana", 10)
            .expect("suggestions load");
        assert_eq!(dana.len(), 1);
        assert_eq!(dana[0].to_header_value(), "Dana Scully <dana@example.gov>");
        assert_eq!(
            emails(&store, "eve", "2026-03-06T00:00:00Z"),
            ["eve@example.net"]
        );
        // Carol keeps the name from her mail.
        let carol = store
            .address_suggestions("carol", 10)
            .expect("suggestions load");
        assert_eq!(carol[0].name.as_deref(), Some("Lee, Carol"));
    }

    /// Sends a message to `to` from the outbox and records it sent.
    fn send_from_outbox(store: &LocalStore, account_id: i64, to: &str) {
        let identity_id = store.list_identities(account_id).expect("identities load")[0].id;
        let draft_id = store
            .create_draft(&NewDraft {
                account_id,
                identity_id,
                to: vec![to.to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Hello".to_owned(),
                body: String::new(),
                threading: Default::default(),
            })
            .expect("draft should be created");
        store.queue_draft(draft_id).expect("draft should queue");
        let job = store
            .claim_due_outbox_job(Some(account_id))
            .expect("claim works")
            .expect("the job is due");
        store
            .record_outbox_sent(job.job_id)
            .expect("the send is recorded");
    }

    /// `address`'s display name as stored, and as a rebuild from the
    /// mirror gives it (the rebuild is not kept).
    fn shown_and_rebuilt(store: &LocalStore, account_id: i64, address: &str) -> (String, String) {
        let mut conn = store.connection().expect("connection opens");
        let read = |conn: &rusqlite::Connection| -> String {
            conn.query_row(
                "SELECT display_name FROM address_history WHERE account_id = ?1 AND address = ?2",
                rusqlite::params![account_id, address],
                |row| row.get(0),
            )
            .expect("the address is in the history")
        };
        let shown = read(&conn);
        let transaction = conn.transaction().expect("transaction");
        super::rebuild_account_address_history(&transaction, account_id).expect("rebuild");
        let rebuilt = read(&transaction);
        drop(transaction);
        (shown, rebuilt)
    }

    #[test]
    fn the_outbox_name_and_the_mirrors_are_the_newer_of_the_two_as_a_rebuild_gives() {
        // #709: the outbox wrote its name over the mirror's until the
        // address was next touched, and a rebuild put the mirror's back.
        let (store, account_id, me) = store_with_mail();
        let alice = |store: &LocalStore| shown_and_rebuilt(store, account_id, "alice@example.com");
        let both = |name: &str| (name.to_owned(), name.to_owned());
        assert_eq!(alice(&store), both("Alice Johnson"));

        // The send is newer than her mail: it is the name she is shown
        // under, as its Sent copy's would be were it counted.
        send_from_outbox(&store, account_id, "Ally <alice@example.com>");
        assert_eq!(alice(&store), both("Ally"));
        // A send without a name leaves it.
        send_from_outbox(&store, account_id, "alice@example.com");
        assert_eq!(alice(&store), both("Ally"));

        // Mail newer than the send, under another name, and a sync write
        // that does not touch her.
        let newer = |remote_id: &str, sender: &str| {
            snapshot(vec![mailbox(
                "INBOX",
                "inbox",
                vec![thread(
                    &format!("t-{remote_id}"),
                    vec![message(remote_id, sender, &me, "2099-01-01T09:00:00Z")],
                )],
            )])
        };
        store
            .merge_account_snapshot(account_id, &newer("7", "Alice J <alice@example.com>"))
            .expect("the merge applies");
        assert_eq!(alice(&store), both("Alice J"));
        store
            .merge_account_snapshot(account_id, &newer("8", "bob@example.org"))
            .expect("the merge applies");
        assert_eq!(alice(&store), both("Alice J"));
        // Taken away again: the send's name is the newest.
        let inbox = store
            .mailbox_id_by_role(account_id, "inbox")
            .expect("lookup")
            .expect("inbox");
        let thread_id = store
            .list_threads(inbox, 0..10)
            .expect("the inbox lists")
            .into_iter()
            .find(|thread| thread.participants.contains("Alice J"))
            .expect("the newer mail is listed")
            .id;
        store.delete_thread(thread_id).expect("delete works");
        assert_eq!(alice(&store), both("Ally"));

        // An address only the outbox has used keeps its name through a
        // rebuild, and one sent to without a name keeps the mirror's.
        send_from_outbox(&store, account_id, "Dana Scully <dana@example.gov>");
        assert_eq!(
            shown_and_rebuilt(&store, account_id, "dana@example.gov"),
            both("Dana Scully")
        );
        send_from_outbox(&store, account_id, "carol@example.com");
        assert_eq!(
            shown_and_rebuilt(&store, account_id, "carol@example.com"),
            both("Lee, Carol")
        );
    }

    /// Every history row of the account, as stored and as a rebuild from
    /// the mirror gives it (the rebuild is not kept).
    fn history_and_rebuilt(store: &LocalStore, account_id: i64) -> (Vec<String>, Vec<String>) {
        let mut conn = store.connection().expect("connection opens");
        let read = |conn: &rusqlite::Connection| -> Vec<String> {
            conn.prepare(
                "SELECT address || '|' || display_name || '|' || sent_count || '|' \
                 || received_count || '|' || outbox_sent_count \
                 FROM address_history WHERE account_id = ?1 ORDER BY address",
            )
            .expect("statement")
            .query_map([account_id], |row| row.get(0))
            .expect("rows")
            .collect::<rusqlite::Result<_>>()
            .expect("history")
        };
        let stored = read(&conn);
        let transaction = conn.transaction().expect("transaction");
        super::rebuild_account_address_history(&transaction, account_id).expect("rebuild");
        let rebuilt = read(&transaction);
        drop(transaction);
        (stored, rebuilt)
    }

    #[test]
    fn a_message_id_read_again_moves_its_message_into_or_out_of_the_sent_from_here() {
        // #709: a Sent copy listed without its headers counts as mail;
        // once they are read and its Message-ID is that of a send from
        // here, the outbox has counted it, and it counts nothing.
        let (store, account_id, me) = store_with_mail();
        let message_id = send_to_dana(&store, account_id);
        record_sent(&store, account_id);
        let mut copy = sent_copy("sent-1", &me, &message_id, "2026-03-06T09:00:00+00:00");
        copy.threads[0].messages[0].headers = Default::default();
        store
            .merge_account_snapshot(account_id, &snapshot(vec![copy]))
            .expect("the merge applies");
        assert_eq!(sends_to_dana(&store), 2);
        let row: i64 = store
            .connection()
            .expect("connection opens")
            .query_row(
                "SELECT id FROM messages WHERE remote_id = 'sent-1'",
                [],
                |row| row.get(0),
            )
            .expect("the copy is stored");
        let rebuilds = || super::REBUILDS.with(std::cell::Cell::get);
        let headers = |id: &str| zmail_core::MessageHeaders {
            captured: true,
            message_id: Some(id.to_owned()),
            ..Default::default()
        };

        // Read for a JMAP account's mail stored before Zmail kept them.
        let before = rebuilds();
        assert!(
            store
                .set_message_headers(row, &headers(&message_id))
                .expect("headers are stored")
        );
        assert_eq!(rebuilds(), before, "no rebuild");
        assert_eq!(sends_to_dana(&store), 1);
        let (stored, rebuilt) = history_and_rebuilt(&store, account_id);
        assert_eq!(stored, rebuilt);

        // Read again with its body, under another Message-ID: it counts.
        let before = rebuilds();
        store
            .hydrate_message_body(
                row,
                &zmail_core::HydratedBody {
                    body_text: Some("Attached.".to_owned()),
                    sanitized_html: None,
                    raw_html: None,
                    has_remote_content: false,
                    body_preview: "Attached.".to_owned(),
                    attachments: Vec::new(),
                    headers: headers("another@example.com"),
                },
            )
            .expect("the body is stored");
        assert_eq!(rebuilds(), before, "no rebuild");
        assert_eq!(sends_to_dana(&store), 2);
        let (stored, rebuilt) = history_and_rebuilt(&store, account_id);
        assert_eq!(stored, rebuilt);
        // The same Message-ID read again changes nothing.
        store
            .set_message_headers(row, &headers("another@example.com"))
            .expect("headers are stored");
        assert_eq!(sends_to_dana(&store), 2);
        // None of them left the history stale.
        assert!(!stale(&store, account_id));
    }

    #[test]
    fn the_upgrade_keeps_a_name_the_outbox_gave_as_the_outboxs() {
        let (store, account_id, _) = store_with_mail();
        send_from_outbox(&store, account_id, "Ally <alice@example.com>");
        send_from_outbox(&store, account_id, "Dana Scully <dana@example.gov>");
        send_from_outbox(&store, account_id, "carol@example.com");
        let conn = store.connection().expect("connection opens");
        // As the rows were before: the outbox's name written over the
        // mirror's, and kept nowhere else. Alice was written to from the
        // outbox before her newest mail, then after it.
        let upgrade = |sent_at: &str| {
            conn.execute(
                "UPDATE address_history SET outbox_display_name = '', outbox_named_at = NULL, \
                 display_name = CASE address WHEN 'alice@example.com' THEN 'Ally' \
                     ELSE display_name END, \
                 outbox_last_used_at = CASE address WHEN 'alice@example.com' THEN ?1 \
                     ELSE outbox_last_used_at END",
                [sent_at],
            )
            .expect("the rows are as before");
            conn.execute_batch(super::OUTBOX_NAMES_BACKFILL)
                .expect("the upgrade runs");
        };
        let outbox_name = |address: &str| -> String {
            conn.query_row(
                "SELECT outbox_display_name FROM address_history WHERE address = ?1",
                [address],
                |row| row.get(0),
            )
            .expect("the address is in the history")
        };
        let agree = |address: &str, name: &str| {
            assert_eq!(
                shown_and_rebuilt(&store, account_id, address),
                (name.to_owned(), name.to_owned()),
                "{address}"
            );
        };

        upgrade("2026-03-10T00:00:00Z");
        assert_eq!(outbox_name("alice@example.com"), "Ally");
        agree("alice@example.com", "Ally");
        assert_eq!(outbox_name("dana@example.gov"), "Dana Scully");
        agree("dana@example.gov", "Dana Scully");
        // Carol's name is the mirror's: the outbox gave none.
        assert_eq!(outbox_name("carol@example.com"), "");
        agree("carol@example.com", "Lee, Carol");

        // Her mail on 2026-03-03 is newer than that send.
        upgrade("2026-03-02T00:00:00Z");
        assert_eq!(outbox_name("alice@example.com"), "Ally");
        agree("alice@example.com", "Alice Johnson");

        // A stale account is left for its rebuild.
        super::mark_stale(&conn, account_id).expect("marked stale");
        upgrade("2026-03-10T00:00:00Z");
        assert_eq!(outbox_name("alice@example.com"), "");
    }

    /// Sends a message to Dana from the outbox and returns the Message-ID
    /// it went with.
    fn send_to_dana(store: &LocalStore, account_id: i64) -> String {
        let identity_id = store.list_identities(account_id).expect("identities load")[0].id;
        let draft_id = store
            .create_draft(&NewDraft {
                account_id,
                identity_id,
                to: vec!["Dana Scully <dana@example.gov>".to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Files".to_owned(),
                body: "Attached.".to_owned(),
                threading: Default::default(),
            })
            .expect("draft should be created");
        store.queue_draft(draft_id).expect("draft should queue");
        store
            .claim_due_outbox_job(Some(account_id))
            .expect("claim works")
            .expect("the job is due");
        store
            .connection()
            .expect("connection opens")
            .query_row(
                "SELECT message_id_header FROM drafts WHERE id = ?1",
                [draft_id],
                |row| row.get(0),
            )
            .expect("the claim gives the draft its Message-ID")
    }

    /// Records the delivery of the account's claimed outbox job.
    fn record_sent(store: &LocalStore, account_id: i64) {
        let job_id: i64 = store
            .connection()
            .expect("connection opens")
            .query_row(
                "SELECT outbox_jobs.id FROM outbox_jobs \
                 JOIN drafts ON drafts.id = outbox_jobs.draft_id \
                 WHERE drafts.account_id = ?1 AND outbox_jobs.state = 'sending'",
                [account_id],
                |row| row.get(0),
            )
            .expect("a job is sending");
        store
            .record_outbox_sent(job_id)
            .expect("the send is recorded");
    }

    /// The Sent copy of the message to Dana, as the server has it.
    fn sent_copy(remote_id: &str, me: &str, message_id: &str, at: &str) -> MailboxSnapshot {
        let mut copy = message(
            remote_id,
            &format!("Me <{me}>"),
            "Dana Scully <dana@example.gov>",
            at,
        );
        copy.headers.captured = true;
        copy.headers.message_id = Some(message_id.to_owned());
        mailbox("Sent", "sent", vec![thread("sent-dana", vec![copy])])
    }

    /// How many times Dana has been written to, mirror and outbox counts
    /// together.
    fn sends_to_dana(store: &LocalStore) -> i64 {
        store
            .connection()
            .expect("connection opens")
            .query_row(
                "SELECT COALESCE(SUM(sent_count + outbox_sent_count), 0) FROM address_history \
                 WHERE address = 'dana@example.gov'",
                [],
                |row| row.get(0),
            )
            .expect("the history reads")
    }

    #[test]
    fn a_sent_copy_synced_back_counts_once() {
        // Issue #205: the send counted at once, then again when its Sent
        // copy synced back.
        let (store, account_id, me) = store_with_mail();
        let message_id = send_to_dana(&store, account_id);
        record_sent(&store, account_id);
        assert_eq!(sends_to_dana(&store), 1, "counted when it was sent");

        // A full sync brings the Sent copy back.
        store
            .replace_account_snapshot(
                account_id,
                &snapshot(vec![sent_copy(
                    "sent-1",
                    &me,
                    &message_id,
                    "2026-03-06T09:00:00Z",
                )]),
            )
            .expect("snapshot should apply");
        assert_eq!(sends_to_dana(&store), 1, "the Sent copy is the same send");

        // A copy that is not the one sent from here still counts.
        let mut other = sent_copy(
            "sent-2",
            &me,
            "elsewhere@example.com",
            "2026-03-07T09:00:00Z",
        );
        other.threads[0].remote_thread_id = "sent-elsewhere".to_owned();
        store
            .replace_account_snapshot(
                account_id,
                &snapshot(vec![
                    sent_copy("sent-1", &me, &message_id, "2026-03-06T09:00:00Z"),
                    other,
                ]),
            )
            .expect("snapshot should apply");
        assert_eq!(sends_to_dana(&store), 2);
    }

    #[test]
    fn a_sent_copy_merged_in_by_a_partial_sync_counts_once() {
        let (store, account_id, me) = store_with_mail();
        let message_id = send_to_dana(&store, account_id);
        record_sent(&store, account_id);
        let rebuilds = super::REBUILDS.with(std::cell::Cell::get);
        // Whole UTC seconds, so the partial write adds the row itself
        // rather than rebuilding.
        store
            .merge_account_snapshot(
                account_id,
                &snapshot(vec![sent_copy(
                    "sent-1",
                    &me,
                    &message_id,
                    "2026-03-06T09:00:00+00:00",
                )]),
            )
            .expect("the merge applies");
        assert_eq!(
            super::REBUILDS.with(std::cell::Cell::get),
            rebuilds,
            "added without a rebuild"
        );
        assert_eq!(sends_to_dana(&store), 1);
    }

    #[test]
    fn a_sent_copy_that_syncs_while_sending_counts_once() {
        // The copy can come back before the outbox has settled the send
        // (a JMAP server keeps it in Sent before submitting): it waits for
        // the outbox to count the send.
        let (store, account_id, me) = store_with_mail();
        let message_id = send_to_dana(&store, account_id);
        let sent = snapshot(vec![sent_copy(
            "sent-1",
            &me,
            &message_id,
            "2026-03-06T09:00:00+00:00",
        )]);
        store
            .merge_account_snapshot(account_id, &sent)
            .expect("the merge applies");
        assert_eq!(sends_to_dana(&store), 0, "not counted while sending");
        record_sent(&store, account_id);
        assert_eq!(sends_to_dana(&store), 1, "counted once sent");
        store
            .replace_account_snapshot(account_id, &sent)
            .expect("snapshot should apply");
        assert_eq!(sends_to_dana(&store), 1, "and still once after a rebuild");
    }

    /// The account's one outbox job that is sending.
    fn sending_job(store: &LocalStore) -> i64 {
        store
            .connection()
            .expect("connection opens")
            .query_row(
                "SELECT id FROM outbox_jobs WHERE state = 'sending'",
                [],
                |row| row.get(0),
            )
            .expect("a job is sending")
    }

    /// Whether the history of `account_id` is marked for a rebuild.
    fn stale(store: &LocalStore, account_id: i64) -> bool {
        super::is_stale(&store.connection().expect("connection opens"), account_id)
            .expect("staleness reads")
    }

    #[test]
    fn the_copy_of_a_send_that_failed_counts_as_mail() {
        let (store, account_id, me) = store_with_mail();
        let message_id = send_to_dana(&store, account_id);
        store
            .merge_account_snapshot(
                account_id,
                &snapshot(vec![sent_copy(
                    "sent-1",
                    &me,
                    &message_id,
                    "2026-03-06T09:00:00+00:00",
                )]),
            )
            .expect("the merge applies");
        assert_eq!(sends_to_dana(&store), 0, "not counted while sending");
        let job_id = sending_job(&store);
        let rebuilds = super::REBUILDS.with(std::cell::Cell::get);
        store
            .record_outbox_failure(job_id, "refused")
            .expect("the failure is recorded");
        // The copy that stayed in Sent counts at once, as the rebuild
        // would count it, and nothing is left for the next sync to
        // rebuild (#629).
        assert_eq!(sends_to_dana(&store), 1, "counted once the send failed");
        assert!(!stale(&store, account_id));

        // A retry stops it counting again, and the send, once made,
        // counts it once.
        store.retry_outbox_job(job_id).expect("the retry works");
        store
            .claim_due_outbox_job(Some(account_id))
            .expect("claim works")
            .expect("the job is due");
        assert_eq!(sends_to_dana(&store), 0, "not counted while sending again");
        record_sent(&store, account_id);
        assert_eq!(sends_to_dana(&store), 1, "counted once sent");
        assert!(!stale(&store, account_id));
        assert_eq!(
            super::REBUILDS.with(std::cell::Cell::get),
            rebuilds,
            "nothing rebuilt the history"
        );
        let history = |store: &LocalStore| {
            store
                .connection()
                .expect("connection opens")
                .prepare(
                    "SELECT address, sent_count, received_count, \
                     COALESCE(mirror_last_used_at, '-') FROM address_history \
                     WHERE account_id = ?1 ORDER BY address",
                )
                .expect("statement")
                .query_map([account_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .expect("rows")
                .collect::<rusqlite::Result<Vec<_>>>()
                .expect("history")
        };
        let adjusted = history(&store);
        {
            let mut conn = store.connection().expect("connection opens");
            let transaction = conn.transaction().expect("transaction");
            super::rebuild_account_address_history(&transaction, account_id).expect("rebuild");
            transaction.commit().expect("commit");
        }
        assert_eq!(adjusted, history(&store));
    }

    #[test]
    fn a_send_interrupted_or_put_back_counts_its_copy_at_once() {
        let (store, account_id, me) = store_with_mail();
        let message_id = send_to_dana(&store, account_id);
        let copy = snapshot(vec![sent_copy(
            "sent-1",
            &me,
            &message_id,
            "2026-03-06T09:00:00+00:00",
        )]);
        store
            .merge_account_snapshot(account_id, &copy)
            .expect("the merge applies");
        store
            .record_outbox_retry(sending_job(&store), "busy", std::time::Duration::ZERO)
            .expect("the retry is recorded");
        assert_eq!(sends_to_dana(&store), 1, "counted once the send stopped");
        let job = store
            .claim_due_outbox_job(Some(account_id))
            .expect("claim works")
            .expect("the job is due");
        assert_eq!(sends_to_dana(&store), 0, "not counted while sending");
        store
            .requeue_interrupted_outbox_job(job.job_id)
            .expect("the requeue works");
        assert_eq!(sends_to_dana(&store), 1, "counted once put back");
        // In Spam, it counts for nothing either way.
        store
            .replace_account_snapshot(
                account_id,
                &snapshot(vec![mailbox(
                    "Spam",
                    "junk",
                    copy.mailboxes[0].threads.clone(),
                )]),
            )
            .expect("snapshot should apply");
        assert_eq!(sends_to_dana(&store), 0);
        store
            .claim_due_outbox_job(Some(account_id))
            .expect("claim works")
            .expect("the job is due");
        store
            .record_outbox_failure(job.job_id, "refused")
            .expect("the failure is recorded");
        assert_eq!(sends_to_dana(&store), 0);
        assert!(!stale(&store, account_id));
    }

    #[test]
    fn a_draft_already_sending_before_the_upgrade_still_rebuilds() {
        // Its copies synced before `draft_copies` kept them, so a change
        // in whether they count is left to a rebuild.
        let (store, account_id, me) = store_with_mail();
        let message_id = send_to_dana(&store, account_id);
        let conn = store.connection().expect("connection opens");
        conn.execute("UPDATE drafts SET copies_tracked = 0", [])
            .expect("the draft is from before");
        store
            .merge_account_snapshot(
                account_id,
                &snapshot(vec![sent_copy(
                    "sent-1",
                    &me,
                    &message_id,
                    "2026-03-06T09:00:00+00:00",
                )]),
            )
            .expect("the merge applies");
        assert!(!stale(&store, account_id));
        store
            .record_outbox_failure(sending_job(&store), "refused")
            .expect("the failure is recorded");
        assert!(stale(&store, account_id));
    }

    #[test]
    fn a_drafts_copies_are_kept_as_they_sync_and_go_with_them() {
        let (store, account_id, me) = store_with_mail();
        let message_id = send_to_dana(&store, account_id);
        let conn = store.connection().expect("connection opens");
        let copies = || -> i64 {
            conn.query_row("SELECT COUNT(*) FROM draft_copies", [], |row| row.get(0))
                .expect("copies count")
        };
        let copy = |remote_id: &str| {
            snapshot(vec![sent_copy(
                remote_id,
                &me,
                &message_id,
                "2026-03-06T09:00:00+00:00",
            )])
        };
        store
            .merge_account_snapshot(account_id, &copy("sent-1"))
            .expect("the merge applies");
        assert_eq!(copies(), 1);
        // Its headers read again under another Message-ID, and back.
        let row: i64 = conn
            .query_row(
                "SELECT id FROM messages WHERE remote_id = 'sent-1'",
                [],
                |row| row.get(0),
            )
            .expect("the copy is stored");
        conn.execute(
            "UPDATE messages SET message_id_header = 'other@example.com' WHERE id = ?1",
            [row],
        )
        .expect("headers change");
        assert_eq!(copies(), 0);
        conn.execute(
            "UPDATE messages SET message_id_header = ?2 WHERE id = ?1",
            rusqlite::params![row, message_id],
        )
        .expect("headers change");
        assert_eq!(copies(), 1);
        // A full sync without it removes it, and its row goes with it.
        store
            .replace_account_snapshot(account_id, &snapshot(Vec::new()))
            .expect("snapshot should apply");
        assert_eq!(copies(), 0);
        store
            .merge_account_snapshot(account_id, &copy("sent-2"))
            .expect("the merge applies");
        assert_eq!(copies(), 1);
        // Once sent, its copies never count again, and are not kept.
        record_sent(&store, account_id);
        assert_eq!(copies(), 0);
        store
            .merge_account_snapshot(account_id, &copy("sent-3"))
            .expect("the merge applies");
        assert_eq!(copies(), 0);

        // Each message a sync writes looks for its draft through the
        // index on `drafts`, not by reading every draft.
        let plan: Vec<String> = conn
            .prepare(
                "EXPLAIN QUERY PLAN SELECT id FROM drafts \
                 WHERE message_id_header = ?1 AND state <> 'sent'",
            )
            .expect("plan")
            .query_map(["x"], |row| row.get(3))
            .expect("plan rows")
            .collect::<rusqlite::Result<_>>()
            .expect("plan");
        assert!(
            plan.iter()
                .any(|step| step.contains("idx_drafts_message_id")),
            "{plan:?}"
        );
    }

    /// The steps of `sql`'s query plan.
    fn query_plan(conn: &rusqlite::Connection, sql: &str) -> Vec<String> {
        conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .expect("plan")
            .query_map(rusqlite::params![1, "x@example.com"], |row| row.get(3))
            .expect("plan rows")
            .collect::<rusqlite::Result<_>>()
            .expect("plan")
    }

    #[test]
    fn the_sent_from_here_probe_looks_the_message_id_up_in_the_index() {
        // #709: the probe runs for every message row a sync write adds or
        // takes away, so it must not read the account's drafts.
        let (store, account_id, _) = store_with_mail();
        let conn = store.connection().expect("connection opens");
        let check = |when: &str| {
            let plan = query_plan(&conn, super::SENT_FROM_HERE_PROBE);
            assert!(
                plan.iter().any(|step| {
                    step.contains("SEARCH drafts USING INDEX idx_drafts_message_id")
                        && step.contains("message_id_header=?")
                }),
                "{when}: {plan:?}"
            );
            assert!(
                !plan.iter().any(|step| step.contains("SCAN drafts")
                    || step.contains("idx_drafts_account_updated")),
                "{when}: {plan:?}"
            );
        };
        check("a new store");
        // Thousands of drafts sent from the account, with the statistics
        // `ANALYZE` (or `PRAGMA optimize`) would give the planner: the
        // account's index matches every one of them, the Message-ID's one.
        let identity_id = store.list_identities(account_id).expect("identities load")[0].id;
        conn.execute(
            r#"
            WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
            INSERT INTO drafts(
                account_id, identity_id, identity_name, identity_email, identity_signature,
                state, to_json, cc_json, bcc_json, subject, body, message_id_header
            )
            SELECT ?1, ?2, 'Me', 'me@example.com', '', 'sent', '[]', '[]', '[]', 'Sent', '',
                   'sent-' || i || '@example.com'
            FROM n
            "#,
            rusqlite::params![account_id, identity_id],
        )
        .expect("drafts are added");
        conn.execute_batch("ANALYZE")
            .expect("statistics are gathered");
        check("5,000 sent drafts, analysed");
        let found: bool = conn
            .query_row(
                super::SENT_FROM_HERE_PROBE,
                rusqlite::params![account_id, "sent-42@example.com"],
                |row| row.get(0),
            )
            .expect("the probe runs");
        assert!(found);
        let found: bool = conn
            .query_row(
                super::SENT_FROM_HERE_PROBE,
                rusqlite::params![account_id + 1, "sent-42@example.com"],
                |row| row.get(0),
            )
            .expect("the probe runs");
        assert!(!found, "another account's draft is not this account's");
    }

    #[test]
    fn opening_a_store_builds_the_history_from_existing_mail_once() {
        let (store, account_id, _) = store_with_mail();
        // As if the mirror predated the history.
        let conn = store.connection().expect("connection opens");
        conn.execute("DELETE FROM address_history", [])
            .expect("history clears");
        conn.execute(
            "INSERT INTO app_settings(key, value) VALUES ('address_history_rebuild', 'pending')",
            [],
        )
        .expect("marker set");
        drop(conn);

        let reopened =
            LocalStore::open(store.path(), store.store_key().clone()).expect("store reopens");
        assert_eq!(
            emails(&reopened, "", "2026-03-06T00:00:00Z"),
            ["alice@example.com", "carol@example.com", "bob@example.org"]
        );
        let pending: i64 = reopened
            .connection()
            .expect("connection opens")
            .query_row(
                "SELECT COUNT(*) FROM app_settings WHERE key = 'address_history_rebuild'",
                [],
                |row| row.get(0),
            )
            .expect("count loads");
        assert_eq!(pending, 0);

        // Removing the account removes its history.
        reopened
            .connection()
            .expect("connection opens")
            .execute("DELETE FROM accounts WHERE id = ?1", [account_id])
            .expect("account deletes");
        assert!(emails(&reopened, "", "2026-03-06T00:00:00Z").is_empty());
    }
}
