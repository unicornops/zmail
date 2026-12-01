//! Live search's store reads, query by query, and what typing a query
//! costs keystroke by keystroke now that a short last word waits for a
//! pause (#250, #670).
//!
//! ```sh
//! cargo bench -p zmail-store --bench search_index
//! ZMAIL_SEARCH_BENCH_SIZES=100000,1000000 cargo bench -p zmail-store --bench search_index
//! ```
//!
//! For each size, an encrypted store on disk holds the dataset of the UI's
//! `performance_budgets`: an Inbox of that many one-message conversations
//! with 600-byte bodies, every body stored, the reader stress
//! conversations, and a 20,000-conversation Archive. Then:
//!
//! 1. Each query of [`QUERIES`] in the Inbox's folder scope for the first
//!    page of 100, as the search field asks (the warm median of [`RUNS`]).
//! 2. [`TYPED`] typed a character at a time. **Before** is how live
//!    search ran until #670: every pause of [`SEARCH_DEBOUNCE`] read the
//!    whole text, so a keystroke's results came [`SEARCH_DEBOUNCE`] plus
//!    that read after it. **After** is how it runs now: the debounce
//!    reads the text without a trailing short prefix
//!    ([`zmail_core::search::live_query`]), or nothing when that is what
//!    already shows, and the whole text follows a pause of
//!    [`SHORT_PREFIX_SETTLE`] (or Enter).
//!
//! The machine's load average is printed with each size, at the start and
//! the end, as the numbers move with it. The tables are Markdown, for
//! `docs/performance.md`. Not part of CI.

