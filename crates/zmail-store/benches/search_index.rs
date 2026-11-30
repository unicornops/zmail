//! Live search's store reads, query by query, before and after the search
//! index's prefix indexes (#250), and what its background rebuild costs.
//!
//! ```sh
//! cargo bench -p zmail-store --bench search_index
//! ZMAIL_SEARCH_BENCH_SIZES=100000,1000000 cargo bench -p zmail-store --bench search_index
//! ZMAIL_SEARCH_BENCH_NO_PAUSE=1 ZMAIL_SEARCH_BENCH_SIZES=1000000 cargo bench -p zmail-store --bench search_index
//! ```
//!
//! `ZMAIL_SEARCH_BENCH_NO_PAUSE=1` leaves out the sleep after each step,
//! so a large rebuild runs in its working time alone (the paced rebuild
//! takes about ten times as long); the latencies "during" are then the
//! worst case of a rebuild that never pauses.
//!
//! For each size, an encrypted store on disk holds the dataset of the UI's
//! `performance_budgets` (an Inbox of that many one-message conversations
//! with 600-byte bodies, every body stored, the reader stress
//! conversations, and a 20,000-conversation Archive), indexed as an older
//! Zmail indexed it: no prefix indexes. Opening it with this Zmail applies
//! migration 0047, which leaves the rebuild pending. Then:
//!
//! 1. **Before**: each query of [`QUERIES`] in the Inbox's folder scope for
//!    the first page of 100, as the search field asks (the warm median of
//!    [`RUNS`]); the index's and the store's size; and the latency of a
//!    user action (marking a conversation read), a sync write (storing a
//!    body, which re-indexes its conversation) and a scroll (a page of 100
//!    at a random offset), with nothing else running.
//! 2. **During**: the rebuild runs on a thread of its own, step by step as
//!    `run_search_index_rebuild` runs it but with its gate always open (no
//!    waiting for an idle user or a finished sync: the worst case), while
//!    this thread keeps acting, writing and scrolling every 40 ms. Reports
//!    the total time, the time working, the duty cycle, each kind of
//!    step's times, and the latencies again.
//! 3. **After**: the queries and sizes again, on the new index.
//!
//! The tables are Markdown, for `docs/performance.md`. Not part of CI.

use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use rusqlite::Connection;
use zmail_core::{
    AccountSyncSnapshot, HydratedBody, MailboxSelection, MailboxSnapshot, ProtocolKind, SearchScope,
};
use zmail_security::vault::{KeyId, StoreKey};
use zmail_store::{
    LocalStore,
    search_rebuild::{
        REBUILD_CHECKPOINT_EVERY, REBUILD_CONTENDED_PAUSE, REBUILD_MIN_PAUSE, RebuildLimits,
        RebuildStep, SearchIndexRebuild, pause_after,
    },
};
use zmail_test_support::{SyntheticMailboxSpec, reader_stress_threads};

/// What the search field asks for: the first page.
const PAGE: usize = 100;
/// Runs of each query; the table shows the median after one warm-up.
const RUNS: usize = 11;
/// The queries, typed as the user types them.
const QUERIES: &[&str] = &[
    "budget",
    "budget r",
    "budget re",
    "budget rev",
    "r",
    "re",
    "b",
    "k",
    "f",
    "from:a",
    "subject:re",
];
/// Conversations in the Archive.
const ARCHIVE: usize = 20_000;
/// The pause between two latency samples while the rebuild runs.
const SAMPLE_GAP: Duration = Duration::from_millis(40);
/// Samples of each latency taken with nothing else running.
const BASELINE_SAMPLES: usize = 200;

fn key() -> StoreKey {
    StoreKey::from_fixture(KeyId::from_bytes([0x25; 16]), [0x50; 32])
}

fn sizes() -> Vec<usize> {
    env::var("ZMAIL_SEARCH_BENCH_SIZES")
        .ok()
        .map(|sizes| {
            sizes
                .split(',')
                .map(|size| size.trim().parse().expect("sizes are numbers"))
                .collect()
        })
        .unwrap_or_else(|| vec![100_000])
}

