//! What a full snapshot costs to write, as IMAP and JMAP syncs write one
//! on every sync, and how long a change made in the window meanwhile
//! waits for the store's write lock (#629).
//!
//! ```sh
//! cargo bench -p zmail-store --bench snapshot
//! ZMAIL_SNAPSHOT_SIZES=10000,100000,1000000 cargo bench -p zmail-store --bench snapshot
//! ```
//!
//! The account is shaped like an IMAP account synced lazily: headers and
//! previews, no bodies, in an Inbox (half the conversations), an Archive
//! (two fifths) and Sent; one conversation in five has two to four
//! messages. At each size three snapshots are written into an encrypted
//! store on disk (in the temporary folder), one after the other: the first sync into an empty
//! mirror, the same snapshot again (a sync that finds nothing new), and
//! one in which 1% of the conversations changed in whether they are read,
//! 0.1% are gone and 0.1% are new.
//!
//! While each is written, another thread makes a change every 10 ms the
//! way the window does (marking a conversation of another account read or
//! unread, which takes the write lock) and records how long each took.
//! Its longest wait is what a window action can freeze for.
//! `ZMAIL_SNAPSHOT_CHANGER=process` makes the changes from another
//! process, as a terminal UI open beside the window would, whose wait for
//! the lock this process cannot see.
//! `ZMAIL_SNAPSHOT_CHANGE_MS` sets how often (0: never, to time the
//! write alone: a change in the middle of a transaction ends it early,
//! so changes every 10 ms make the write take more transactions). Without
//! `ZMAIL_SNAPSHOT_SIZES` it runs 10,000 and 100,000. Not part of CI: the
//! guard that is lives in the store's tests (`merge::snapshot::tests`).

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use zmail_core::{
    AccountSyncSnapshot, MailboxSnapshot, MessageSnapshot, ProtocolKind, ThreadSnapshot,
};
use zmail_security::vault::{KeyId, StoreKey};
use zmail_store::{
    LocalStore,
    merge_profile::{MergePhase, MergeProfile, profile_merge},
};

/// The account's own address.
const OWN_ADDRESS: &str = "imap@example.com";

/// How often the window's stand-in makes a change, unless
/// `ZMAIL_SNAPSHOT_CHANGE_MS` says otherwise (0: no changes, for the
/// write's time alone).
fn change_every() -> Option<Duration> {
    let ms = std::env::var("ZMAIL_SNAPSHOT_CHANGE_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .unwrap_or(10);
    (ms > 0).then(|| Duration::from_millis(ms))
}

/// The messages of conversation `index` as `generation` of the server has
/// them: generation 0 is the first listing, generation 1 the one with
/// changes.
fn conversation(index: usize, generation: usize) -> ThreadSnapshot {
    let messages = if index.is_multiple_of(5) {
        2 + index % 3
    } else {
        1
    };
    let read_flip = generation > 0 && index % 100 == 37;
    let messages: Vec<MessageSnapshot> = (0..messages)
        .map(|part| {
            // Mail arrives about every 30 s, and a listing in the
            // server's order lists it oldest first.
            let at = timestamp(index as u64 * 30 + part as u64);
            MessageSnapshot {
                remote_id: format!("{index}-{part}"),
                identity_email: OWN_ADDRESS.to_owned(),
                sender: format!(
                    "Contact {0} <contact{0}@example.org>",
                    (index * 7 + part) % 2_000
                ),
                reply_to: None,
                recipients: OWN_ADDRESS.to_owned(),
                subject: format!("Conversation {index}"),
                body_preview: format!(
                    "The preview of message {part} of conversation {index}, as the server lists it"
                ),
                body_text: None,
                sanitized_html: None,
                raw_html: None,
                has_remote_content: false,
                is_read: !index.is_multiple_of(3) != read_flip,
                is_flagged: index.is_multiple_of(50),
                received_at: at,
                attachments: Vec::new(),
                headers: Default::default(),
            }
        })
        .collect();
    let newest = messages.last().expect("a message");
    ThreadSnapshot {
        remote_thread_id: format!("thread-{index}"),
        subject: newest.subject.clone(),
        participants: newest.sender.clone(),
        preview: newest.body_preview.clone(),
        is_flagged: messages.iter().any(|message| message.is_flagged),
        has_attachments: false,
        unread_count: messages.iter().filter(|message| !message.is_read).count(),
        latest_message_at: newest.received_at.clone(),
        messages,
    }
}

/// `seconds` after 2020-01-01T00:00:00Z, as the store writes times.
fn timestamp(seconds: u64) -> String {
    // Days to a civil date (Howard Hinnant's algorithm), from 1970.
    let days = (seconds / 86_400) as i64 + 18_262;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let time = seconds % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}+00:00",
        time / 3_600,
        time / 60 % 60,
        time % 60
    )
}