use std::{
    env, fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use zmail_core::{
    AccountSyncSnapshot, MailboxSelection, MailboxSnapshot, ProtocolKind, SearchScope,
    search::{SHORT_PREFIX_SETTLE, live_query},
};
use zmail_security::vault::{KeyId, StoreKey};
use zmail_store::LocalStore;
use zmail_test_support::{SyntheticMailboxSpec, reader_stress_threads};

/// What the search field asks for: the first page.
const PAGE: usize = 100;
/// Runs of each query; the tables show the median after one warm-up.
const RUNS: usize = 11;
/// The queries, as the user types them.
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
/// Text typed a character at a time.
const TYPED: &[&str] = &["budget review"];
/// The search field's debounce (`zmail-ui`'s `SEARCH_DEBOUNCE`).
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(150);
/// Conversations in the Archive.
const ARCHIVE: usize = 20_000;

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

/// The machine's load average over 1, 5 and 15 minutes (Linux).
fn load_average() -> String {
    fs::read_to_string("/proc/loadavg")
        .ok()
        .map(|text| {
            text.split_whitespace()
                .take(3)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_else(|| "unknown".to_owned())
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

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

fn ms(duration: Duration) -> String {
    format!("{:.1} ms", duration.as_secs_f64() * 1_000.)
}

/// The warm median of `query`'s first page in `scope`.
fn read(store: &LocalStore, scope: &SearchScope, query: &str) -> Duration {
    store
        .search_threads_in(scope, query, PAGE)
        .expect("searches");
    median(
        (0..RUNS)
            .map(|_| {
                let started = Instant::now();
                let hits = store
                    .search_threads_in(scope, query, PAGE)
                    .expect("searches");
                std::hint::black_box(hits);
                started.elapsed()
            })
            .collect(),
    )
}

/// One keystroke of [`TYPED`].
struct Keystroke {
    /// The text in the field after it.
    text: String,
    /// The whole text's read: what the debounce read before #670.
    whole: Duration,
    /// What the debounce reads now: the live query and its read, or
    /// `None` when it reads nothing (only a short word, or the live query
    /// already shows).
    live: Option<(String, Duration)>,
    /// Whether the whole text waits for the pause.
    held_back: bool,
}

fn type_out(store: &LocalStore, scope: &SearchScope, typed: &str) -> Vec<Keystroke> {
    let mut showing = String::new();
    typed
        .char_indices()
        .map(|(at, ch)| {
            let text = typed[..at + ch.len_utf8()].to_owned();
            let whole = read(store, scope, text.trim());
            let live_text = live_query(&text);
            let live = if live_text.is_empty() || live_text == showing {
                None
            } else {
                showing = live_text.to_owned();
                Some((live_text.to_owned(), read(store, scope, live_text)))
            };
            Keystroke {
                held_back: live_text != text.trim(),
                text,
                whole,
                live,
            }
        })
        .collect()
}

struct Run {
    size: usize,
    seeding: Duration,
    load_start: String,
    load_end: String,
    queries: Vec<Duration>,
    typed: Vec<(&'static str, Vec<Keystroke>)>,
}

fn run(size: usize, root: &Path) -> Run {
    let load_start = load_average();
    let dir = root.join(format!("search-index-{size}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the directory");
    let path = dir.join("store.sqlite3");
    eprintln!("seeding {size} conversations…");
    let started = Instant::now();
    let store = LocalStore::open(&path, key()).expect("the store opens");
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("an account");
    store
        .replace_account_snapshot(account_id, &snapshot(size))
        .expect("the mail is stored");
    let seeding = started.elapsed();
    let inbox = store
        .mailbox_id_by_role(account_id, "inbox")
        .expect("lookup")
        .expect("an inbox");
    let scope = SearchScope::Folder(MailboxSelection::Mailbox {
        account_id,
        mailbox_id: inbox,
    });
    eprintln!("timing…");
    let queries = QUERIES
        .iter()
        .map(|query| read(&store, &scope, query))
        .collect();
    let typed = TYPED
        .iter()
        .map(|typed| (*typed, type_out(&store, &scope, typed)))
        .collect();
    drop(store);
    let _ = fs::remove_dir_all(&dir);
    Run {
        size,
        seeding,
        load_start,
        load_end: load_average(),
        queries,
        typed,
    }
}

fn print(run: &Run) {
    let total = run.size + ARCHIVE;
    println!(
        "\n## {} Inbox conversations ({total} with the Archive)\n",
        run.size
    );
    println!(
        "Load average (1, 5, 15 min): {} at the start, {} at the end. Seeding: {:.1} s.\n",
        run.load_start,
        run.load_end,
        run.seeding.as_secs_f64()
    );
    println!("Store reads, Inbox folder scope, first page of {PAGE} (warm median of {RUNS}):\n");
    println!("| Query | Read |\n|---|---|");
    for (query, read) in QUERIES.iter().zip(&run.queries) {
        println!("| `{query}` | {} |", ms(*read));
    }
    let debounce = SEARCH_DEBOUNCE.as_millis();
    let settle = SHORT_PREFIX_SETTLE.as_millis();
    for (typed, keystrokes) in &run.typed {
        println!(
            "\nTyping `{typed}` a character at a time: keystroke to results. Before: the \
             {debounce} ms debounce, then the whole text's read. After: the debounce, then \
             the live query's read (or none); the whole text after a {settle} ms pause.\n"
        );
        println!(
            "| Text | Before | After: live query | After: keystroke to results | \
             After: whole text on a pause |\n|---|---|---|---|---|"
        );
        let mut before_total = Duration::ZERO;
        let mut after_total = Duration::ZERO;
        for keystroke in keystrokes {
            before_total += keystroke.whole;
            let (live, after) = match &keystroke.live {
                Some((query, read)) => {
                    after_total += *read;
                    (format!("`{query}`"), ms(SEARCH_DEBOUNCE + *read))
                }
                None if live_query(&keystroke.text).is_empty() => {
                    ("none".to_owned(), "unchanged".to_owned())
                }
                None => (
                    format!("`{}` (showing)", live_query(&keystroke.text)),
                    "unchanged".to_owned(),
                ),
            };
            let pause = if keystroke.held_back {
                ms(SHORT_PREFIX_SETTLE + keystroke.whole)
            } else {
                "".to_owned()
            };
            println!(
                "| `{}` | {} | {live} | {after} | {pause} |",
                keystroke.text.replace(' ', "\u{2423}"),
                ms(SEARCH_DEBOUNCE + keystroke.whole),
            );
        }
        let slowest = |reads: &mut dyn Iterator<Item = Duration>| reads.max().unwrap_or_default();
        println!(
            "\nStore reads while typing (one per pause between keystrokes): {} before, {} \
             after. Slowest single read: {} before, {} after.",
            ms(before_total),
            ms(after_total),
            ms(slowest(
                &mut keystrokes.iter().map(|keystroke| keystroke.whole)
            )),
            ms(slowest(&mut keystrokes.iter().filter_map(|keystroke| {
                keystroke.live.as_ref().map(|(_, read)| *read)
            }))),
        );
    }
}

fn main() {
    // `cargo bench` passes `--bench`; there is nothing to filter.
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    for size in sizes() {
        let run = run(size, &root);
        print(&run);
    }
}