fn snapshot(inbox_threads: usize) -> AccountSyncSnapshot {
    let synthetic = |threads_per_mailbox, seed| {
        SyntheticMailboxSpec {
            mailbox_count: 1,
            threads_per_mailbox,
            messages_per_thread: 1,
            average_body_bytes: 600,
        }
        .snapshot(seed, 1)
        .mailboxes
        .into_iter()
        .next()
        .expect("one mailbox")
    };
    let mut inbox = synthetic(inbox_threads, 7);
    inbox.name = "INBOX".to_owned();
    inbox.threads.extend(reader_stress_threads());
    let mut archive = synthetic(ARCHIVE, 11);
    archive.name = "Archive".to_owned();
    archive.role = Some("archive".to_owned());
    for thread in &mut archive.threads {
        thread.remote_thread_id = format!("archive-{}", thread.remote_thread_id);
        for message in &mut thread.messages {
            message.remote_id = format!("archive-{}", message.remote_id);
        }
    }
    AccountSyncSnapshot {
        checkpoint: "bench".to_owned(),
        detail: "bench".to_owned(),
        identities: None,
        mailboxes: vec![
            inbox,
            archive,
            MailboxSnapshot {
                name: "Trash".to_owned(),
                role: Some("trash".to_owned()),
                ..Default::default()
            },
        ],
    }
}

/// A connection to the store outside `LocalStore`, for what the store has
/// no call for: putting back an older index, and `dbstat`.
fn raw(path: &Path) -> Connection {
    let conn = Connection::open(path).expect("the database opens");
    conn.execute_batch(&format!("PRAGMA key = {};", *key().sqlcipher_key()))
        .expect("keyed");
    conn.busy_timeout(Duration::from_secs(30)).expect("timeout");
    conn
}

/// The search index as Zmail before migration 0047 made it: no prefix
/// indexes, and the migration not applied.
const PLAIN_INDEX: &str = r#"
BEGIN IMMEDIATE;
DROP TABLE search_documents;
CREATE VIRTUAL TABLE search_documents USING fts5(
    subject, participants, preview, body, senders, recipients
);
COMMIT;
"#;

/// Creates the store in `dir` as an older Zmail would have left it, and
/// returns how long writing the mail took.
fn seed(dir: &Path, inbox_threads: usize) -> Duration {
    let path = dir.join("store.sqlite3");
    {
        // A new store, its (empty) index put back to the old one, so the
        // mail is indexed as an older Zmail indexed it.
        drop(LocalStore::open(&path, key()).expect("the store opens"));
        raw(&path).execute_batch(PLAIN_INDEX).expect("plain index");
    }
    let started = Instant::now();
    {
        let store = LocalStore::open(&path, key()).expect("the store opens");
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("an account");
        store
            .replace_account_snapshot(account_id, &snapshot(inbox_threads))
            .expect("the mail is stored");
    }
    let seeded = started.elapsed();
    let conn = raw(&path);
    conn.execute_batch(
        "DELETE FROM schema_migrations WHERE version = '0047_search_prefix_index';
         DROP TABLE IF EXISTS search_index_rebuild;
         PRAGMA wal_checkpoint(TRUNCATE);",
    )
    .expect("the migration is forgotten");
    seeded
}

struct Sizes {
    /// Pages of the index in use (`search_documents` and its tables).
    index_bytes: u64,
    /// The database file and its write-ahead log.
    file_bytes: u64,
    /// Free pages inside the file.
    free_bytes: u64,
}

