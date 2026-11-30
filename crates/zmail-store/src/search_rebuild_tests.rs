//! The background rebuild of the search index (#250): an older store keeps
//! searching its index while the new one, with one- and two-character
//! prefix indexes, is built in a scratch database beside it, moved in and
//! brought up to date in bounded steps, and switched in by one; the old
//! index then goes in bounded steps.

use std::{
    sync::{
        Arc, Barrier,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use zmail_core::{HydratedBody, ProtocolKind, time::clock_at};

use crate::{
    LocalStore,
    search::store_tests::{MAIL, Mail, snapshot},
    search_rebuild::{
        Gate, Pace, REBUILD_BATCH_BYTES, REBUILD_BATCH_DOCUMENTS, REBUILD_DUTY_PERCENT,
        REBUILD_IO_BYTES_PER_SECOND, REBUILD_MIN_PAUSE, RebuildGate, RebuildLimits,
        RebuildObserver, RebuildStep, SMALL_ROWS_FACTOR, SearchIndexRebuild, io_pause, pause_after,
        scratch_path,
    },
};

/// Mail whose words start with letters outside ASCII.
const ACCENTED_MAIL: &[Mail] = &[Mail {
    mailbox: "Inbox",
    id: "reunion",
    from: "Zoë Ångström <zoe@example.com>",
    to: "ops@zmail.dev",
    subject: "Réunion über das Café",
    body: Some("Ça va? Øresund, Ēnergy and 東京 notes for 2026."),
    at: "2026-03-29T09:00:00Z",
    unread: false,
    flagged: false,
    attachment: false,
}];

/// Queries the prefix index must answer exactly as a plain index does:
/// one- and two-character prefixes alone, after a full word, in field
/// operators, negated and in phrases, outside ASCII, and longer words.
const PREFIX_QUERIES: &[&str] = &[
    "b",
    "bu",
    "budget",
    "budget r",
    "budget re",
    "budget rev",
    "r",
    "re",
    "-r",
    "-re budget",
    "budget -r",
    "q",
    "qu",
    "s o",
    "x",
    "z",
    "from:a",
    "from:al",
    "-from:a",
    "to:a",
    "to:op",
    "subject:l",
    "subject:la",
    "\"review the budget\"",
    "\"review the b\"",
    "\"r\"",
    "partner.t",
    "p.t",
    "é",
    "ré",
    "e",
    "ü",
    "üb",
    "c",
    "ca",
    "café",
    "ç",
    "ça",
    "ø",
    "å",
    "ån",
    "ē",
    "東",
    "東京",
    "2",
    "20",
    "2026",
];

/// Words the generated mail is made of, so short prefixes match many
/// documents.
const WORDS: &[&str] = &[
    "budget",
    "review",
    "report",
    "roadmap",
    "kittiwake",
    "quarterly",
    "release",
    "café",
    "über",
    "øresund",
    "lighthouse",
    "forecast",
    "invoice",
    "agenda",
];

/// `count` more conversations in the Inbox and Archive, each with its own
/// mix of [`WORDS`].
fn extra_mail(count: usize) -> Vec<Mail> {
    (0..count)
        .map(|index| {
            let word = |offset: usize| WORDS[(index * 7 + offset * 3) % WORDS.len()];
            let leak = |text: String| -> &'static str { text.leak() };
            Mail {
                mailbox: if index % 3 == 0 { "Archive" } else { "Inbox" },
                id: leak(format!("extra-{index}")),
                from: leak(format!("Sender {index} <sender{}@example.com>", index % 11)),
                to: "ops@zmail.dev",
                subject: leak(format!("{} {} {index}", word(0), word(1))),
                body: (index % 4 != 3).then(|| {
                    leak(format!(
                        "{} {} {} notes {index} for the {} team",
                        word(2),
                        word(3),
                        word(4),
                        word(5)
                    ))
                }),
                at: leak(format!(
                    "2026-0{}-{:02}T{:02}:{:02}:00Z",
                    1 + index % 3,
                    1 + index % 28,
                    index % 24,
                    index % 60
                )),
                unread: index % 2 == 0,
                flagged: index % 5 == 0,
                attachment: false,
            }
        })
        .collect()
}

fn all_mail(extra: usize) -> Vec<Mail> {
    MAIL.iter()
        .chain(ACCENTED_MAIL)
        .copied()
        .chain(extra_mail(extra))
        .collect()
}

/// Every thread a query finds, by id, searched "now" (2026-03-31 12:00 UTC).
fn hits(store: &LocalStore, account_id: i64, query: &str) -> Vec<i64> {
    let now = clock_at("2026-03-31T12:00:00Z").expect("valid time");
    let mut ids = store
        .search_threads_at(account_id, query, 100_000, &now)
        .unwrap_or_else(|error| panic!("`{query}` should run: {error:#}"))
        .into_iter()
        .map(|hit| hit.thread_id)
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids
}

fn results(store: &LocalStore, account_id: i64) -> Vec<(&'static str, Vec<i64>)> {
    PREFIX_QUERIES
        .iter()
        .map(|query| (*query, hits(store, account_id, query)))
        .collect()
}

/// The `CREATE` statement of `table`, if it exists.
fn table_sql(store: &LocalStore, table: &str) -> Option<String> {
    use rusqlite::OptionalExtension;
    store
        .connection()
        .expect("connection should open")
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = ?1",
            [table],
            |row| row.get(0),
        )
        .optional()
        .expect("the schema reads")
}

/// One search document: thread id and its six columns.
type Document = (i64, [String; 6]);

fn documents_of(store: &LocalStore, sql: &str) -> Vec<Document> {
    let conn = store.connection().expect("connection should open");
    let mut statement = conn.prepare(sql).expect("documents query");
    statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                [
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ],
            ))
        })
        .expect("documents read")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("documents read")
}

