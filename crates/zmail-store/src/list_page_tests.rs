//! Pages of the thread list read at any depth must be exactly the rows the
//! `LIMIT … OFFSET` query returns, whatever changed since the last read
//! (#242): threads arriving, moving, going, flagged, read or re-sorted,
//! written through this thread's connections, another connection or
//! another thread.

use std::thread;

use zmail_core::{
    AccountSyncSnapshot, MailboxSelection, MailboxSnapshot, MessageSnapshot, ProtocolKind,
    ThreadFilter, ThreadSnapshot, VirtualMailbox,
};

use super::{LocalStore, selection_filter, thread_filter_clause};
use crate::connection::StoreConnection;
use crate::list_anchors;

/// A small deterministic generator (SplitMix64), so a failing seed can be
/// replayed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound.max(1) as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

/// A timestamp from a small set, so many threads share one and the id
/// breaks the tie.
fn timestamp(rng: &mut Rng) -> String {
    format!("2026-03-{:02}T09:{:02}:00Z", 1 + rng.below(4), rng.below(6))
}

fn seed_thread(name: &str) -> ThreadSnapshot {
    let at = "2026-02-01T09:00:00Z".to_owned();
    ThreadSnapshot {
        remote_thread_id: name.to_owned(),
        subject: name.to_owned(),
        participants: "Kai Santos".to_owned(),
        preview: name.to_owned(),
        is_flagged: false,
        has_attachments: false,
        unread_count: 0,
        latest_message_at: at.clone(),
        messages: vec![MessageSnapshot {
            remote_id: name.to_owned(),
            identity_email: "phase2@localhost".to_owned(),
            sender: "Kai Santos".to_owned(),
            reply_to: None,
            recipients: "phase2@localhost".to_owned(),
            subject: name.to_owned(),
            body_preview: name.to_owned(),
            body_text: None,
            sanitized_html: None,
            raw_html: None,
            has_remote_content: false,
            is_read: true,
            is_flagged: false,
            received_at: at,
            attachments: Vec::new(),
            headers: Default::default(),
        }],
    }
}

/// The store under test: two accounts, each with an Inbox and an Archive
/// holding one seeded thread, and the mailboxes' ids.
struct Fixture {
    store: LocalStore,
    accounts: [i64; 2],
    /// `[account][0 = inbox, 1 = archive]`.
    mailboxes: [[i64; 2]; 2],
    /// A message every added thread names as its latest, so the list's
    /// join to `messages` keeps it.
    message_id: i64,
    /// Threads the test added, which it may change or remove.
    added: Vec<i64>,
}

impl Fixture {
    fn new() -> Self {
        let store = LocalStore::open_ephemeral().expect("store should open");
        let mut accounts = [0; 2];
        let mut mailboxes = [[0; 2]; 2];
        for (index, account) in accounts.iter_mut().enumerate() {
            *account = store
                .create_demo_account(ProtocolKind::Imap)
                .expect("account should be created");
            let mailbox = |name: &str, role: &str| MailboxSnapshot {
                name: name.to_owned(),
                role: Some(role.to_owned()),
                threads: vec![seed_thread(&format!("{index}-{name}"))],
                ..Default::default()
            };
            store
                .replace_account_snapshot(
                    *account,
                    &AccountSyncSnapshot {
                        checkpoint: "virtual:test".to_owned(),
                        detail: "virtual test sync".to_owned(),
                        identities: None,
                        mailboxes: vec![mailbox("Inbox", "inbox"), mailbox("Archive", "archive")],
                    },
                )
                .expect("snapshot should apply");
            for (slot, role) in ["inbox", "archive"].into_iter().enumerate() {
                mailboxes[index][slot] = store
                    .mailbox_id_by_role(*account, role)
                    .expect("role lookup")
                    .expect("the mailbox exists");
            }
        }
        let message_id = store
            .connection()
            .expect("connection")
            .query_row("SELECT MIN(id) FROM messages", [], |row| row.get(0))
            .expect("a message exists");
        Self {
            store,
            accounts,
            mailboxes,
            message_id,
            added: Vec::new(),
        }
    }

    fn all_mailboxes(&self) -> Vec<i64> {
        self.mailboxes.iter().flatten().copied().collect()
    }