fn sizes_of(path: &Path) -> Sizes {
    let conn = raw(path);
    // SQLCipher answers some pragmas as text.
    let pragma = |name: &str| -> u64 {
        conn.query_row(&format!("PRAGMA {name}"), [], |row| {
            row.get::<_, rusqlite::types::Value>(0)
        })
        .map(|value| match value {
            rusqlite::types::Value::Integer(number) => u64::try_from(number).unwrap_or(0),
            rusqlite::types::Value::Text(text) => text.parse().unwrap_or(0),
            _ => 0,
        })
        .expect("pragma")
    };
    let page_size = pragma("page_size");
    let free = pragma("freelist_count");
    let index_bytes: u64 = conn
        .query_row(
            "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat WHERE name = 'search_documents' \
             OR name IN ('search_documents_data', 'search_documents_idx', \
             'search_documents_content', 'search_documents_docsize', 'search_documents_config') \
             OR name LIKE 'sqlite_autoindex_search_documents_%'",
            [],
            |row| row.get(0),
        )
        .expect("dbstat");
    let file = |suffix: &str| {
        fs::metadata(format!("{}{suffix}", path.display()))
            .map(|metadata| metadata.len())
            .unwrap_or(0)
    };
    Sizes {
        index_bytes,
        file_bytes: file("") + file("-wal"),
        free_bytes: free * page_size,
    }
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

/// The median, 95th percentile and largest of `samples`.
fn spread(mut samples: Vec<Duration>) -> (Duration, Duration, Duration) {
    samples.sort_unstable();
    let at = |share: f64| samples[((samples.len() - 1) as f64 * share).round() as usize];
    (at(0.5), at(0.95), at(1.0))
}

fn ms(duration: Duration) -> String {
    format!("{:.1} ms", duration.as_secs_f64() * 1_000.)
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.)
}

struct Seeded {
    account_id: i64,
    inbox: i64,
    inbox_threads: Vec<i64>,
    messages: Vec<i64>,
}

fn seeded(store: &LocalStore) -> Seeded {
    let account_id = store.list_accounts().expect("accounts")[0].id;
    let inbox = store
        .mailbox_id_by_role(account_id, "inbox")
        .expect("lookup")
        .expect("an inbox");
    let inbox_threads = store
        .list_threads(inbox, 0..5_000)
        .expect("threads")
        .into_iter()
        .map(|thread| thread.id)
        .collect::<Vec<_>>();
    let messages = inbox_threads
        .iter()
        .take(500)
        .filter_map(|thread| {
            store
                .thread_view(*thread)
                .ok()
                .flatten()
                .and_then(|view| view.messages.first().map(|message| message.id))
        })
        .collect();
    Seeded {
        account_id,
        inbox,
        inbox_threads,
        messages,
    }
}

/// The warm median of each query.
fn search_medians(store: &LocalStore, seeded: &Seeded) -> Vec<Duration> {
    let scope = SearchScope::Folder(MailboxSelection::Mailbox {
        account_id: seeded.account_id,
        mailbox_id: seeded.inbox,
    });
    QUERIES
        .iter()
        .map(|query| {
            store
                .search_threads_in(&scope, query, PAGE)
                .expect("searches");
            median(
                (0..RUNS)
                    .map(|_| {
                        let started = Instant::now();
                        let hits = store
                            .search_threads_in(&scope, query, PAGE)
                            .expect("searches");
                        std::hint::black_box(hits);
                        started.elapsed()
                    })
                    .collect(),
            )
        })
        .collect()
}

/// Latency samples of the three kinds of store work the app does while
/// the rebuild runs.
#[derive(Default)]
struct Latencies {
    action: Vec<Duration>,
    sync_write: Vec<Duration>,
    scroll: Vec<Duration>,
    /// For each sample over [`SLOW`], what the rebuild was doing when it
    /// began ([`Doing`]).
    slow: Vec<u8>,
}

/// A sample slower than this is attributed to what the rebuild was doing.
const SLOW: Duration = Duration::from_millis(50);

/// What the rebuild is doing, for attributing slow samples.
struct Doing;

impl Doing {
    const SLEEPING: u8 = 0;
    const COPYING: u8 = 1;
    const WRITING_STORE: u8 = 2;
    const CHECKPOINTING: u8 = 3;
    const NAMES: [&str; 4] = [
        "sleeping between steps",
        "in a copy step (scratch database only)",
        "in a step that writes the store",
        "checkpointing (no lock)",
    ];
}

/// A tiny deterministic generator, so runs compare.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % bound.max(1)
    }
}

