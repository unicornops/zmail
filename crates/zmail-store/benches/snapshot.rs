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
//! store on disk, one after the other: the first sync into an empty
//! mirror, the same snapshot again (a sync that finds nothing new), and
//! one in which 1% of the conversations changed in whether they are read,
//! 0.1% are gone and 0.1% are new.
//!
//! While each is written, another thread makes a change every 10 ms the
//! way the window does (marking a conversation of another account read or
//! unread, which takes the write lock) and records how long each took.
//! Its longest wait is what a window action can freeze for.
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

/// Writes `snapshot` while another thread makes a window change every
/// [`change_every`] on `thread_id` (another account's conversation).
fn write_with_changes(
    store: &LocalStore,
    account_id: i64,
    snapshot: &AccountSyncSnapshot,
    thread_id: i64,
) -> (Duration, Vec<(Duration, bool)>, MergeProfile) {
    let writing = AtomicBool::new(true);
    let every = change_every();
    std::thread::scope(|scope| {
        let changer = scope.spawn(|| {
            let mut changes = Vec::new();
            let mut read = false;
            let Some(every) = every else {
                return changes;
            };
            while writing.load(Ordering::Relaxed) {
                std::thread::sleep(every);
                read = !read;
                let during = writing.load(Ordering::Relaxed);
                let started = Instant::now();
                // A change that waited out the busy timeout fails with
                // "database is locked"; it is counted, as the window
                // would report it.
                let saved = store.set_thread_read(thread_id, read).is_ok();
                if during || !saved {
                    changes.push((started.elapsed(), saved));
                }
            }
            changes
        });
        // Let the changer start.
        if let Some(every) = every {
            std::thread::sleep(2 * every);
        }
        let started = Instant::now();
        let (result, profile) =
            profile_merge(|| store.replace_account_snapshot(account_id, snapshot));
        let wall = started.elapsed();
        writing.store(false, Ordering::Relaxed);
        result.expect("the snapshot applies");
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
    let sizes: Vec<usize> = std::env::var("ZMAIL_SNAPSHOT_SIZES")
        .unwrap_or_else(|_| "10000,100000".to_owned())
        .split(',')
        .filter_map(|size| size.trim().parse().ok())
        .collect();

    let mut rows = Vec::new();
    for size in sizes {
        let store = LocalStore::open_ephemeral().expect("store should open");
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
            "\n### `replace_account_snapshot`, and a window change every {} ms meanwhile\n",
            every.as_millis()
        ),
        None => println!("\n### `replace_account_snapshot`, alone\n"),
    }
    println!(
        "| Conversations | snapshot | write (ms) | transactions | longest transaction (ms) | window changes | failed (locked) | longest change (ms) | median change (ms) |"
    );
    println!("|---|---|---|---|---|---|---|---|---|");
    for row in rows {
        let failed = row.changes.iter().filter(|(_, saved)| !saved).count();
        let mut changes: Vec<Duration> = row.changes.iter().map(|(time, _)| *time).collect();
        changes.sort();
        let longest = changes.last().copied().unwrap_or_default();
        let median = changes.get(changes.len() / 2).copied().unwrap_or_default();
        println!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            row.size,
            row.write,
            millis(row.wall),
            row.profile.transactions(),
            millis(row.profile.longest_transaction()),
            changes.len(),
            failed,
            millis(longest),
            millis(median),
        );
    }
}