/// The documents the search index holds.
fn documents(store: &LocalStore) -> Vec<Document> {
    documents_of(
        store,
        "SELECT rowid, subject, participants, preview, body, senders, recipients \
         FROM search_documents ORDER BY rowid",
    )
}

/// The documents the stored mail makes, worked out independently of the
/// index: one per thread, its messages oldest first.
fn expected_documents(store: &LocalStore) -> Vec<Document> {
    documents_of(
        store,
        r#"
        SELECT
            threads.id,
            threads.subject,
            threads.participants,
            threads.preview,
            COALESCE(GROUP_CONCAT(COALESCE(messages.body_text, messages.sanitized_html, messages.body_preview), ' '
                ORDER BY messages.received_at, messages.id), ''),
            COALESCE(GROUP_CONCAT(messages.sender, ' ' ORDER BY messages.received_at, messages.id), ''),
            COALESCE(GROUP_CONCAT(messages.recipients, ' ' ORDER BY messages.received_at, messages.id), '')
        FROM threads
        LEFT JOIN messages ON messages.thread_id = threads.id
        GROUP BY threads.id
        ORDER BY threads.id
        "#,
    )
}

/// `table`'s FTS5 `automerge` and `crisismerge` settings, as stored.
fn merge_settings(store: &LocalStore, table: &str) -> (i64, i64) {
    let conn = store.connection().expect("connection should open");
    let setting = |key: &str| {
        conn.query_row(
            &format!("SELECT v FROM {table}_config WHERE k = ?1"),
            [key],
            |row| row.get(0),
        )
        .unwrap_or_else(|error| panic!("{table} has no {key}: {error}"))
    };
    (setting("automerge"), setting("crisismerge"))
}

/// FTS5's own check that `table`'s index matches its documents.
fn integrity_check(store: &LocalStore, table: &str) {
    store
        .connection()
        .expect("connection should open")
        .execute(
            &format!("INSERT INTO {table}({table}, rank) VALUES ('integrity-check', 1)"),
            [],
        )
        .unwrap_or_else(|error| panic!("{table} should match its documents: {error}"));
}

/// A store as an older Zmail left it, opened by this one: the mail in a
/// search index without prefix indexes, and migration 0047 applied on
/// opening, so the rebuild is pending.
struct OldStore {
    /// The ephemeral store the mail was written to; owns the directory.
    origin: LocalStore,
    store: LocalStore,
    account_id: i64,
    /// The results of [`PREFIX_QUERIES`] on the plain index.
    before: Vec<(&'static str, Vec<i64>)>,
}

impl OldStore {
    fn new(mail: &[Mail]) -> Self {
        let origin = LocalStore::open_ephemeral().expect("store should open");
        let account_id = origin
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        origin
            .replace_account_snapshot(account_id, &snapshot(mail))
            .expect("snapshot should apply");
        roll_back_to_plain_index(&origin);
        assert!(
            !table_sql(&origin, "search_documents")
                .expect("the index exists")
                .contains("prefix"),
            "the rolled back index has no prefix indexes"
        );
        let before = results(&origin, account_id);
        assert_eq!(
            hits(&origin, account_id, "budget r").len(),
            hits(&origin, account_id, "budget re").len()
        );
        assert!(
            before.iter().filter(|(_, hits)| hits.is_empty()).count() <= 4,
            "the queries find mail: {before:?}"
        );
        let store = origin.reopen();
        Self {
            origin,
            store,
            account_id,
            before,
        }
    }