    fn selections(&self) -> Vec<MailboxSelection> {
        let mut selections = Vec::new();
        for (account, mailboxes) in self.accounts.iter().zip(self.mailboxes) {
            for mailbox_id in mailboxes {
                selections.push(MailboxSelection::Mailbox {
                    account_id: *account,
                    mailbox_id,
                });
            }
        }
        selections.push(MailboxSelection::Virtual(VirtualMailbox::Unified(
            zmail_core::MailboxRole::Inbox,
        )));
        selections.push(MailboxSelection::Virtual(VirtualMailbox::Flagged));
        selections
    }
}

const FILTERS: [ThreadFilter; 4] = [
    ThreadFilter::All,
    ThreadFilter::Unread,
    ThreadFilter::Flagged,
    ThreadFilter::HasAttachments,
];

/// The ids of the page the plain `LIMIT … OFFSET` query returns.
fn offset_page(
    conn: &rusqlite::Connection,
    selection: &MailboxSelection,
    filter: ThreadFilter,
    start: usize,
    len: usize,
) -> Vec<i64> {
    let (clause, mut values) = selection_filter(selection);
    let clause = format!("{clause}{}", thread_filter_clause(filter));
    let next = values.len() + 1;
    values.push((len as i64).into());
    values.push((start as i64).into());
    let mut statement = conn
        .prepare(&format!(
            r#"
            SELECT threads.id
            FROM threads
            WHERE {clause}
            ORDER BY threads.latest_message_at DESC, threads.id DESC
            LIMIT ?{next} OFFSET ?{}
            "#,
            next + 1
        ))
        .expect("the reference query prepares");
    statement
        .query_map(rusqlite::params_from_iter(values), |row| row.get(0))
        .expect("the reference query runs")
        .collect::<rusqlite::Result<Vec<i64>>>()
        .expect("the reference rows read")
}

fn listed_page(
    store: &LocalStore,
    selection: &MailboxSelection,
    filter: ThreadFilter,
    start: usize,
    len: usize,
) -> Vec<i64> {
    store
        .list_filtered_threads(selection, filter, start..start + len)
        .expect("the page lists")
        .into_iter()
        .map(|row| row.id)
        .collect()
}

/// How many threads `selection` lists under `filter`.
fn total(store: &LocalStore, selection: &MailboxSelection, filter: ThreadFilter) -> usize {
    store
        .filtered_counts(selection, filter)
        .expect("counts")
        .total_threads
}

fn insert_thread(conn: &rusqlite::Connection, fixture: &Fixture, rng: &mut Rng) -> i64 {
    let mailboxes = fixture.all_mailboxes();
    let mailbox = mailboxes[rng.below(mailboxes.len())];
    conn.execute(
        r#"
        INSERT INTO threads (
            mailbox_id, subject, participants, preview, message_count,
            unread_count, latest_message_at, latest_message_id,
            is_flagged, has_attachments, remote_thread_id
        )
        VALUES (?1, 'added', 'Kai Santos', 'added', 1, ?2, ?3, ?4, ?5, ?6, ?7)
        "#,
        rusqlite::params![
            mailbox,
            i64::from(rng.chance(40)),
            timestamp(rng),
            fixture.message_id,
            rng.chance(30),
            rng.chance(20),
            // A few shared remote ids, so the Flagged list has copies of
            // one conversation in several mailboxes to keep only one of.
            format!("remote-{}", rng.below(12)),
        ],
    )
    .expect("the thread inserts");
    conn.last_insert_rowid()
}

/// One random change to the threads, written on `conn`.
fn change(conn: &rusqlite::Connection, fixture: &mut Fixture, rng: &mut Rng) {
    if fixture.added.is_empty() || rng.chance(25) {
        let id = insert_thread(conn, fixture, rng);
        fixture.added.push(id);
        return;
    }
    let index = rng.below(fixture.added.len());
    let id = fixture.added[index];
    match rng.below(8) {
        0 => {
            conn.execute("DELETE FROM threads WHERE id = ?1", [id])
                .expect("the thread deletes");
            fixture.added.swap_remove(index);
        }
        1 => {
            let mailboxes = fixture.all_mailboxes();
            let mailbox = mailboxes[rng.below(mailboxes.len())];
            conn.execute(
                "UPDATE threads SET mailbox_id = ?1 WHERE id = ?2",
                [mailbox, id],
            )
            .expect("the thread moves");
        }
        2 => {
            conn.execute(
                "UPDATE threads SET is_flagged = 1 - is_flagged WHERE id = ?1",
                [id],
            )
            .expect("the flag toggles");
        }
        3 => {
            conn.execute(
                "UPDATE threads SET unread_count = CASE unread_count WHEN 0 THEN 2 ELSE 0 END WHERE id = ?1",
                [id],
            )
            .expect("the read state toggles");
        }
        4 => {
            conn.execute(
                "UPDATE threads SET has_attachments = 1 - has_attachments WHERE id = ?1",
                [id],
            )
            .expect("the attachment mark toggles");
        }
        5 | 6 => {
            conn.execute(
                "UPDATE threads SET latest_message_at = ?1 WHERE id = ?2",
                rusqlite::params![timestamp(rng), id],
            )
            .expect("the thread re-sorts");
        }
        _ => {
            // The Unified Inbox takes each account's first mailbox with
            // the inbox role: swapping the second account's roles changes
            // which threads it lists without touching a thread.
            let [inbox, archive] = fixture.mailboxes[1];
            conn.execute(
                r#"
                UPDATE mailboxes
                SET role = CASE role WHEN 'inbox' THEN 'archive' ELSE 'inbox' END
                WHERE id IN (?1, ?2)
                "#,
                [inbox, archive],
            )
            .expect("the roles swap");
        }
    }
}