/// One sample of each latency.
fn sample(
    store: &LocalStore,
    seeded: &Seeded,
    round: usize,
    random: &mut Lcg,
    doing: &AtomicU8,
    into: &mut Latencies,
) {
    let note = |into: &mut Latencies, started: Instant, was: u8| {
        if started.elapsed() > SLOW {
            into.slow.push(was);
        }
        started.elapsed()
    };
    let thread = seeded.inbox_threads[random.below(seeded.inbox_threads.len())];
    let was = doing.load(Ordering::SeqCst);
    let started = Instant::now();
    store
        .set_thread_read(thread, round.is_multiple_of(2))
        .expect("marks");
    let took = note(into, started, was);
    into.action.push(took);

    let message = seeded.messages[random.below(seeded.messages.len())];
    let text = format!("Budget review notes, round {round}, for the release roadmap.");
    let was = doing.load(Ordering::SeqCst);
    let started = Instant::now();
    store
        .hydrate_message_body(
            message,
            &HydratedBody {
                body_text: Some(text.clone()),
                sanitized_html: None,
                raw_html: None,
                has_remote_content: false,
                body_preview: text,
                attachments: Vec::new(),
                headers: Default::default(),
            },
        )
        .expect("stores the body");
    let took = note(into, started, was);
    into.sync_write.push(took);

    let total = seeded.inbox_threads.len().max(PAGE);
    let offset = random.below(total - PAGE + 1);
    let was = doing.load(Ordering::SeqCst);
    let started = Instant::now();
    let page = store
        .list_threads(seeded.inbox, offset..offset + PAGE)
        .expect("a page");
    std::hint::black_box(page);
    let took = note(into, started, was);
    into.scroll.push(took);
}