    /// Opens the store again, as after a restart or a crash.
    fn restart(&mut self) {
        self.store = self.origin.reopen();
    }
}

impl LocalStore {
    /// Another handle on the same database, opened (and migrated) afresh.
    fn reopen(&self) -> LocalStore {
        LocalStore::open(self.path(), self.store_key().clone()).expect("store should open")
    }
}

/// Puts the store back as it was before migration 0047: the same
/// documents in an index without prefix indexes, and no rebuild state.
fn roll_back_to_plain_index(store: &LocalStore) {
    store
        .connection()
        .expect("connection should open")
        .execute_batch(
            r#"
            BEGIN IMMEDIATE;
            DROP TABLE IF EXISTS search_documents_next;
            DROP TABLE IF EXISTS search_documents_retired;
            DROP TABLE IF EXISTS search_index_rebuild;
            DROP TABLE IF EXISTS search_rebuild_changes;
            CREATE VIRTUAL TABLE search_documents_plain USING fts5(
                subject, participants, preview, body, senders, recipients
            );
            INSERT INTO search_documents_plain(rowid, subject, participants, preview, body, senders, recipients)
            SELECT rowid, subject, participants, preview, body, senders, recipients FROM search_documents;
            DROP TABLE search_documents;
            ALTER TABLE search_documents_plain RENAME TO search_documents;
            DELETE FROM schema_migrations WHERE version = '0047_search_prefix_index';
            COMMIT;
            "#,
        )
        .expect("schema should roll back");
}

/// Steps until the rebuild is over, checking `each` after every step.
fn finish(
    store: &LocalStore,
    limits: RebuildLimits,
    mut each: impl FnMut(RebuildStep),
) -> Vec<RebuildStep> {
    let mut taken = Vec::new();
    for _ in 0..100_000 {
        let step = store
            .search_index_rebuild_step(limits)
            .expect("the step should run");
        if step == RebuildStep::Done {
            return taken;
        }
        each(step);
        taken.push(step);
    }
    panic!(
        "the rebuild never ended: {:?}",
        &taken[taken.len().saturating_sub(10)..]
    );
}

fn hydrate(store: &LocalStore, remote_id: &str, text: &str) {
    let message_id = store
        .connection()
        .expect("connection should open")
        .query_row(
            "SELECT id FROM messages WHERE remote_id = ?1",
            [remote_id],
            |row| row.get(0),
        )
        .expect("the message exists");
    store
        .hydrate_message_body(
            message_id,
            &HydratedBody {
                body_text: Some(text.to_owned()),
                sanitized_html: None,
                raw_html: None,
                has_remote_content: false,
                body_preview: text.chars().take(40).collect(),
                attachments: Vec::new(),
                headers: Default::default(),
            },
        )
        .expect("hydration should persist");
}

fn thread_id(store: &LocalStore, remote_thread_id: &str) -> i64 {
    store
        .connection()
        .expect("connection should open")
        .query_row(
            "SELECT id FROM threads WHERE remote_thread_id = ?1",
            [remote_thread_id],
            |row| row.get(0),
        )
        .expect("the thread exists")
}

/// The copy's progress in the scratch database: the highest thread id
/// copied and the last logged change applied.
fn copy_progress(store: &LocalStore) -> (i64, i64) {
    store
        .search_index_rebuilder()
        .expect("the rebuilder opens")
        .copy_progress()
        .expect("the progress reads")
        .expect("the rebuild is copying")
}

fn scratch_exists(store: &LocalStore) -> bool {
    scratch_path(store.path()).exists()
}

const SMALL: RebuildLimits = RebuildLimits {
    documents: 3,
    bytes: REBUILD_BATCH_BYTES,
    changes: 4,
    move_rows: 5,
    retire_rows: 5,
    store_bytes: REBUILD_BATCH_BYTES,
    merge_pages: 8,
};

#[test]
fn a_new_store_starts_with_the_prefix_index() {
    let store = LocalStore::open_ephemeral().expect("store should open");
    assert_eq!(
        store.search_index_rebuild().expect("the state reads"),
        SearchIndexRebuild::Done
    );
    let sql = table_sql(&store, "search_documents").expect("the index exists");
    assert!(sql.contains("prefix='1 2'"), "{sql}");
    assert_eq!(merge_settings(&store, "search_documents"), (4, 16));
    assert_eq!(table_sql(&store, "search_documents_next"), None);
    assert_eq!(
        store
            .search_index_rebuild_step(RebuildLimits::default())
            .expect("the step should run"),
        RebuildStep::Done
    );
    assert!(!scratch_exists(&store));
    // Mail written after is indexed with its prefixes.
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account should be created");
    store
        .replace_account_snapshot(account_id, &snapshot(&all_mail(0)))
        .expect("snapshot should apply");
    assert_eq!(documents(&store), expected_documents(&store));
    assert_eq!(hits(&store, account_id, "budget r").len(), 1);
}

/// The phase each step leaves the rebuild in, in order.
fn kinds(steps: &[RebuildStep]) -> Vec<&'static str> {
    let mut kinds: Vec<&'static str> = Vec::new();
    for step in steps {
        let kind = kind(*step);
        if kinds.last() != Some(&kind) {
            kinds.push(kind);
        }
    }
    kinds
}