/// Where a change is written from.
#[derive(Clone, Copy, Debug)]
enum Writer {
    /// A connection from this thread's cache: usually the one the list
    /// reads on next.
    ThisThread,
    /// A connection held open beside the ones the list reads on.
    Other,
    /// Another thread, with its own connections.
    AnotherThread,
}

fn write_change(
    fixture: &mut Fixture,
    other: &StoreConnection,
    writer: Writer,
    rng: &mut Rng,
    changes: usize,
) {
    match writer {
        Writer::ThisThread => {
            let conn = fixture.store.connection().expect("connection");
            for _ in 0..changes {
                change(&conn, fixture, rng);
            }
        }
        Writer::Other => {
            for _ in 0..changes {
                change(other, fixture, rng);
            }
        }
        Writer::AnotherThread => {
            let mut seed = Rng(rng.next());
            thread::scope(|scope| {
                scope
                    .spawn(|| {
                        let conn = fixture.store.connection().expect("connection");
                        for _ in 0..changes {
                            change(&conn, fixture, &mut seed);
                        }
                    })
                    .join()
                    .expect("the writer thread finishes");
            });
        }
    }
}

fn check_pages(seed: u64, steps: usize) {
    let mut rng = Rng(seed);
    let mut fixture = Fixture::new();
    // Held for the whole run: the reference reads go through it, and so
    // do the changes written from "another connection".
    let other = fixture.store.connection().expect("connection");
    for _ in 0..120 {
        let id = insert_thread(&other, &fixture, &mut rng);
        fixture.added.push(id);
    }
    let selections = fixture.selections();
    for step in 0..steps {
        if rng.chance(30) {
            let writer = match rng.below(3) {
                0 => Writer::ThisThread,
                1 => Writer::Other,
                _ => Writer::AnotherThread,
            };
            // Now and then more changes at once than a connection applies
            // to its anchors (`MAX_CHANGES`), as a large sync commit makes.
            let changes = if rng.chance(4) {
                list_anchors::MAX_CHANGES as usize + rng.below(20)
            } else {
                1 + rng.below(4)
            };
            write_change(&mut fixture, &other, writer, &mut rng, changes);
            continue;
        }
        let selection = selections[rng.below(selections.len())];
        let filter = FILTERS[rng.below(FILTERS.len())];
        let rows = total(&fixture.store, &selection, filter);
        // Mostly deep pages, some past the end, a few at the top.
        let start = rng.below(rows + 8);
        let len = 1 + rng.below(25);
        let listed = listed_page(&fixture.store, &selection, filter, start, len);
        let expected = offset_page(&other, &selection, filter, start, len);
        assert_eq!(
            listed,
            expected,
            "seed {seed}, step {step}: {selection:?} {filter:?} rows {start}..{} of {rows}",
            start + len
        );
    }
}

#[test]
fn pages_match_the_offset_query_under_random_changes() {
    for seed in 1..=8 {
        check_pages(seed, 500);
    }
}