/// The account's `size` conversations as `generation` of the server has
/// them.
fn snapshot(size: usize, generation: usize) -> AccountSyncSnapshot {
    let mut inbox = Vec::new();
    let mut archive = Vec::new();
    let mut sent = Vec::new();
    let new = if generation > 0 { size / 1_000 } else { 0 };
    for index in 0..size + new {
        if generation > 0 && index < size && index % 1_000 == 501 {
            continue;
        }
        let thread = conversation(index, generation);
        match index % 10 {
            0..=4 => inbox.push(thread),
            5..=8 => archive.push(thread),
            _ => sent.push(thread),
        }
    }
    let mailbox = |name: &str, role: &str, threads| MailboxSnapshot {
        name: name.to_owned(),
        role: Some(role.to_owned()),
        threads,
        ..Default::default()
    };
    AccountSyncSnapshot {
        checkpoint: "bench".to_owned(),
        detail: "bench".to_owned(),
        identities: None,
        mailboxes: vec![
            mailbox("INBOX", "inbox", inbox),
            mailbox("Archive", "archive", archive),
            mailbox("Sent", "sent", sent),
        ],
    }
}

/// How one snapshot write went.
struct Row {
    size: String,
    write: &'static str,
    wall: Duration,
    /// How long each of the window's changes made during it took, and
    /// whether it was saved.
    changes: Vec<(Duration, bool)>,
    /// Its write transactions, and the longest.
    profile: MergeProfile,
}

/// Where the window's stand-in runs: a thread of this process (the
/// window beside the sync), or with `ZMAIL_SNAPSHOT_CHANGER=process`
/// another process (a terminal UI beside the window), whose wait for the
/// lock this one cannot see.
fn in_another_process() -> bool {
    std::env::var("ZMAIL_SNAPSHOT_CHANGER").is_ok_and(|changer| changer == "process")
}

/// The benchmark's store key, so that another process can open the
/// store too. Not a secret: it only ever encrypts these stores.
fn bench_key() -> StoreKey {
    StoreKey::from_fixture(KeyId::from_bytes([0x29; 16]), [0x62; 32])
}

/// Makes a change every `every` on `thread_id`, while `writing` says a
/// write is going on, until `done`; returns how long each change made
/// during the write took, and whether it was saved. A change that waited
/// out the busy timeout fails with "database is locked"; it is counted,
/// as the window would report it.
fn make_changes(
    store: &LocalStore,
    thread_id: i64,
    every: Duration,
    writing: impl Fn() -> bool,
    done: impl Fn() -> bool,
) -> Vec<(Duration, bool)> {
    let mut changes = Vec::new();
    let mut read = false;
    while !done() {
        std::thread::sleep(every);
        read = !read;
        let during = writing();
        let started = Instant::now();
        let saved = store.set_thread_read(thread_id, read).is_ok();
        if during || !saved {
            changes.push((started.elapsed(), saved));
        }
    }
    changes
}