#[test]
fn results_are_identical_before_during_and_after_the_rebuild() {
    let old = OldStore::new(&all_mail(40));
    let store = &old.store;
    // Opening migrated the store, but left the rebuild to the background:
    // search still uses the plain index, beside an empty new one.
    assert_eq!(
        store.search_index_rebuild().expect("reads"),
        SearchIndexRebuild::Copying
    );
    assert!(
        !table_sql(store, "search_documents")
            .expect("the index exists")
            .contains("prefix")
    );
    assert!(
        table_sql(store, "search_documents_next")
            .expect("the new index exists")
            .contains("prefix='1 2'")
    );
    assert_eq!(merge_settings(store, "search_documents_next"), (0, 64));
    assert!(!scratch_exists(store), "nothing is built while it opens");
    assert_eq!(results(store, old.account_id), old.before);

    let mut checked_scratch = false;
    let steps = finish(store, SMALL, |step| {
        assert_eq!(results(store, old.account_id), old.before, "after {step:?}");
        if !checked_scratch && matches!(step, RebuildStep::Copied { .. }) {
            // The scratch database is encrypted like the store.
            let bytes = std::fs::read(scratch_path(store.path())).expect("the scratch file");
            assert!(!bytes.starts_with(b"SQLite format 3"));
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains("Quarterly") && !text.contains("budget"));
            checked_scratch = true;
        }
    });
    assert!(checked_scratch);
    assert_eq!(
        kinds(&steps),
        ["copy", "froze", "move", "switch", "retire", "finish"],
        "{steps:?}"
    );
    for step in &steps {
        match step {
            RebuildStep::Copied { documents, .. } => assert!(*documents <= 3),
            // Small rows (document sizes, the page directory, log
            // entries) go SMALL_ROWS_FACTOR times as many at a time.
            RebuildStep::Moved { rows } => assert!(*rows <= 5 * SMALL_ROWS_FACTOR),
            RebuildStep::Retired { rows } => assert!(*rows <= 5 * SMALL_ROWS_FACTOR),
            _ => {}
        }
    }
    let copied = steps
        .iter()
        .map(|step| match step {
            RebuildStep::Copied { documents, .. } => *documents,
            _ => 0,
        })
        .sum::<usize>();
    assert_eq!(copied, documents(store).len());

    assert_eq!(
        store.search_index_rebuild().expect("the state reads"),
        SearchIndexRebuild::Done
    );
    assert!(!scratch_exists(store), "the scratch database is deleted");
    assert!(
        table_sql(store, "search_documents")
            .expect("the index exists")
            .contains("prefix='1 2'")
    );
    assert_eq!(table_sql(store, "search_documents_next"), None);
    assert_eq!(table_sql(store, "search_documents_retired"), None);
    assert_eq!(documents(store), expected_documents(store));
    integrity_check(store, "search_documents");
    // In use, it merges as FTS5 does by default.
    assert_eq!(merge_settings(store, "search_documents"), (4, 16));
    assert_eq!(results(store, old.account_id), old.before);
    // The other handle, opened before the switch, sees the new index too.
    assert_eq!(results(&old.origin, old.account_id), old.before);
}

/// Steps until a step of `kind` has been taken `times` times.
fn step_until(store: &LocalStore, limits: RebuildLimits, kind_wanted: &str, times: usize) {
    let mut seen = 0;
    for _ in 0..100_000 {
        let step = store.search_index_rebuild_step(limits).expect("steps");
        assert_ne!(step, RebuildStep::Done, "the rebuild ended first");
        if kind(step) == kind_wanted {
            seen += 1;
            if seen == times {
                return;
            }
        }
    }
    panic!("no {kind_wanted} step");
}

#[test]
fn an_interrupted_rebuild_resumes_where_it_stopped() {
    let mut old = OldStore::new(&all_mail(30));
    step_until(&old.store, SMALL, "copy", 4);
    let progress = copy_progress(&old.store);
    assert!(progress.0 > 0);

    // A restart keeps what was copied, and opening applies nothing twice.
    old.restart();
    assert_eq!(copy_progress(&old.store), progress);
    old.store.apply_migrations().expect("migrates again");
    assert_eq!(copy_progress(&old.store), progress);
    assert_eq!(results(&old.store, old.account_id), old.before);
    step_until(&old.store, SMALL, "copy", 1);
    assert!(copy_progress(&old.store).0 > progress.0);

    // Interrupted while moving the new index in.
    step_until(&old.store, SMALL, "move", 3);
    old.restart();
    assert_eq!(
        old.store.search_index_rebuild().expect("reads"),
        SearchIndexRebuild::Moving
    );
    assert_eq!(results(&old.store, old.account_id), old.before);

    // And while removing the old one.
    step_until(&old.store, SMALL, "retire", 2);
    old.restart();
    assert_eq!(
        old.store.search_index_rebuild().expect("reads"),
        SearchIndexRebuild::Retiring
    );
    assert_eq!(results(&old.store, old.account_id), old.before);
    let rest = finish(&old.store, SMALL, |_| {});
    assert_eq!(rest.last(), Some(&RebuildStep::Finished));

    // Over for good: a restart or another step does nothing.
    old.restart();
    assert_eq!(
        old.store.search_index_rebuild().expect("reads"),
        SearchIndexRebuild::Done
    );
    assert_eq!(
        old.store.search_index_rebuild_step(SMALL).expect("steps"),
        RebuildStep::Done
    );
    assert_eq!(documents(&old.store), expected_documents(&old.store));
    integrity_check(&old.store, "search_documents");
    assert_eq!(results(&old.store, old.account_id), old.before);
}

/// Overwrites the scratch database with something that is not one, as a
/// key rotation (which leaves it under the old key) or a damaged disk
/// would leave it.
fn spoil_scratch(store: &LocalStore) {
    std::fs::write(scratch_path(store.path()), vec![0x5a_u8; 8192]).expect("the file is written");
}

#[test]
fn an_unreadable_scratch_database_starts_the_copy_again() {
    let old = OldStore::new(&all_mail(30));
    step_until(&old.store, SMALL, "copy", 3);
    spoil_scratch(&old.store);
    step_until(&old.store, SMALL, "copy", 1);
    assert_eq!(copy_progress(&old.store).0, documents(&old.store)[2].0);

    // During the move it goes back to copying.
    step_until(&old.store, SMALL, "move", 2);
    spoil_scratch(&old.store);
    old.store.search_index_rebuild_step(SMALL).expect("steps");
    assert_eq!(
        old.store.search_index_rebuild().expect("reads"),
        SearchIndexRebuild::Copying
    );
    finish(&old.store, SMALL, |_| {
        assert_eq!(results(&old.store, old.account_id), old.before);
    });
    assert_eq!(documents(&old.store), expected_documents(&old.store));
    integrity_check(&old.store, "search_documents");
}

