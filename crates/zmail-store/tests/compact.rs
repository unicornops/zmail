//! Compacting the store (`LocalStore::compact`): the space a replaced
//! search index leaves goes back to the file system, mail stays as it
//! was, incremental auto-vacuum comes on, and `VACUUM`'s temporary
//! database, kept in a file rather than memory, is encrypted (ADR 0005).

use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use zmail_core::ProtocolKind;
use zmail_store::{
    LocalStore,
    search_rebuild::{Gate, Pace, RebuildGate},
};
use zmail_test_support::SyntheticMailboxSpec;

struct NoWaiting;

impl RebuildGate for NoWaiting {
    fn gate(&self) -> Gate {
        Gate::Go
    }
}

fn store_with_mail(threads: usize) -> (LocalStore, i64) {
    let store = LocalStore::open_ephemeral().expect("store should open");
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account should be created");
    let snapshot = SyntheticMailboxSpec {
        mailbox_count: 1,
        threads_per_mailbox: threads,
        messages_per_thread: 1,
        average_body_bytes: 600,
    }
    .snapshot(5, 1);
    store
        .replace_account_snapshot(account_id, &snapshot)
        .expect("the mail is stored");
    (store, account_id)
}

#[test]
fn compacting_gives_back_a_replaced_search_index() {
    let (store, account_id) = store_with_mail(2_000);
    let before = store
        .search_threads(account_id, "budget r", 5_000)
        .expect("searches")
        .len();
    // Rebuilding the index leaves the old one's pages free in the file.
    store
        .begin_search_index_rebuild()
        .expect("the rebuild is queued");
    assert!(
        store
            .run_search_index_rebuild(&NoWaiting, Pace::Flat)
            .expect("the rebuild runs")
            .finished
    );
    let report = store.compact().expect("the store compacts");
    assert!(
        report.after_bytes < report.before_bytes,
        "{report:?}: the file shrank"
    );
    assert_eq!(
        store
            .search_threads(account_id, "budget r", 5_000)
            .expect("searches")
            .len(),
        before
    );
    // From now on freed pages can go back a few at a time: the next
    // rebuild gives its old index's space back by itself.
    store
        .begin_search_index_rebuild()
        .expect("the rebuild is queued");
    store
        .run_search_index_rebuild(&NoWaiting, Pace::Flat)
        .expect("the rebuild runs");
    // The database file alone: the write-ahead log keeps its size until
    // it is truncated.
    let again = fs::metadata(store.path()).expect("the store file").len();
    assert!(
        again <= report.after_bytes * 11 / 10,
        "the second rebuild left {again} bytes against {} after compacting",
        report.after_bytes
    );
}

/// `VACUUM` builds the compacted file in a temporary database, which
/// SQLite unlinks as soon as it opens it. While it runs, every such file
/// this process holds is read through `/proc/self/fd`: none may show the
/// mail or SQLite's plaintext header.
#[cfg(target_os = "linux")]
#[test]
fn compacting_writes_no_plaintext_temporary_file() {
    let (store, _) = store_with_mail(10_000);
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let stop = stop.clone();
        thread::spawn(move || {
            let mut seen = 0;
            let mut plaintext = Vec::new();
            while !stop.load(Ordering::SeqCst) {
                for entry in fs::read_dir("/proc/self/fd")
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    let Ok(target) = fs::read_link(entry.path()) else {
                        continue;
                    };
                    if !target.to_string_lossy().ends_with("(deleted)") {
                        continue;
                    }
                    let Ok(bytes) = fs::read(entry.path()) else {
                        continue;
                    };
                    if bytes.len() < 8192 {
                        continue;
                    }
                    seen += 1;
                    let text = String::from_utf8_lossy(&bytes);
                    if bytes.starts_with(b"SQLite format 3")
                        || text.contains("budget")
                        || text.contains("review")
                    {
                        plaintext.push(target.display().to_string());
                    }
                }
            }
            (seen, plaintext)
        })
    };
    store.compact().expect("the store compacts");
    stop.store(true, Ordering::SeqCst);
    let (seen, plaintext) = watcher.join().expect("the watcher finishes");
    assert!(seen > 0, "the temporary database was seen");
    assert!(plaintext.is_empty(), "plaintext in {plaintext:?}");
}