/// The other process of `ZMAIL_SNAPSHOT_CHANGER=process`: opens the store
/// named in `ZMAIL_SNAPSHOT_CHILD` (`path;thread id;ms;folder`), makes
/// changes while the file `writing` is in the folder, until the file
/// `done` is, and prints each as microseconds and whether it was saved.
fn child(spec: &str) {
    let parts: Vec<&str> = spec.split(';').collect();
    let store = LocalStore::open(parts[0], bench_key()).expect("the store opens");
    let thread_id: i64 = parts[1].parse().expect("a thread id");
    let every = Duration::from_millis(parts[2].parse().expect("an interval"));
    let folder = std::path::PathBuf::from(parts[3]);
    std::fs::write(folder.join("ready"), "").expect("ready");
    let changes = make_changes(
        &store,
        thread_id,
        every,
        || folder.join("writing").exists(),
        || folder.join("done").exists(),
    );
    for (took, saved) in changes {
        println!("{} {saved}", took.as_micros());
    }
}

/// Writes `snapshot` while a thread or another process makes a window
/// change every [`change_every`] on `thread_id` (another account's
/// conversation).
fn write_with_changes(
    store: &LocalStore,
    account_id: i64,
    snapshot: &AccountSyncSnapshot,
    thread_id: i64,
) -> (Duration, Vec<(Duration, bool)>, MergeProfile) {
    let write = || {
        let started = Instant::now();
        let (result, profile) =
            profile_merge(|| store.replace_account_snapshot(account_id, snapshot));
        let wall = started.elapsed();
        result.expect("the snapshot applies");
        (wall, profile)
    };
    let Some(every) = change_every() else {
        let (wall, profile) = write();
        return (wall, Vec::new(), profile);
    };
    if in_another_process() {
        let folder = store.path().with_extension("changer");
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("the changer's folder");
        let child = std::process::Command::new(std::env::current_exe().expect("this bench"))
            .arg("--bench")
            .env(
                "ZMAIL_SNAPSHOT_CHILD",
                format!(
                    "{};{thread_id};{};{}",
                    store.path().display(),
                    every.as_millis(),
                    folder.display()
                ),
            )
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("the changer starts");
        while !folder.join("ready").exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::write(folder.join("writing"), "").expect("writing");
        std::thread::sleep(2 * every);
        let (wall, profile) = write();
        std::fs::remove_file(folder.join("writing")).expect("written");
        std::fs::write(folder.join("done"), "").expect("done");
        let output = child.wait_with_output().expect("the changer finishes");
        let changes = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let (micros, saved) = line.split_once(' ')?;
                Some((Duration::from_micros(micros.parse().ok()?), saved == "true"))
            })
            .collect();
        let _ = std::fs::remove_dir_all(&folder);
        return (wall, changes, profile);
    }
    let writing = AtomicBool::new(true);
    std::thread::scope(|scope| {
        let changer = scope.spawn(|| {
            make_changes(
                store,
                thread_id,
                every,
                || writing.load(Ordering::Relaxed),
                || !writing.load(Ordering::Relaxed),
            )
        });
        // Let the changer start.
        std::thread::sleep(2 * every);
        let (wall, profile) = write();
        writing.store(false, Ordering::Relaxed);
        (wall, changer.join().expect("the changer finishes"), profile)
    })
}