#[test]
fn writes_during_the_rebuild_reach_the_new_index() {
    let mail = all_mail(40);
    let old = OldStore::new(&mail);
    let store = &old.store;
    let account_id = old.account_id;
    step_until(store, SMALL, "copy", 6);
    let (through, _) = copy_progress(store);
    let copied = |remote: &str| thread_id(store, remote) <= through;
    // Conversations on both sides of the copy.
    let below = mail
        .iter()
        .filter(|item| copied(item.id))
        .map(|item| item.id)
        .collect::<Vec<_>>();
    let above = mail
        .iter()
        .filter(|item| !copied(item.id))
        .map(|item| item.id)
        .collect::<Vec<_>>();
    assert!(below.len() >= 4 && above.len() >= 6, "{below:?} {above:?}");

    // A resync that removes a conversation on each side and brings a new
    // one, with a thread id above the copy.
    let removed = [below[0], above[0]];
    let mut resynced = mail
        .iter()
        .filter(|item| !removed.contains(&item.id))
        .copied()
        .collect::<Vec<_>>();
    resynced.push(Mail {
        mailbox: "Inbox",
        id: "narwhal",
        from: "Nora <nora@example.com>",
        to: "ops@zmail.dev",
        subject: "Narwhal tidings",
        body: Some("Tusks and budgets."),
        at: "2026-03-30T10:00:00Z",
        unread: true,
        flagged: false,
        attachment: false,
    });
    store
        .replace_account_snapshot(account_id, &snapshot(&resynced))
        .expect("resync should apply");
    // Bodies arrive on both sides.
    hydrate(store, below[1], "zanzibar kumquat ledger");
    hydrate(store, above[1], "quokka paperwork");

    // Search answers from the old index, which has every change.
    assert_eq!(documents(store), expected_documents(store));
    for query in ["zanzibar", "za", "quokka", "q", "narwhal", "n"] {
        assert!(
            !hits(store, account_id, query).is_empty(),
            "`{query}` finds the new text"
        );
    }

    // More writes after the copy is frozen, while the new index moves in.
    step_until(store, SMALL, "move", 2);
    hydrate(store, below[2], "zanzibar again");
    hydrate(store, above[2], "wombat minutes");
    let mut later = mail
        .iter()
        .filter(|item| !removed.contains(&item.id) && item.id != above[3])
        .copied()
        .collect::<Vec<_>>();
    later.push(resynced.last().copied().expect("the narwhal"));
    store
        .replace_account_snapshot(account_id, &snapshot(&later))
        .expect("resync should apply");
    for id in [below[1], above[1], below[2], above[2]] {
        // The resync stored no body for them again; put the new ones back.
        let _ = id;
    }
    hydrate(store, below[1], "zanzibar kumquat ledger");
    hydrate(store, above[1], "quokka paperwork");
    hydrate(store, below[2], "zanzibar again");
    hydrate(store, above[2], "wombat minutes");
    let expected = results(store, account_id);

    finish(store, SMALL, |_| {
        assert_eq!(results(store, account_id), expected);
    });
    assert_eq!(documents(store), expected_documents(store));
    integrity_check(store, "search_documents");
    for query in ["zanzibar", "quokka", "wombat", "w", "narwhal", "na"] {
        assert!(
            !hits(store, account_id, query).is_empty(),
            "`{query}` finds the new text after the switch"
        );
    }
    assert!(hits(store, account_id, "removed").is_empty());
}

#[test]
fn writes_faster_than_the_copy_catches_up_do_not_hold_it_back() {
    let mail = all_mail(30);
    let old = OldStore::new(&mail);
    let store = &old.store;
    // Six changed conversations after every step, more than a step
    // applies (four): the copy must end once every document is copied,
    // and leave the rest of the log to the catch-up.
    let mut froze = false;
    for round in 0..200 {
        let step = store.search_index_rebuild_step(SMALL).expect("steps");
        if step == RebuildStep::Froze {
            froze = true;
            break;
        }
        for item in mail.iter().cycle().skip(round * 6).take(6) {
            hydrate(store, item.id, &format!("busy afternoon {round}"));
        }
    }
    assert!(froze, "the copy ended while writes kept coming");
    // Once the writes stop, the catch-up drains the log and switches.
    finish(store, SMALL, |_| {});
    assert_eq!(documents(store), expected_documents(store));
    integrity_check(store, "search_documents");
    assert!(!hits(store, old.account_id, "busy").is_empty());
}

/// Runs `work` on `rebuilder` and returns the SQLite virtual machine
/// steps its connection ran for it, FTS5's own statements included: a
/// measure of the work that does not depend on the machine or on what
/// else it is doing.
fn vm_steps(
    rebuilder: &mut crate::search_rebuild::SearchRebuilder<'_>,
    limits: RebuildLimits,
) -> (RebuildStep, u64) {
    let counter = Arc::new(AtomicU64::new(0));
    let handler = {
        let counter = counter.clone();
        move || {
            counter.fetch_add(1, Ordering::Relaxed);
            false
        }
    };
    rebuilder
        .connection()
        .progress_handler(1, Some(handler))
        .expect("progress handler");
    let step = rebuilder.step(limits).expect("the step should run");
    rebuilder
        .connection()
        .progress_handler(1, None::<fn() -> bool>)
        .expect("progress handler");
    (step, counter.load(Ordering::Relaxed))
}