#[test]
fn a_deep_page_follows_a_thread_added_at_the_top_by_another_connection() {
    let mut rng = Rng(42);
    let mut fixture = Fixture::new();
    let other = fixture.store.connection().expect("connection");
    for _ in 0..200 {
        let id = insert_thread(&other, &fixture, &mut rng);
        fixture.added.push(id);
    }
    let inbox = MailboxSelection::Mailbox {
        account_id: fixture.accounts[0],
        mailbox_id: fixture.mailboxes[0][0],
    };
    let rows = total(&fixture.store, &inbox, ThreadFilter::All);
    let start = rows.saturating_sub(10);
    let before = listed_page(&fixture.store, &inbox, ThreadFilter::All, start, 5);
    {
        // The read found anchors and left them with the connection it
        // returned, which is the one the next read takes.
        let mut reader = fixture.store.connection().expect("connection");
        assert!(reader.with_anchors().1.anchor_count() > 0);
    }
    assert_eq!(
        before,
        offset_page(&other, &inbox, ThreadFilter::All, start, 5)
    );
    // New mail lands at the top: every row below moves down one.
    other
        .execute(
            r#"
            INSERT INTO threads (
                mailbox_id, subject, participants, preview, message_count,
                unread_count, latest_message_at, latest_message_id
            )
            VALUES (?1, 'new', 'Kai Santos', 'new', 1, 1, '2027-01-01T00:00:00Z', ?2)
            "#,
            [fixture.mailboxes[0][0], fixture.message_id],
        )
        .expect("the thread inserts");
    let after = listed_page(&fixture.store, &inbox, ThreadFilter::All, start, 5);
    assert_eq!(
        after,
        offset_page(&other, &inbox, ThreadFilter::All, start, 5)
    );
    assert_eq!(after[1..], before[..4], "the rows moved down one");
}

/// How many anchors the connection the list reads on next holds.
fn anchors_held(store: &LocalStore) -> usize {
    let mut reader = store.connection().expect("connection");
    reader.with_anchors().1.anchor_count()
}

/// A fixture with 200 more threads, and a deep page of the first
/// account's Inbox, read once so the connection holds its anchors.
fn deep_inbox_page() -> (Fixture, StoreConnection, MailboxSelection, usize) {
    let mut rng = Rng(7);
    let mut fixture = Fixture::new();
    let other = fixture.store.connection().expect("connection");
    for _ in 0..200 {
        let id = insert_thread(&other, &fixture, &mut rng);
        fixture.added.push(id);
    }
    let inbox = MailboxSelection::Mailbox {
        account_id: fixture.accounts[0],
        mailbox_id: fixture.mailboxes[0][0],
    };
    let start = total(&fixture.store, &inbox, ThreadFilter::All) - 10;
    listed_page(&fixture.store, &inbox, ThreadFilter::All, start, 5);
    assert!(anchors_held(&fixture.store) > 0);
    (fixture, other, inbox, start)
}

/// New mail at the top, written on `conn`.
fn new_mail(conn: &rusqlite::Connection, fixture: &Fixture, count: usize) {
    for _ in 0..count {
        conn.execute(
            r#"
            INSERT INTO threads (
                mailbox_id, subject, participants, preview, message_count,
                unread_count, latest_message_at, latest_message_id
            )
            VALUES (?1, 'new', 'Kai Santos', 'new', 1, 1, '2027-01-01T00:00:00Z', ?2)
            "#,
            [fixture.mailboxes[0][0], fixture.message_id],
        )
        .expect("the thread inserts");
    }
}

#[test]
fn anchors_move_with_a_change_instead_of_going() {
    let (fixture, other, inbox, start) = deep_inbox_page();
    let anchors = anchors_held(&fixture.store);
    new_mail(&other, &fixture, 3);
    let page = listed_page(&fixture.store, &inbox, ThreadFilter::All, start, 5);
    assert_eq!(
        page,
        offset_page(&other, &inbox, ThreadFilter::All, start, 5)
    );
    assert!(
        anchors_held(&fixture.store) >= anchors,
        "the anchors were kept and moved down three rows"
    );

    // Flagged also depends on a conversation's other copies, so its
    // anchors go at any change.
    let flagged = MailboxSelection::Virtual(VirtualMailbox::Flagged);
    let rows = total(&fixture.store, &flagged, ThreadFilter::All);
    listed_page(&fixture.store, &flagged, ThreadFilter::All, rows - 1, 1);
    let with_flagged = anchors_held(&fixture.store);
    assert!(with_flagged > anchors_held_without(&fixture.store, &flagged));
    new_mail(&other, &fixture, 1);
    listed_page(&fixture.store, &inbox, ThreadFilter::All, start, 5);
    assert_eq!(
        anchors_held(&fixture.store),
        anchors_held_without(&fixture.store, &flagged),
        "only the Flagged anchors went"
    );
}

