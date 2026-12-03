//! What it costs to write one stretch of a Proton account's older mail
//! into mirrors of different sizes (#478), phase by phase.
//!
//! ```sh
//! cargo bench -p zmail-store --bench backfill
//! ZMAIL_BACKFILL_SIZES=10000,100000,1000000 cargo bench -p zmail-store --bench backfill
//! ```
//!
//! The mirror is a synthetic account shaped like a Proton mailbox
//! (`zmail_test_support::proton_mirror_stretch`) in an encrypted store on
//! disk. It is grown to each size in turn; at each size three stretches
//! of 1,024 messages are merged as the backfill merges them, then one is
//! written as a relist delta that changes nothing, and one as a delta of
//! mail the mirror does not hold. The store's other calls of one backfill
//! sync (status, progress, checkpoints) are timed together. Up to
//! 100,000 messages the whole mirror plus one new message is also written
//! as a full snapshot, the way IMAP and JMAP syncs write. Then the changes
//! that take mail out of what the address history counts (#629): a
//! conversation deleted for good from the Trash, one moved into Spam and
//! back out, each followed by the next stretch, a delta of one message
//! deleted on the server, and an address added to the account, after which
//! the next stretch still rebuilds the history (as the first sync after
//! an upgrade does). Then a send that stops without being sent after its
//! Sent copy synced, and its retry. Last, at the largest size, the
//! account sends more and more mail from this device
//! (`ZMAIL_BACKFILL_SENT_DRAFTS`, by default 0, 1,000 and 10,000 drafts
//! sent in all), and three stretches are merged at each count (#709):
//! the address history asks of every message row a stretch adds whether
//! it was sent from here. The tables are Markdown, for
//! `docs/performance.md`. Not part of CI: the scaling guard that is lives
//! in the store's tests (`merge::incremental_tests`).
//!
//! ```sh
//! ZMAIL_BACKFILL_SIZES=100000 ZMAIL_BACKFILL_SENT_DRAFTS=0,1000,10000 \
//!     cargo bench -p zmail-store --bench backfill
//! ```

use std::time::{Duration, Instant};

use zmail_core::{ProtocolKind, SyncPhase};
use zmail_store::{
    LocalStore,
    merge_profile::{MergePhase, MergeProfile, profile_merge},
};
use zmail_test_support::{PROTON_STRETCH_MESSAGES, proton_mirror_relist, proton_mirror_stretch};

/// The demo Proton account's primary identity.
const OWN_ADDRESS: &str = "private1@proton.zmail.dev";

/// Messages merged at a time while growing the mirror between sizes.
const SEED_CHUNK: usize = 20 * PROTON_STRETCH_MESSAGES;

/// Stretches merged at each size; the table shows their median.
const SAMPLES: usize = 3;

/// The largest mirror also written as one full snapshot, which has to be
/// built in memory.
const FULL_SNAPSHOT_LIMIT: usize = 100_000;

/// The store calls of one backfill sync besides the write of its stretch
/// (`zmail-sync`'s `run_single_sync` and `sync_proton_mail`).
fn sync_bookkeeping(store: &LocalStore, account_id: i64) {
    let checked = "bookkeeping should succeed";
    store
        .begin_sync_attempt(account_id, SyncPhase::Connecting, "Connecting")
        .expect(checked);
    store.sync_target(account_id).expect(checked);
    store.list_pending_ops(account_id).expect(checked);
    store
        .begin_sync_attempt(account_id, SyncPhase::Discovering, "Discovering")
        .expect(checked);
    store.list_mailboxes(account_id).expect(checked);
    store
        .record_sync_checkpoint(account_id, "checkpoint")
        .expect(checked);
    for page in 0..8 {
        store
            .record_sync_progress(account_id, format!("Fetched page {page}"))
            .expect(checked);
    }
    store
        .begin_sync_attempt(account_id, SyncPhase::Syncing, "Writing")
        .expect(checked);
    store
        .record_sync_checkpoint(account_id, "checkpoint")
        .expect(checked);
    store
        .record_sync_success(account_id, "Fetched", "checkpoint")
        .expect(checked);
    store.account_disk_budget_bytes(account_id).expect(checked);
}