/// The kinds of rebuild step, to compare like with like.
fn kind(step: RebuildStep) -> &'static str {
    match step {
        RebuildStep::Done => "done",
        RebuildStep::Contended => "contended",
        RebuildStep::Copied { .. } => "copy",
        RebuildStep::Froze => "froze",
        RebuildStep::Moved { .. } => "move",
        RebuildStep::CaughtUp { .. } => "catchup",
        RebuildStep::Switched => "switch",
        RebuildStep::Retired { .. } => "retire",
        RebuildStep::Finished => "finish",
    }
}

/// The most VM steps any one rebuild step of each kind that writes the
/// store took in a store with `extra` generated conversations, and how
/// many steps there were.
fn largest_store_steps(extra: usize, limits: RebuildLimits) -> (Vec<(&'static str, u64)>, usize) {
    let old = OldStore::new(&all_mail(extra));
    let mut rebuilder = old.store.search_index_rebuilder().expect("opens");
    let mut largest: Vec<(&'static str, u64)> = Vec::new();
    let mut taken = 0;
    loop {
        let (step, steps) = vm_steps(&mut rebuilder, limits);
        if step == RebuildStep::Done {
            return (largest, taken);
        }
        taken += 1;
        if step == RebuildStep::Froze {
            // Changes after the copy, which the catch-up applies in the
            // store, a few at a time.
            for index in (0..60).step_by(3) {
                hydrate(
                    &old.store,
                    &format!("extra-{index}"),
                    "late kittiwake notes",
                );
            }
        }
        if !step.held_store_lock() {
            continue;
        }
        match largest.iter_mut().find(|(name, _)| *name == kind(step)) {
            Some((_, most)) => *most = (*most).max(steps),
            None => largest.push((kind(step), steps)),
        }
    }
}

#[test]
fn steps_that_write_the_store_are_bounded_whatever_its_size() {
    let limits = RebuildLimits {
        documents: 16,
        bytes: REBUILD_BATCH_BYTES,
        changes: 8,
        // Few enough that even the smaller store's page directory takes
        // several steps, so both stores' steps are full ones.
        move_rows: 4,
        retire_rows: 16,
        store_bytes: REBUILD_BATCH_BYTES,
        merge_pages: 8,
    };
    let (small, small_steps) = largest_store_steps(400, limits);
    let (large, large_steps) = largest_store_steps(3_200, limits);
    assert!(large_steps > 4 * small_steps);
    assert_eq!(
        small.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        ["froze", "move", "catchup", "switch", "retire", "finish"]
    );
    eprintln!("VM steps of the store's write transactions: {small:?} then {large:?}");
    // Eight times the mail, and no step that holds the store's write lock
    // does much more than the same kind of step in the smaller store; and
    // none more than renaming the two indexes, about 39,000 (some 30 ms of
    // a 100,000-conversation store's write lock in `cargo bench -p
    // zmail-store --bench search_index`).
    for (name, steps) in &large {
        assert!(*steps <= 40_000, "a {name} step took {steps} VM steps");
    }
    for ((name, small), (_, large)) in small.iter().zip(&large) {
        assert!(
            *large <= small * 3 / 2,
            "the largest {name} step grew from {small} to {large} VM steps"
        );
    }
}

/// The SQLite VM steps this thread's connections to `store` ran for
/// `work`.
fn thread_vm_steps(store: &LocalStore, work: impl FnOnce()) -> u64 {
    let counter = Arc::new(AtomicU64::new(0));
    let install = |counter: Option<Arc<AtomicU64>>| {
        // A thread keeps up to two connections to a store; both count.
        let mut first = store.connection().expect("connection");
        let mut second = store.connection().expect("connection");
        for conn in [&mut first, &mut second] {
            let handler = counter.clone().map(|counter| {
                move || {
                    counter.fetch_add(1, Ordering::Relaxed);
                    false
                }
            });
            conn.progress_handler(1, handler).expect("progress handler");
        }
    };
    install(Some(counter.clone()));
    work();
    install(None);
    counter.load(Ordering::Relaxed)
}

/// The VM steps of applying migration 0047 to an older store with
/// `extra` generated conversations.
fn migration_steps(extra: usize) -> u64 {
    let origin = LocalStore::open_ephemeral().expect("store should open");
    let account_id = origin
        .create_demo_account(ProtocolKind::Imap)
        .expect("account should be created");
    origin
        .replace_account_snapshot(account_id, &snapshot(&all_mail(extra)))
        .expect("snapshot should apply");
    roll_back_to_plain_index(&origin);
    let steps = thread_vm_steps(&origin, || {
        origin.apply_migrations().expect("migrates");
    });
    assert_eq!(
        origin.search_index_rebuild().expect("reads"),
        SearchIndexRebuild::Copying
    );
    steps
}

#[test]
fn the_migration_does_the_same_work_whatever_the_store_size() {
    let small = migration_steps(150);
    let large = migration_steps(1_200);
    assert!(
        large <= small * 11 / 10,
        "opening an older store grew from {small} to {large} VM steps"
    );
}

/// Holds the store's write lock from another connection until dropped.
struct Writer {
    release: mpsc::Sender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Writer {
    fn hold(store: &LocalStore) -> Self {
        let (path, key) = (store.path().to_owned(), store.store_key().clone());
        let held = Arc::new(Barrier::new(2));
        let (release, released) = mpsc::channel::<()>();
        let thread = {
            let held = held.clone();
            thread::spawn(move || {
                let store = LocalStore::open(&path, key).expect("store should open");
                let conn = store.connection().expect("connection should open");
                conn.execute_batch("BEGIN IMMEDIATE")
                    .expect("the write lock is taken");
                held.wait();
                let _ = released.recv();
                conn.execute_batch("COMMIT")
                    .expect("the write lock is let go");
            })
        };
        held.wait();
        Self {
            release,
            thread: Some(thread),
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.release.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn copying_never_takes_the_store_write_lock() {
    let old = OldStore::new(&all_mail(30));
    // A writer holds the store all the while: copy steps go on regardless,
    // as they only read the store.
    let writer = Writer::hold(&old.store);
    let mut copied = 0;
    loop {
        match old.store.search_index_rebuild_step(SMALL).expect("steps") {
            RebuildStep::Copied { documents, .. } => copied += documents,
            // Freezing the copy writes the store: it waits for the lock.
            RebuildStep::Contended => break,
            other => panic!("unexpected {other:?} while the store is locked"),
        }
    }
    assert_eq!(copied, documents(&old.store).len());
    drop(writer);
    assert_eq!(
        old.store.search_index_rebuild_step(SMALL).expect("steps"),
        RebuildStep::Froze
    );
}

#[test]
fn a_step_copies_at_most_its_limits() {
    let mut mail = all_mail(200);
    let big_body: &'static str = "wordy ".repeat(60_000).leak();
    mail.push(Mail {
        mailbox: "Inbox",
        id: "big",
        from: "Big <big@example.com>",
        to: "ops@zmail.dev",
        subject: "A very long message",
        body: Some(big_body),
        at: "2026-03-30T11:00:00Z",
        unread: false,
        flagged: false,
        attachment: false,
    });
    let old = OldStore::new(&mail);
    let big = thread_id(&old.store, "big");
    let limits = RebuildLimits {
        documents: REBUILD_BATCH_DOCUMENTS,
        bytes: 32 * 1024,
        changes: 16,
        move_rows: 64,
        retire_rows: 64,
        store_bytes: 32 * 1024,
        merge_pages: 8,
    };
    let mut copied = 0;
    let mut big_alone = false;
    finish(&old.store, limits, |step| {
        if let RebuildStep::Copied {
            documents, bytes, ..
        } = step
        {
            assert!(documents <= REBUILD_BATCH_DOCUMENTS);
            if documents > 1 {
                assert!(bytes <= 32 * 1024, "{documents} documents, {bytes} bytes");
            }
            if bytes > big_body.len() {
                assert_eq!(documents, 1, "the long message is copied on its own");
                big_alone = true;
            }
            copied += documents;
        }
    });
    assert!(big_alone);
    assert_eq!(copied, documents(&old.store).len());
    assert!(
        hits(&old.store, old.account_id, "wordy").contains(&big),
        "the long message is found"
    );
    assert_eq!(documents(&old.store), expected_documents(&old.store));
}

#[test]
fn a_step_never_waits_for_another_writer() {
    let old = OldStore::new(&all_mail(10));
    step_until(&old.store, SMALL, "froze", 1);
    let writer = Writer::hold(&old.store);
    let started = Instant::now();
    assert_eq!(
        old.store
            .search_index_rebuild_step(SMALL)
            .expect("the step should run"),
        RebuildStep::Contended
    );
    // Other work waits seconds for the lock; the step gave up at once.
    assert!(started.elapsed() < Duration::from_secs(2));
    drop(writer);
    assert!(matches!(
        old.store.search_index_rebuild_step(SMALL),
        Ok(RebuildStep::Moved { .. })
    ));
}

#[test]
fn the_rebuild_sleeps_most_of_the_time() {
    assert_eq!(pause_after(Duration::ZERO), REBUILD_MIN_PAUSE);
    let busy = Duration::from_millis(20);
    let pause = pause_after(busy);
    let duty = busy.as_secs_f64() / (busy + pause).as_secs_f64();
    assert!(
        duty <= f64::from(REBUILD_DUTY_PERCENT) / 100. + 1e-9,
        "{busy:?} of work, then {pause:?} asleep"
    );
    assert!(pause >= REBUILD_MIN_PAUSE);
}

/// A gate that asks the rebuild to wait `waits` times, then lets it run
/// until it has taken `steps` steps, then stops it.
struct Scripted {
    waits: AtomicUsize,
    steps: AtomicUsize,
}

impl RebuildGate for Scripted {
    fn gate(&self) -> Gate {
        if self
            .waits
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            return Gate::Wait(Duration::from_millis(5));
        }
        if self
            .steps
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            Gate::Go
        } else {
            Gate::Stop
        }
    }
}

#[test]
fn a_run_waits_and_stops_when_its_gate_says_so() {
    let old = OldStore::new(&all_mail(150));
    let stopped = old
        .store
        .run_search_index_rebuild(
            &Scripted {
                waits: AtomicUsize::new(2),
                steps: AtomicUsize::new(1),
            },
            Pace::DutyCycle,
        )
        .expect("the run ends");
    assert!(!stopped.finished);
    assert_eq!(stopped.steps, 1);
    assert_eq!(stopped.documents, REBUILD_BATCH_DOCUMENTS);
    assert!(stopped.held >= Duration::from_millis(10));
    assert_eq!(
        copy_progress(&old.store).0,
        documents(&old.store)[REBUILD_BATCH_DOCUMENTS - 1].0
    );

    let finished = old
        .store
        .run_search_index_rebuild(
            &Scripted {
                waits: AtomicUsize::new(0),
                steps: AtomicUsize::new(usize::MAX),
            },
            Pace::Flat,
        )
        .expect("the run ends");
    assert!(finished.finished);
    assert!(finished.busy <= finished.elapsed);
    assert_eq!(
        old.store.search_index_rebuild().expect("the state reads"),
        SearchIndexRebuild::Done
    );
    assert!(!scratch_exists(&old.store));
    assert_eq!(results(&old.store, old.account_id), old.before);
}

#[test]
fn the_rebuild_writes_at_most_its_disk_budget() {
    assert_eq!(
        io_pause(REBUILD_IO_BYTES_PER_SECOND),
        Duration::from_secs(1)
    );
    assert_eq!(io_pause(0), Duration::ZERO);
}

/// Records the bytes each checkpoint of a run wrote.
#[derive(Default)]
struct Checkpoints(std::sync::Mutex<Vec<u64>>);

impl RebuildObserver for Checkpoints {
    fn checkpoint_ended(&self, _took: Duration, bytes: u64) {
        self.0.lock().expect("checkpoints").push(bytes);
    }
}

/// The most and the total bytes the checkpoints of a whole rebuild wrote,
/// for a store with `extra` generated conversations.
fn checkpoint_bytes(extra: usize) -> (u64, u64) {
    let old = OldStore::new(&all_mail(extra));
    // What the store wrote before the rebuild is not the rebuild's.
    old.store
        .search_index_rebuilder()
        .expect("opens")
        .checkpoint(true, true)
        .expect("checkpoints");
    let checkpoints = Checkpoints::default();
    let report = old
        .store
        .run_search_index_rebuild_with(
            &Scripted {
                waits: AtomicUsize::new(0),
                steps: AtomicUsize::new(usize::MAX),
            },
            Pace::Flat,
            &|_| None,
            &checkpoints,
        )
        .expect("the run ends");
    assert!(report.finished);
    let bytes = checkpoints.0.into_inner().expect("checkpoints");
    assert_eq!(bytes.iter().sum::<u64>(), report.written);
    (bytes.iter().copied().max().unwrap_or(0), bytes.iter().sum())
}

#[test]
fn each_checkpoint_writes_a_bounded_amount_whatever_the_store_size() {
    // The store's log is checkpointed after every step that wrote it, the
    // scratch database's after every few copy steps, so no checkpoint
    // flushes a backlog: each stays under 2 MiB (a second of the disk
    // budget) in a store of 150 or 1,200 conversations, while the whole
    // rebuild writes several times as much.
    let (small_largest, small_total) = checkpoint_bytes(150);
    let (large_largest, large_total) = checkpoint_bytes(1_200);
    eprintln!(
        "checkpoints: largest {small_largest} then {large_largest} bytes, \
         total {small_total} then {large_total}"
    );
    assert!(
        large_total > 2 * small_total,
        "{small_total} then {large_total}"
    );
    for largest in [small_largest, large_largest] {
        assert!(
            largest <= 2 * 1024 * 1024,
            "a checkpoint wrote {largest} bytes"
        );
    }
    assert!(large_largest * 4 < large_total);
}

#[test]
fn the_rebuild_waits_for_free_space_and_says_how_much_it_needs() {
    let old = OldStore::new(&all_mail(150));
    // No room: it makes no scratch database, and says how much it needs
    // (in the foreground it stops with that; in the background it waits).
    let stopped = old.store.run_search_index_rebuild_with(
        &Scripted {
            waits: AtomicUsize::new(0),
            steps: AtomicUsize::new(1),
        },
        Pace::Flat,
        &|_| Some(0),
        &Checkpoints::default(),
    );
    let error = format!("{:#}", stopped.expect_err("no room"));
    assert!(error.contains("MB free"), "{error}");
    let progress = old.store.search_index_rebuild_progress().expect("reads");
    assert_eq!(progress.state, SearchIndexRebuild::Copying);
    assert!(
        progress
            .needs_bytes
            .is_some_and(|bytes| bytes > 500_000_000),
        "{progress:?}"
    );
    assert!(!scratch_exists(&old.store), "nothing was written");

    // With room, it goes on, and the line says how far it got.
    let mut seen = Vec::new();
    for _ in 0..200 {
        old.store
            .run_search_index_rebuild_with(
                &Scripted {
                    waits: AtomicUsize::new(0),
                    steps: AtomicUsize::new(1),
                },
                Pace::Flat,
                &|_| Some(u64::MAX),
                &Checkpoints::default(),
            )
            .expect("the run ends");
        let progress = old.store.search_index_rebuild_progress().expect("reads");
        assert_eq!(progress.needs_bytes, None);
        if progress.state == SearchIndexRebuild::Done {
            break;
        }
        seen.push(progress.percent);
    }
    assert_eq!(
        old.store.search_index_rebuild().expect("reads"),
        SearchIndexRebuild::Done
    );
    assert!(seen.windows(2).all(|pair| pair[0] <= pair[1]), "{seen:?}");
    assert!(
        seen.iter().any(|percent| (1..70).contains(percent)),
        "{seen:?}"
    );
    assert!(seen.iter().any(|percent| *percent >= 70), "{seen:?}");
}