/// The anchors `store`'s next reading connection holds outside
/// `selection`'s sets: those it holds in all, less a read of one row that
/// adds none to them.
fn anchors_held_without(store: &LocalStore, selection: &MailboxSelection) -> usize {
    let mut reader = store.connection().expect("connection");
    reader.with_anchors().1.anchor_count_without(selection)
}

#[test]
fn too_many_changes_at_once_drop_the_anchors() {
    let (fixture, other, inbox, start) = deep_inbox_page();
    new_mail(&other, &fixture, list_anchors::MAX_CHANGES as usize + 1);
    let page = listed_page(&fixture.store, &inbox, ThreadFilter::All, start, 5);
    assert_eq!(
        page,
        offset_page(&other, &inbox, ThreadFilter::All, start, 5)
    );
}

#[test]
fn changes_pruned_before_a_connection_read_them_drop_its_anchors() {
    let (fixture, other, inbox, start) = deep_inbox_page();
    new_mail(&other, &fixture, 3);
    // As the table's pruning would, had many more changes been written:
    // everything up to the second of the three is gone.
    other
        .execute(
            "DELETE FROM thread_list_changes WHERE seq <= (SELECT MAX(seq) - 1 FROM thread_list_changes)",
            [],
        )
        .expect("the change is pruned");
    let page = listed_page(&fixture.store, &inbox, ThreadFilter::All, start, 5);
    assert_eq!(
        page,
        offset_page(&other, &inbox, ThreadFilter::All, start, 5),
        "the page was found again from the top"
    );
}

#[test]
fn the_changes_table_prunes_itself() {
    let fixture = Fixture::new();
    let conn = fixture.store.connection().expect("connection");
    conn.execute_batch(
        r#"
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 70000)
        INSERT INTO thread_list_changes (thread_id) SELECT NULL FROM n;
        "#,
    )
    .expect("the changes are written");
    let (count, newest): (i64, i64) = conn
        .query_row(
            "SELECT COUNT(*), MAX(seq) FROM thread_list_changes",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("the changes count");
    assert!(newest >= 70_000);
    assert!(
        (65_536..65_536 + 1_024).contains(&count),
        "the table keeps the last 65,536 changes or so: {count}"
    );
}

#[test]
fn a_read_transaction_sees_one_data_version_and_one_snapshot() {
    // The list trusts a cached position only when the connection's
    // `data_version` and `total_changes()` are what they were when it was
    // cached, read inside the transaction that then reads the page. That
    // relies on SQLite keeping both, and the rows, fixed for the length
    // of a read transaction while another connection commits.
    let fixture = Fixture::new();
    let reader = fixture.store.connection().expect("connection");
    let writer = fixture.store.connection().expect("connection");
    let stamp = |conn: &rusqlite::Connection| -> (i64, u64) {
        let version = conn
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .expect("data_version");
        (version, conn.total_changes())
    };
    let count = |conn: &rusqlite::Connection| -> i64 {
        conn.query_row("SELECT COUNT(*) FROM threads", [], |row| row.get(0))
            .expect("count")
    };
    let add = |conn: &rusqlite::Connection| {
        conn.execute(
            r#"
            INSERT INTO threads (
                mailbox_id, subject, participants, preview, message_count,
                unread_count, latest_message_at, latest_message_id
            )
            VALUES (?1, 'new', 'Kai Santos', 'new', 1, 0, '2027-01-01T00:00:00Z', ?2)
            "#,
            [fixture.mailboxes[0][0], fixture.message_id],
        )
        .expect("the thread inserts");
    };

    let idle = stamp(&reader);
    let rows = count(&reader);
    reader.execute_batch("BEGIN").expect("begin");
    // Reading the stamp is the transaction's first read: it must fix the
    // snapshot, so a commit right after it is not seen.
    let inside = stamp(&reader);
    add(&writer);
    assert_eq!(stamp(&reader), inside, "fixed within the transaction");
    assert_eq!(count(&reader), rows, "the snapshot is fixed too");
    reader.execute_batch("COMMIT").expect("commit");
    assert_ne!(stamp(&reader), inside, "another connection's commit shows");
    assert_eq!(count(&reader), rows + 1);
    assert_eq!(idle.1, inside.1);

    // The connection's own writes leave `data_version` alone but count in
    // `total_changes()`.
    let before = stamp(&reader);
    add(&reader);
    let after = stamp(&reader);
    assert_eq!(after.0, before.0);
    assert_ne!(after.1, before.1);
}