struct Row {
    label: String,
    wall: Duration,
    profile: MergeProfile,
}

/// A change that takes mail out of what the address history counts, and
/// the stretch written after it (#629).
struct Removal {
    label: String,
    change: &'static str,
    /// The change itself, as the window makes it.
    wall: Duration,
    /// The next stretch, which used to rebuild the history the change
    /// left stale.
    next: Duration,
    next_profile: MergeProfile,
}

fn median(mut samples: Vec<(Duration, MergeProfile)>) -> (Duration, MergeProfile) {
    samples.sort_by_key(|(wall, _)| *wall);
    samples[samples.len() / 2]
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

fn print_table(title: &str, rows: &[Row]) {
    println!("\n### {title}\n");
    print!("| Mirror |");
    for phase in MergePhase::ALL {
        print!(" {} |", phase.name());
    }
    println!(" other | total (ms) |");
    println!("|---|{}", "---|".repeat(MergePhase::ALL.len() + 2));
    for row in rows {
        print!("| {} |", row.label);
        for phase in MergePhase::ALL {
            print!(" {} |", millis(row.profile.phase(phase)));
        }
        println!(
            " {} | {} |",
            millis(row.wall.saturating_sub(row.profile.total())),
            millis(row.wall)
        );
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
    let sizes: Vec<usize> = std::env::var("ZMAIL_BACKFILL_SIZES")
        .unwrap_or_else(|_| "10000,100000".to_owned())
        .split(',')
        .filter_map(|size| size.trim().parse().ok())
        .collect();

    let store = LocalStore::open_ephemeral().expect("store should open");
    let account_id = store
        .create_demo_account(ProtocolKind::Proton)
        .expect("account should be created");

    let mut merged = Vec::new();
    let mut relisted_same = Vec::new();
    let mut relisted_new = Vec::new();
    let mut replaced = Vec::new();
    let mut bookkeeping = Vec::new();
    let mut removals = Vec::new();
    let mut held = 0usize;
    let mut largest = String::new();
    for size in sizes {
        let seeding = Instant::now();
        while held < size {
            let end = size.min(held + SEED_CHUNK);
            store
                .merge_account_snapshot(account_id, &proton_mirror_stretch(OWN_ADDRESS, held..end))
                .expect("the mirror should grow");
            held = end;
        }
        let stats = store.stats().expect("stats");
        eprintln!(
            "mirror of {} messages ({} message rows, {} threads) ready after {:.1} s",
            thousands(held),
            thousands(stats.message_count),
            thousands(stats.thread_count),
            seeding.elapsed().as_secs_f64()
        );
        let label = thousands(size);
        largest = label.clone();

        let mut samples = Vec::new();
        for _ in 0..SAMPLES {
            let stretch = proton_mirror_stretch(OWN_ADDRESS, held..held + PROTON_STRETCH_MESSAGES);
            let started = Instant::now();
            let (result, profile) =
                profile_merge(|| store.merge_account_snapshot(account_id, &stretch));
            samples.push((started.elapsed(), profile));
            result.expect("the stretch should merge");
            held += PROTON_STRETCH_MESSAGES;
        }
        let (wall, profile) = median(samples);
        merged.push(Row {
            label: label.clone(),
            wall,
            profile,
        });

        // A relist of mail the mirror holds unchanged, as after a refresh
        // request.
        let delta = proton_mirror_relist(OWN_ADDRESS, held - PROTON_STRETCH_MESSAGES..held);
        let started = Instant::now();
        let (result, profile) = profile_merge(|| store.apply_mail_delta(account_id, &delta));
        let wall = started.elapsed();
        assert!(result.expect("the delta should apply").is_empty());
        relisted_same.push(Row {
            label: label.clone(),
            wall,
            profile,
        });

        // A delta of mail the mirror does not hold: a relist that has
        // passed where the backfill stopped.
        let delta = proton_mirror_relist(OWN_ADDRESS, held..held + PROTON_STRETCH_MESSAGES);
        let started = Instant::now();
        let (result, profile) = profile_merge(|| store.apply_mail_delta(account_id, &delta));
        let wall = started.elapsed();
        assert_eq!(
            result.expect("the delta should apply").len(),
            PROTON_STRETCH_MESSAGES
        );
        held += PROTON_STRETCH_MESSAGES;
        relisted_new.push(Row {
            label: label.clone(),
            wall,
            profile,
        });

        let started = Instant::now();
        sync_bookkeeping(&store, account_id);
        bookkeeping.push((label.clone(), started.elapsed()));

        held = measure_removals(&store, account_id, held, &label, &mut removals);
        held = measure_failed_send(&store, account_id, held, &label, &mut removals);

        if held <= FULL_SNAPSHOT_LIMIT + 5 * PROTON_STRETCH_MESSAGES {
            let snapshot = proton_mirror_stretch(OWN_ADDRESS, 0..held + 1);
            let started = Instant::now();
            let (result, profile) =
                profile_merge(|| store.replace_account_snapshot(account_id, &snapshot));
            let wall = started.elapsed();
            result.expect("the snapshot should apply");
            held += 1;
            replaced.push(Row {
                label,
                wall,
                profile,
            });
        }
    }

    let sent_counts: Vec<usize> = std::env::var("ZMAIL_BACKFILL_SENT_DRAFTS")
        .unwrap_or_else(|_| "0,1000,10000".to_owned())
        .split(',')
        .filter_map(|count| count.trim().parse().ok())
        .collect();
    let mut sent_rows = Vec::new();
    let mut sends = Vec::new();
    let mut sent = 0;
    for target in sent_counts {
        let started = Instant::now();
        let mut recorded = Vec::new();
        while sent < target {
            recorded.push(send_one(&store, account_id, sent));
            sent += 1;
        }
        if !recorded.is_empty() {
            recorded.sort();
            eprintln!(
                "{} drafts sent in all after {:.1} s",
                thousands(sent),
                started.elapsed().as_secs_f64()
            );
            sends.push((thousands(sent), recorded[recorded.len() / 2]));
        }
        let mut samples = Vec::new();
        for _ in 0..SAMPLES {
            let stretch = proton_mirror_stretch(OWN_ADDRESS, held..held + PROTON_STRETCH_MESSAGES);
            let started = Instant::now();
            let (result, profile) =
                profile_merge(|| store.merge_account_snapshot(account_id, &stretch));
            samples.push((started.elapsed(), profile));
            result.expect("the stretch should merge");
            held += PROTON_STRETCH_MESSAGES;
        }
        let (wall, profile) = median(samples);
        sent_rows.push(Row {
            label: format!("{largest}, {} drafts sent", thousands(sent)),
            wall,
            profile,
        });
    }

    print_table(
        "`merge_account_snapshot`, one stretch of 1,024 new messages (median of 3)",
        &merged,
    );
    print_table(
        "`apply_mail_delta`, 1,024 messages the mirror already holds, unchanged",
        &relisted_same,
    );
    print_table(
        "`apply_mail_delta`, 1,024 messages new to the mirror",
        &relisted_new,
    );
    print_table(
        "`replace_account_snapshot`, the whole mirror and one new message",
        &replaced,
    );
    println!(
        "\n### Changes that take mail out of the address history, and the stretch after each\n"
    );
    println!(
        "| Mirror | change | the change (ms) | next stretch: address history (ms) | next stretch: total (ms) |"
    );
    println!("|---|---|---|---|---|");
    for removal in &removals {
        println!(
            "| {} | {} | {} | {} | {} |",
            removal.label,
            removal.change,
            millis(removal.wall),
            millis(removal.next_profile.phase(MergePhase::AddressHistory)),
            millis(removal.next),
        );
    }
    print_table(
        "`merge_account_snapshot`, one stretch of 1,024 new messages, with drafts sent from this device (median of 3)",
        &sent_rows,
    );
    println!(
        "\n### Recording one send from the outbox (median of those sent to reach the count)\n"
    );
    println!("| Drafts sent in all | `record_outbox_sent` (ms) |\n|---|---|");
    for (label, wall) in sends {
        println!("| {label} | {} |", millis(wall));
    }
    println!("\n### The other store calls of one backfill sync\n");
    println!("| Mirror | total (ms) |\n|---|---|");
    for (label, wall) in bookkeeping {
        println!("| {label} | {} |", millis(wall));
    }
}

/// One of the changes [`measure_removals`] times.
type Change<'a> = Box<dyn Fn() + 'a>;

/// Times each change of #629 and the stretch written after it, and returns
/// the positions now held. The conversations are taken from the top of
/// their mailboxes, so each change takes the newest use of its addresses.
fn measure_removals(
    store: &LocalStore,
    account_id: i64,
    mut held: usize,
    label: &str,
    removals: &mut Vec<Removal>,
) -> usize {
    let role = |role: &str| {
        store
            .mailbox_id_by_role(account_id, role)
            .expect("the mailbox lookup works")
            .expect("the mailbox exists")
    };
    let (inbox, trash, spam) = (role("inbox"), role("trash"), role("junk"));
    let top = |mailbox: i64| {
        store
            .list_threads(mailbox, 0..1)
            .expect("the mailbox lists")
            .first()
            .expect("the mailbox holds mail")
            .id
    };
    let moved = top(inbox);
    let deleted = format!("proton-message-{}", held / 2);
    let changes: [(&'static str, Change<'_>); 5] = [
        (
            "a conversation deleted for good from the Trash",
            Box::new(move || store.delete_thread(top(trash)).expect("delete works")),
        ),
        (
            "a conversation moved into Spam",
            Box::new(move || store.move_thread(moved, spam).expect("move works")),
        ),
        (
            "the same conversation moved back out of Spam",
            Box::new(move || store.move_thread(moved, inbox).expect("move works")),
        ),
        (
            "`apply_mail_delta`, one message deleted on the server",
            Box::new(move || {
                let delta = zmail_core::MailDelta {
                    message_ids: vec![deleted.clone()],
                    ..zmail_core::MailDelta::default()
                };
                store.apply_mail_delta(account_id, &delta).expect("delta");
            }),
        ),
        (
            "an address added to the account, which still rebuilds",
            Box::new(move || {
                store
                    .add_identity(
                        account_id,
                        &format!("alias-{held}@proton.zmail.dev"),
                        &zmail_core::identity_sync::IdentityValues {
                            name: "Alias".to_owned(),
                            reply_to: String::new(),
                            signature: String::new(),
                        },
                    )
                    .expect("the identity is added");
            }),
        ),
    ];
    for (change, run) in changes {
        let started = Instant::now();
        run();
        let wall = started.elapsed();
        let stretch = proton_mirror_stretch(OWN_ADDRESS, held..held + PROTON_STRETCH_MESSAGES);
        let started = Instant::now();
        let (result, next_profile) =
            profile_merge(|| store.merge_account_snapshot(account_id, &stretch));
        let next = started.elapsed();
        result.expect("the stretch should merge");
        held += PROTON_STRETCH_MESSAGES;
        removals.push(Removal {
            label: label.to_owned(),
            change,
            wall,
            next,
            next_profile,
        });
    }
    held
}

/// Times a send that stops without being sent after its Sent copy has
/// synced, and its retry, each with the stretch written after it, and
/// returns the positions now held. While the draft was sending its copy
/// counted nothing; once it has stopped, the copy counts as any other
/// mail, and the retry takes it away again (#629).
fn measure_failed_send(
    store: &LocalStore,
    account_id: i64,
    mut held: usize,
    label: &str,
    removals: &mut Vec<Removal>,
) -> usize {
    let identity_id = store.list_identities(account_id).expect("identities")[0].id;
    let draft_id = store
        .create_draft(&zmail_core::NewDraft {
            account_id,
            identity_id,
            to: vec![format!("Dana Scully <dana-{held}@example.gov>")],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Files".to_owned(),
            body: "Attached.".to_owned(),
            threading: Default::default(),
        })
        .expect("the draft is created");
    store.queue_draft(draft_id).expect("the draft is queued");
    let job = store
        .claim_due_outbox_job(Some(account_id))
        .expect("the claim works")
        .expect("the job is due");
    let mut copy = zmail_core::MessageSnapshot {
        remote_id: format!("sent-copy-{held}"),
        identity_email: OWN_ADDRESS.to_owned(),
        sender: format!("Private Desk <{OWN_ADDRESS}>"),
        reply_to: None,
        recipients: format!("Dana Scully <dana-{held}@example.gov>"),
        subject: "Files".to_owned(),
        body_preview: String::new(),
        body_text: None,
        sanitized_html: None,
        raw_html: None,
        has_remote_content: false,
        is_read: true,
        is_flagged: false,
        received_at: "2026-11-30T09:00:00+00:00".to_owned(),
        attachments: Vec::new(),
        headers: Default::default(),
    };
    copy.headers.captured = true;
    copy.headers.message_id = job.message.message_id.clone();
    let sent = zmail_core::MailboxSnapshot {
        name: "Sent".to_owned(),
        role: Some("sent".to_owned()),
        threads: vec![zmail_core::ThreadSnapshot {
            remote_thread_id: format!("sent-copy-{held}"),
            subject: copy.subject.clone(),
            participants: copy.sender.clone(),
            preview: String::new(),
            is_flagged: false,
            has_attachments: false,
            unread_count: 0,
            latest_message_at: copy.received_at.clone(),
            messages: vec![copy],
        }],
        ..zmail_core::MailboxSnapshot::default()
    };
    store
        .merge_account_snapshot(
            account_id,
            &zmail_core::AccountSyncSnapshot {
                checkpoint: "checkpoint".to_owned(),
                detail: "detail".to_owned(),
                identities: None,
                mailboxes: vec![sent],
            },
        )
        .expect("the copy syncs");

    let changes: [(&'static str, Change<'_>); 2] = [
        (
            "a send that stopped without being sent, its copy synced",
            Box::new(move || {
                store
                    .record_outbox_failure(job.job_id, "refused")
                    .expect("the failure is recorded");
            }),
        ),
        (
            "the same send retried and claimed again",
            Box::new(move || {
                store.retry_outbox_job(job.job_id).expect("the retry works");
                store
                    .claim_due_outbox_job(Some(account_id))
                    .expect("the claim works")
                    .expect("the job is due");
            }),
        ),
    ];
    for (change, run) in changes {
        let started = Instant::now();
        run();
        let wall = started.elapsed();
        let stretch = proton_mirror_stretch(OWN_ADDRESS, held..held + PROTON_STRETCH_MESSAGES);
        let started = Instant::now();
        let (result, next_profile) =
            profile_merge(|| store.merge_account_snapshot(account_id, &stretch));
        let next = started.elapsed();
        result.expect("the stretch should merge");
        held += PROTON_STRETCH_MESSAGES;
        removals.push(Removal {
            label: label.to_owned(),
            change,
            wall,
            next,
            next_profile,
        });
    }
    store
        .record_outbox_sent(job.job_id)
        .expect("the send is recorded");
    held
}

/// Sends draft number `n` from the outbox, to one of fifty people, and
/// returns how long recording its delivery took.
fn send_one(store: &LocalStore, account_id: i64, n: usize) -> Duration {
    let identity_id = store.list_identities(account_id).expect("identities")[0].id;
    let person = n % 50;
    let draft_id = store
        .create_draft(&zmail_core::NewDraft {
            account_id,
            identity_id,
            to: vec![format!("Contact {person} <contact-{person}@example.org>")],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: format!("Sent {n}"),
            body: "Sent from here.".to_owned(),
            threading: Default::default(),
        })
        .expect("the draft is created");
    store.queue_draft(draft_id).expect("the draft is queued");
    let job = store
        .claim_due_outbox_job(Some(account_id))
        .expect("the claim works")
        .expect("the job is due");
    let started = Instant::now();
    store
        .record_outbox_sent(job.job_id)
        .expect("the send is recorded");
    started.elapsed()
}