/// Every step's kind and time, and the whole run's time.
struct Rebuilt {
    steps: Vec<(&'static str, Duration)>,
    elapsed: Duration,
}

impl Rebuilt {
    fn busy(&self) -> Duration {
        self.steps.iter().map(|(_, time)| *time).sum()
    }
}

/// The rebuild as `LocalStore::run_search_index_rebuild` runs it with its
/// gate always open, timing each step (its write transaction) and each
/// checkpoint.
fn rebuild(store: &LocalStore, paced: bool, doing: &AtomicU8) -> Rebuilt {
    let started = Instant::now();
    let mut steps = Vec::new();
    let mut unchecked = 0;
    let mut rebuilder = store.search_index_rebuilder().expect("the rebuilder opens");
    loop {
        let copying = store.search_index_rebuild().expect("reads") == SearchIndexRebuild::Copying;
        doing.store(
            if copying {
                Doing::COPYING
            } else {
                Doing::WRITING_STORE
            },
            Ordering::SeqCst,
        );
        let step_started = Instant::now();
        let step = rebuilder
            .step(RebuildLimits::default())
            .expect("the step runs");
        let time = step_started.elapsed();
        let kind = match step {
            RebuildStep::Done => break,
            RebuildStep::Contended => "contended",
            RebuildStep::Copied { .. } => "copy",
            RebuildStep::Froze => "freeze",
            RebuildStep::Moved { .. } => "move",
            RebuildStep::CaughtUp { .. } => "catch up",
            RebuildStep::Switched => "switch",
            RebuildStep::Retired { .. } => "retire",
            RebuildStep::Finished => "finish",
        };
        steps.push((kind, time));
        if kind == "contended" {
            thread::sleep(if paced {
                REBUILD_CONTENDED_PAUSE
            } else {
                REBUILD_MIN_PAUSE
            });
            continue;
        }
        unchecked += 1;
        let mut checkpoint = Duration::ZERO;
        if unchecked >= REBUILD_CHECKPOINT_EVERY || matches!(kind, "switch" | "finish") {
            doing.store(Doing::CHECKPOINTING, Ordering::SeqCst);
            let checkpoint_started = Instant::now();
            rebuilder.checkpoint().expect("checkpoints");
            checkpoint = checkpoint_started.elapsed();
            steps.push(("checkpoint", checkpoint));
            unchecked = 0;
        }
        if kind == "finish" {
            break;
        }
        doing.store(Doing::SLEEPING, Ordering::SeqCst);
        if kind == "catch up" {
            thread::sleep(REBUILD_MIN_PAUSE);
        } else if paced {
            thread::sleep(pause_after(time + checkpoint));
        }
    }
    Rebuilt {
        steps,
        elapsed: started.elapsed(),
    }
}

struct Run {
    size: usize,
    seeding: Duration,
    before: Vec<Duration>,
    after: Vec<Duration>,
    sizes_before: Sizes,
    sizes_after: Sizes,
    idle: Latencies,
    during: Latencies,
    report: Rebuilt,
    open_after_upgrade: Duration,
    later_open: Duration,
}

fn run(size: usize, root: &Path) -> Run {
    let dir = root.join(format!("search-index-{size}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the directory");
    let path = dir.join("store.sqlite3");
    eprintln!("seeding {size} conversations…");
    let seeding = seed(&dir, size);

    let started = Instant::now();
    let store = Arc::new(LocalStore::open(&path, key()).expect("the store opens"));
    let open_after_upgrade = started.elapsed();
    assert_eq!(
        store.search_index_rebuild().expect("reads"),
        SearchIndexRebuild::Copying,
        "the upgrade left the rebuild pending"
    );
    let seeded = seeded(&store);
    let sizes_before = sizes_of(&path);
    let before = search_medians(&store, &seeded);

    let mut random = Lcg(42);
    let doing = Arc::new(AtomicU8::new(Doing::SLEEPING));
    let mut idle = Latencies::default();
    for round in 0..BASELINE_SAMPLES {
        sample(&store, &seeded, round, &mut random, &doing, &mut idle);
        thread::sleep(SAMPLE_GAP);
    }

    eprintln!("rebuilding…");
    let paced = env::var_os("ZMAIL_SEARCH_BENCH_NO_PAUSE").is_none();
    let done = Arc::new(AtomicBool::new(false));
    let worker = {
        let store = store.clone();
        let done = done.clone();
        let doing = doing.clone();
        thread::Builder::new()
            .name("zmail-search-index".to_owned())
            .spawn(move || {
                let steps = rebuild(&store, paced, &doing);
                done.store(true, Ordering::SeqCst);
                steps
            })
            .expect("the worker starts")
    };
    let mut during = Latencies::default();
    let mut round = BASELINE_SAMPLES;
    while !done.load(Ordering::SeqCst) {
        sample(&store, &seeded, round, &mut random, &doing, &mut during);
        round += 1;
        thread::sleep(SAMPLE_GAP);
    }
    let report = worker.join().expect("the worker finishes");
    assert_eq!(
        store.search_index_rebuild().expect("reads"),
        SearchIndexRebuild::Done
    );
    raw(&path)
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .expect("checkpoint");
    let sizes_after = sizes_of(&path);
    let after = search_medians(&store, &seeded);
    drop(store);
    // An open with nothing to migrate, for comparison with the first.
    let started = Instant::now();
    drop(LocalStore::open(&path, key()).expect("the store opens"));
    let later_open = started.elapsed();
    let _ = fs::remove_dir_all(&dir);
    Run {
        size,
        seeding,
        before,
        after,
        sizes_before,
        sizes_after,
        idle,
        during,
        report,
        open_after_upgrade,
        later_open,
    }
}

fn print(run: &Run) {
    let total = run.size + ARCHIVE;
    println!(
        "\n## {} Inbox conversations ({total} with the Archive)\n",
        run.size
    );
    println!(
        "Seeding (old index): {:.1} s. First open after the upgrade (migration 0047): {}; \
         an open after the rebuild: {}.\n",
        run.seeding.as_secs_f64(),
        ms(run.open_after_upgrade),
        ms(run.later_open)
    );
    println!("Store reads, Inbox folder scope, first page of {PAGE} (warm median of {RUNS}):\n");
    println!("| Query | Before | After |\n|---|---|---|");
    for ((query, before), after) in QUERIES.iter().zip(&run.before).zip(&run.after) {
        println!("| `{query}` | {} | {} |", ms(*before), ms(*after));
    }
    println!("\n| Size | Before | After |\n|---|---|---|");
    println!(
        "| Search index (`dbstat`) | {} | {} |",
        mb(run.sizes_before.index_bytes),
        mb(run.sizes_after.index_bytes)
    );
    println!(
        "| Store file | {} | {} |",
        mb(run.sizes_before.file_bytes),
        mb(run.sizes_after.file_bytes)
    );
    println!(
        "| Free pages in it | {} | {} |",
        mb(run.sizes_before.free_bytes),
        mb(run.sizes_after.free_bytes)
    );
    let report = &run.report;
    let busy = report.busy();
    if env::var_os("ZMAIL_SEARCH_BENCH_NO_PAUSE").is_some() {
        println!("\nThe rebuild ran without its pauses.");
    }
    println!(
        "\nRebuild: {:.1} s in all, {:.1} s of it in {} steps, duty cycle {:.1}%.\n",
        report.elapsed.as_secs_f64(),
        busy.as_secs_f64(),
        report.steps.len(),
        100. * busy.as_secs_f64() / report.elapsed.as_secs_f64().max(f64::EPSILON),
    );
    let store_lock = |kind: &str| {
        matches!(
            kind,
            "freeze" | "move" | "catch up" | "switch" | "retire" | "finish"
        )
    };
    let longest_store_lock = report
        .steps
        .iter()
        .filter(|(kind, _)| store_lock(kind))
        .map(|(_, time)| *time)
        .max()
        .unwrap_or_default();
    println!(
        "Each step (copy steps write only the scratch database; the others hold the \
         store's write lock; \"checkpoint\" is the passive checkpoint, outside both). \
         Longest hold of the store's write lock: {}.\n",
        ms(longest_store_lock)
    );
    println!("| Step | Count | Total | Median | p99 | Longest |\n|---|---|---|---|---|---|");
    for kind in [
        "copy",
        "freeze",
        "move",
        "catch up",
        "switch",
        "retire",
        "finish",
        "contended",
        "checkpoint",
    ] {
        let times = report
            .steps
            .iter()
            .filter(|(name, _)| *name == kind)
            .map(|(_, time)| *time)
            .collect::<Vec<_>>();
        if times.is_empty() {
            continue;
        }
        let total: Duration = times.iter().sum();
        let count = times.len();
        let mut sorted = times;
        sorted.sort_unstable();
        let at = |share: f64| sorted[((count - 1) as f64 * share).round() as usize];
        println!(
            "| {kind} | {count} | {:.1} s | {} | {} | {} |",
            total.as_secs_f64(),
            ms(at(0.5)),
            ms(at(0.99)),
            ms(at(1.0))
        );
    }
    println!();
    println!("| Latency | Idle: median / p95 / max | During the rebuild: median / p95 / max |");
    println!("|---|---|---|");
    for (name, idle, during) in [
        ("Action (mark read)", &run.idle.action, &run.during.action),
        (
            "Sync write (store a body)",
            &run.idle.sync_write,
            &run.during.sync_write,
        ),
        ("Scroll (page of 100)", &run.idle.scroll, &run.during.scroll),
    ] {
        let (a, b, c) = spread(idle.clone());
        let (d, e, f) = spread(during.clone());
        println!(
            "| {name} | {} / {} / {} | {} / {} / {} (n = {}) |",
            ms(a),
            ms(b),
            ms(c),
            ms(d),
            ms(e),
            ms(f),
            during.len()
        );
    }
    let mut slow = [0_usize; 4];
    for was in &run.during.slow {
        slow[usize::from(*was).min(3)] += 1;
    }
    println!(
        "\nSamples over {} during the rebuild, by what the rebuild was doing when \
         they began: {}.",
        ms(SLOW),
        Doing::NAMES
            .iter()
            .zip(slow)
            .map(|(name, count)| format!("{count} {name}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
}

fn main() {
    // `cargo bench` passes `--bench`; there is nothing to filter.
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    for size in sizes() {
        let run = run(size, &root);
        print(&run);
    }
}