/// The machine's load average over 1, 5 and 15 minutes (Linux).
fn load_average() -> String {
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .map(|text| {
            text.split_whitespace()
                .take(3)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_else(|| "unknown".to_owned())
}

fn millis(duration: Duration) -> String {
    let ms = duration.as_secs_f64() * 1_000.0;
    if ms >= 100.0 {
        format!("{ms:.0}")
    } else if ms >= 1.0 {
        format!("{ms:.1}")
    } else {
        format!("{ms:.2}")
    }
}

fn thousands(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn main() {
    // `cargo bench` passes `--bench`; `cargo test --benches` runs this
    // without it, and then there is nothing to check.
    if !std::env::args().any(|arg| arg == "--bench") {
        return;
    }
    if let Ok(spec) = std::env::var("ZMAIL_SNAPSHOT_CHILD") {
        child(&spec);
        return;
    }
    let sizes: Vec<usize> = std::env::var("ZMAIL_SNAPSHOT_SIZES")
        .unwrap_or_else(|_| "10000,100000".to_owned())
        .split(',')
        .filter_map(|size| size.trim().parse().ok())
        .collect();

    let mut rows = Vec::new();
    for size in sizes {
        let folder = std::env::temp_dir().join(format!(
            "zmail-snapshot-bench-{}-{size}",
            std::process::id()
        ));
        let store =
            LocalStore::open(folder.join("store.sqlite3"), bench_key()).expect("store should open");
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        // The conversation the window's stand-in changes, in another
        // account.
        let other = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        store
            .replace_account_snapshot(other, &snapshot(1, 0))
            .expect("the other account syncs");
        let inbox = store
            .mailbox_id_by_role(other, "inbox")
            .expect("lookup")
            .expect("inbox");
        let thread_id = store.list_threads(inbox, 0..1).expect("threads")[0].id;

        let label = thousands(size);
        let base = snapshot(size, 0);
        let (wall, changes, profile) = write_with_changes(&store, account_id, &base, thread_id);
        rows.push(Row {
            size: label.clone(),
            write: "first sync",
            wall,
            changes,
            profile,
        });
        let (wall, changes, profile) = write_with_changes(&store, account_id, &base, thread_id);
        rows.push(Row {
            size: label.clone(),
            write: "nothing changed",
            wall,
            changes,
            profile,
        });
        drop(base);
        let changed = snapshot(size, 1);
        let (wall, changes, profile) = write_with_changes(&store, account_id, &changed, thread_id);
        rows.push(Row {
            size: label,
            write: "1% read changed, 0.1% gone, 0.1% new",
            wall,
            changes,
            profile,
        });
        let stats = store.stats().expect("stats");
        eprintln!(
            "{} conversations: {} threads, {} messages; load average {}",
            thousands(size),
            thousands(stats.thread_count),
            thousands(stats.message_count),
            load_average()
        );
        drop(store);
        let _ = std::fs::remove_dir_all(&folder);
    }

    println!("\n### Where the time goes (ms)\n");
    print!("| Conversations | snapshot |");
    for phase in MergePhase::ALL {
        print!(" {} |", phase.name());
    }
    println!(" other |");
    println!("|---|---|{}", "---|".repeat(MergePhase::ALL.len() + 1));
    for row in &rows {
        print!("| {} | {} |", row.size, row.write);
        for phase in MergePhase::ALL {
            print!(" {} |", millis(row.profile.phase(phase)));
        }
        println!(
            " {} |",
            millis(row.wall.saturating_sub(row.profile.total()))
        );
    }

    match change_every() {
        Some(every) => println!(
            "\n### `replace_account_snapshot`, and a window change every {} ms meanwhile{}\n",
            every.as_millis(),
            if in_another_process() {
                ", from another process"
            } else {
                ""
            }
        ),
        None => println!("\n### `replace_account_snapshot`, alone\n"),
    }
    println!(
        "| Conversations | snapshot | write (ms) | transactions | longest transaction (ms) | its commit (ms) | lock-taking checkpoints, longest (ms) | window changes | failed (locked) | longest change (ms) | 99th percentile (ms) | median change (ms) |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|");
    for row in rows {
        let failed = row.changes.iter().filter(|(_, saved)| !saved).count();
        let mut changes: Vec<Duration> = row.changes.iter().map(|(time, _)| *time).collect();
        changes.sort();
        let longest = changes.last().copied().unwrap_or_default();
        let median = changes.get(changes.len() / 2).copied().unwrap_or_default();
        let p99 = changes
            .get((changes.len() * 99 / 100).min(changes.len().saturating_sub(1)))
            .copied()
            .unwrap_or_default();
        println!(
            "| {} | {} | {} | {} | {} | {} | {}, {} | {} | {} | {} | {} | {} |",
            row.size,
            row.write,
            millis(row.wall),
            row.profile.transactions(),
            millis(row.profile.longest_transaction()),
            millis(row.profile.longest_transaction_commit()),
            row.profile.restarts().0,
            millis(row.profile.restarts().1),
            changes.len(),
            failed,
            millis(longest),
            millis(p99),
            millis(median),
        );
    }
}
