//! A full snapshot written in short transactions (#629): what the other
//! writers see between them, a change the user makes meanwhile, and the
//! work one transaction does. That a chunked snapshot gives exactly the
//! store one transaction gives, after interruptions too, is checked by
//! `incremental_tests::any_sequence_of_writes_matches_counting_and_rebuilding_every_time`.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

use rusqlite::params;
use zmail_core::{
    AccountSyncSnapshot, MailboxSnapshot, MessageSnapshot, ProtocolKind, ThreadSnapshot,
};

use super::{CHUNK_EVENTS, CHUNK_ROWS_FOR_TESTS, ChunkEvent, YIELDS_IN_TESTS};
use crate::{
    LocalStore,
    merge::incremental_tests::{Mirror, Outbox, Random, Write, mailboxes_of, next_write, snapshot},
};

/// Runs `write` with `hook` told of each transaction of the snapshots it
/// writes on this thread.
fn with_chunk_events<T>(
    hook: impl FnMut(ChunkEvent) -> anyhow::Result<()> + 'static,
    write: impl FnOnce() -> T,
) -> T {
    CHUNK_EVENTS.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    let result = write();
    CHUNK_EVENTS.with(|slot| *slot.borrow_mut() = None);
    result
}

/// The stored thread of `conversation` in `mailbox`, if any.
fn thread_of(
    store: &LocalStore,
    account_id: i64,
    mailbox: &str,
    conversation: &str,
) -> Option<i64> {
    let conn = store.connection().expect("connection");
    conn.query_row(
        "SELECT threads.id FROM threads JOIN mailboxes ON mailboxes.id = threads.mailbox_id \
         WHERE mailboxes.account_id = ?1 AND mailboxes.name = ?2 \
           AND threads.remote_thread_id = ?3 ORDER BY threads.id LIMIT 1",
        params![account_id, mailbox, conversation],
        |row| row.get(0),
    )
    .ok()
}

/// Makes a change as the window does: `write` is one of the user's.
fn user_write(store: &LocalStore, account_id: i64, write: &Write) {
    match write {
        Write::Delete(mailbox, conversation) => {
            if let Some(thread_id) = thread_of(store, account_id, mailbox, conversation) {
                store.delete_thread(thread_id).expect("delete");
            }
        }
        Write::Move(mailbox, conversation, to) => {
            let destination = store
                .list_mailboxes(account_id)
                .expect("mailboxes")
                .into_iter()
                .find(|stored| stored.name == *to)
                .map(|stored| stored.id);
            if let (Some(thread_id), Some(destination)) = (
                thread_of(store, account_id, mailbox, conversation),
                destination,
            ) {
                store.move_thread(thread_id, destination).expect("move");
            }
        }
        Write::Read(mailbox, conversation, read) => {
            if let Some(thread_id) = thread_of(store, account_id, mailbox, conversation) {
                store.set_thread_read(thread_id, *read).expect("read");
            }
        }
        _ => unreachable!("only the user's writes"),
    }
}

/// The mailboxes holding `conversation`, by name, once each it is there.
fn places(mirror: &Mirror, conversation: &str) -> Vec<String> {
    let marker = format!("|{conversation}|");
    mirror
        .dump()
        .into_iter()
        .filter(|row| row.starts_with("thread|") && row.contains(&marker))
        .map(|row| row.split('|').nth(1).unwrap_or_default().to_owned())
        .collect()
}

/// `dump` without the rows of `conversation` and those that add it up
/// (mailbox counters, the address history).
fn without(dump: Vec<String>, conversation: &str) -> Vec<String> {
    let marker = format!("|{conversation}|");
    dump.into_iter()
        .filter(|row| {
            !((row.starts_with("thread|") || row.starts_with("message|")) && row.contains(&marker))
                && !row.starts_with("mailbox|")
                && !row.starts_with("history|")
                && !row.starts_with("times|")
        })
        .collect()
}

/// What a reader sees between two transactions is a mirror of its own:
/// each mailbox's counters are its threads counted, and the address
/// history is what a rebuild from those threads gives.
fn assert_consistent(view: &Mirror, context: &str) {
    assert_eq!(view.counters(), view.counted(), "counters, {context}");
    assert_eq!(
        view.history(),
        view.rebuilt_history_unkept(),
        "address history, {context}"
    );
}

/// The user changes a conversation (marks it read, moves it, deletes it)
/// between two transactions of a full snapshot, at a random point of it,
/// over random sequences of writes. After every transaction the mirror is
/// consistent. The result is what the snapshot then the change gives, or
/// the change then the snapshot, written in one transaction each, except
/// that a conversation the user moved or deleted before the snapshot
/// reached it keeps what it held: the snapshot, read from the server
/// before the change, neither writes it back where it was nor removes it
/// from where the user put it, so it is in the same places as after the
/// snapshot then the change. The next sync brings every store to the
/// same state.
#[test]
fn a_change_made_between_transactions_stands() {
    let mut outcomes: BTreeMap<&str, usize> = BTreeMap::new();
    let mut during = 0;
    for seed in 0..6 {
        let mut random = Random(seed * 104_729 + 7);
        let mut server = BTreeMap::new();
        let mut listed = BTreeSet::new();
        let mut next_number = 0;
        let mut outbox = Outbox::default();
        // A random session with a full resync of what has been listed
        // after every fourth write.
        let mut writes: Vec<Write> = Vec::new();
        for step in 0..32 {
            writes.push(next_write(
                &mut random,
                &mut server,
                &mut listed,
                &mut next_number,
                &mut outbox,
            ));
            if step % 4 == 3 {
                writes.push(Write::Replace(snapshot(mailboxes_of(
                    server.iter().filter(|(id, _)| listed.contains(*id)),
                ))));
            }
        }
        for (at, write) in writes.iter().enumerate() {
            let Write::Replace(snapshot) = write else {
                continue;
            };
            // Each user change, at a random transaction.
            let conversation = format!("c{}", random.below(12));
            let mailbox = ["All Mail", "INBOX", "Archive", "Labels/Later"][random.below(4)];
            let change = match random.below(3) {
                0 => Write::Read(mailbox, conversation.clone(), random.chance(50)),
                1 => Write::Move(mailbox, conversation.clone(), "Archive"),
                _ => Write::Delete(mailbox, conversation.clone()),
            };
            let after = 1 + random.below(8);

            let mut worlds: Vec<Mirror> = (0..3).map(|_| Mirror::new(false)).collect();
            for world in &mut worlds {
                for earlier in &writes[..at] {
                    world.apply(earlier);
                }
            }
            let [chunked, snapshot_first, change_first] = &mut worlds[..] else {
                unreachable!("three worlds");
            };
            snapshot_first.single_transaction = true;
            change_first.single_transaction = true;
            let context = format!("seed {seed} write {at}");

            // The snapshot in transactions of five rows, the change after
            // transaction `after`, and a look after every one.
            let store = chunked.store.clone();
            let account_id = chunked.account_id;
            let committed = Arc::new(AtomicU64::new(0));
            let hook_committed = committed.clone();
            let hook_context = context.clone();
            let hook_change = match &change {
                Write::Read(mailbox, conversation, read) => {
                    Write::Read(mailbox, conversation.clone(), *read)
                }
                Write::Move(mailbox, conversation, to) => {
                    Write::Move(mailbox, conversation.clone(), to)
                }
                Write::Delete(mailbox, conversation) => {
                    Write::Delete(mailbox, conversation.clone())
                }
                _ => unreachable!(),
            };
            // Two rows a transaction, so that each has many.
            CHUNK_ROWS_FOR_TESTS.with(|rows| rows.set(Some(2)));
            with_chunk_events(
                move |event| {
                    if event == ChunkEvent::Committed {
                        let count = hook_committed.fetch_add(1, Ordering::Relaxed) + 1;
                        let view = Mirror::view(store.clone(), account_id);
                        assert_consistent(&view, &format!("{hook_context} transaction {count}"));
                        if count == after as u64 {
                            user_write(&store, account_id, &hook_change);
                            assert_consistent(&view, &format!("{hook_context} the change"));
                        }
                    }
                    Ok(())
                },
                || {
                    chunked
                        .store
                        .replace_account_snapshot(chunked.account_id, snapshot)
                        .expect("the snapshot is written");
                },
            );
            CHUNK_ROWS_FOR_TESTS.with(|rows| rows.set(None));
            let changed_during = committed.load(Ordering::Relaxed) > after as u64;
            during += usize::from(changed_during);
            if !changed_during {
                // The snapshot was done first.
                user_write(&chunked.store, chunked.account_id, &change);
            }

            snapshot_first.apply(write);
            user_write(&snapshot_first.store, snapshot_first.account_id, &change);
            user_write(&change_first.store, change_first.account_id, &change);
            change_first.apply(write);

            let dump = chunked.dump();
            let outcome = if dump == snapshot_first.dump() {
                "as the snapshot then the change"
            } else if dump == change_first.dump() {
                "as the change then the snapshot"
            } else {
                assert!(
                    matches!(change, Write::Move(..) | Write::Delete(..)),
                    "{context}: a read change gives one or the other"
                );
                assert_eq!(
                    without(dump, &conversation),
                    without(snapshot_first.dump(), &conversation),
                    "{context}: only the conversation the user moved differs"
                );
                assert_eq!(
                    places(chunked, &conversation),
                    places(snapshot_first, &conversation),
                    "{context}: the conversation is where the user put it"
                );
                "the moved conversation kept what it held"
            };
            *outcomes.entry(outcome).or_default() += 1;
            assert_consistent(chunked, &context);

            // The next sync, with nothing else going on.
            chunked.apply(write);
            snapshot_first.apply(write);
            assert_eq!(
                chunked.dump(),
                snapshot_first.dump(),
                "{context}: after the next sync"
            );
        }
    }
    eprintln!("{outcomes:?} ({during} changes made during the snapshot)");
    assert!(outcomes.values().sum::<usize>() > 40, "{outcomes:?}");
    assert!(during > 20, "{during} changes made during the snapshot");
    assert!(
        outcomes.contains_key("the moved conversation kept what it held"),
        "{outcomes:?}"
    );
}

/// An IMAP-shaped snapshot: `size` conversations of one to three
/// messages, from 300 people, in an Inbox, an Archive and Sent;
/// `generation` 1 has a tenth read again, a tenth gone and a tenth new.
fn imap_snapshot(size: usize, generation: usize) -> AccountSyncSnapshot {
    let mut mailboxes: BTreeMap<&str, Vec<ThreadSnapshot>> = BTreeMap::new();
    let total = size + if generation > 0 { size / 10 } else { 0 };
    for index in 0..total {
        if generation > 0 && index < size && index % 10 == 3 {
            continue;
        }
        let messages: Vec<MessageSnapshot> = (0..1 + index % 3)
            .map(|part| MessageSnapshot {
                remote_id: format!("{index}-{part}"),
                identity_email: "imap@example.com".to_owned(),
                sender: format!(
                    "Person {0} <person{0}@example.org>",
                    (index * 7 + part) % 300
                ),
                reply_to: None,
                recipients: "imap@example.com".to_owned(),
                subject: format!("Conversation {index}"),
                body_preview: format!("Preview {index} {part}"),
                body_text: None,
                sanitized_html: None,
                raw_html: None,
                has_remote_content: false,
                is_read: (index % 4 != 0) != (generation > 0 && index % 10 == 5),
                is_flagged: false,
                received_at: format!(
                    "2026-{:02}-{:02}T10:00:{:02}+00:00",
                    1 + index / 2_000 % 12,
                    1 + index / 70 % 28,
                    part
                ),
                attachments: Vec::new(),
                headers: Default::default(),
            })
            .collect();
        let newest = messages.last().expect("a message");
        let thread = ThreadSnapshot {
            remote_thread_id: format!("t{index}"),
            subject: newest.subject.clone(),
            participants: newest.sender.clone(),
            preview: newest.body_preview.clone(),
            is_flagged: false,
            has_attachments: false,
            unread_count: messages.iter().filter(|message| !message.is_read).count(),
            latest_message_at: newest.received_at.clone(),
            messages,
        };
        let mailbox = match index % 10 {
            0..=5 => "INBOX",
            6..=8 => "Archive",
            _ => "Sent",
        };
        mailboxes.entry(mailbox).or_default().push(thread);
    }
    AccountSyncSnapshot {
        checkpoint: "c".to_owned(),
        detail: "d".to_owned(),
        identities: None,
        mailboxes: mailboxes
            .into_iter()
            .map(|(name, threads)| MailboxSnapshot {
                name: name.to_owned(),
                role: Some(name.to_lowercase()),
                threads,
                ..Default::default()
            })
            .collect(),
    }
}

/// The SQLite virtual machine steps of the largest write transaction of
/// each snapshot written into a mirror of `size` conversations, with
/// `rows` rows a transaction: the first sync, the same snapshot again, and
/// one with changes. Steps outside the transactions (the plan, read
/// without the lock) are not counted. With `statistics`, the query
/// planner's statistics are gathered after the first sync, as the app
/// does (#650).
fn largest_transactions(size: usize, rows: usize, statistics: bool) -> [u64; 3] {
    let store = LocalStore::open_ephemeral().expect("store opens");
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account");
    let counter = Arc::new(AtomicU64::new(0));
    {
        let mut conn = store.connection().expect("connection");
        let counter = counter.clone();
        conn.progress_handler(
            1,
            Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .expect("progress handler");
    }
    let largest = Arc::new(Mutex::new(0u64));
    let hook_largest = largest.clone();
    let hook_counter = counter.clone();
    CHUNK_ROWS_FOR_TESTS.with(|limit| limit.set(Some(rows)));
    let result = with_chunk_events(
        move |event| {
            match event {
                ChunkEvent::Began => hook_counter.store(0, Ordering::Relaxed),
                ChunkEvent::Committed => {
                    let steps = hook_counter.load(Ordering::Relaxed);
                    let mut largest = hook_largest.lock().expect("lock");
                    *largest = (*largest).max(steps);
                }
            }
            Ok(())
        },
        || {
            let largest_of = |snapshot: &AccountSyncSnapshot| {
                *largest.lock().expect("lock") = 0;
                store
                    .replace_account_snapshot(account_id, snapshot)
                    .expect("the snapshot is written");
                *largest.lock().expect("lock")
            };
            let first = imap_snapshot(size, 0);
            let first_sync = largest_of(&first);
            if statistics {
                store.optimize().expect("the statistics are gathered");
            }
            [
                first_sync,
                largest_of(&first),
                largest_of(&imap_snapshot(size, 1)),
            ]
        },
    );
    CHUNK_ROWS_FOR_TESTS.with(|limit| limit.set(None));
    let conn = store.connection().expect("connection");
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM threads JOIN mailboxes ON mailboxes.id = threads.mailbox_id \
             WHERE mailboxes.account_id = ?1",
            params![account_id],
            |row| row.get::<_, i64>(0)
        )
        .expect("count") as usize,
        size - size / 10 + size / 10,
        "the last snapshot is mirrored"
    );
    result
}

/// The bound of #629: the largest transaction of a full snapshot does as
/// much work in a mirror sixteen times larger, whether the snapshot fills
/// it, finds nothing new, or changes a fifth of it. Written as one
/// transaction, as before, the work grows with the mirror, which the test
/// checks too, so the measure sees what it guards against. It counts
/// SQLite virtual machine steps, not time, so it does not depend on the
/// machine.
#[test]
fn the_largest_transaction_of_a_snapshot_does_not_grow_with_the_mirror() {
    const SMALL: usize = 400;
    const LARGE: usize = 16 * SMALL;
    // Few enough that the smaller mirror's removals fill transactions
    // too.
    const ROWS: usize = 60;
    // Without the query planner's statistics, as every store was before
    // #650, then with them.
    for statistics in [false, true] {
        let small = largest_transactions(SMALL, ROWS, statistics);
        let large = largest_transactions(LARGE, ROWS, statistics);
        for (name, small, large) in [
            ("the first sync", small[0], large[0]),
            ("nothing new", small[1], large[1]),
            ("a fifth changed", small[2], large[2]),
        ] {
            eprintln!(
                "{name}, statistics {statistics}: {small} steps at most in {SMALL} \
                 conversations, {large} in {LARGE}"
            );
            // Deeper indexes cost a little more, and so does the search
            // index, which merges its segments a bounded amount at a time,
            // a little more for each level a larger index has: 9,866,
            // 10,555, 13,257 and 20,226 steps for the first sync of 400,
            // 1,600, 6,400 and 25,600 conversations.
            assert!(
                large * 2 < small * 3,
                "{name}, statistics {statistics}: the largest transaction took {small} \
                 steps in {SMALL} conversations and {large} in {LARGE}"
            );
        }
    }

    let whole_small = largest_transactions(SMALL, usize::MAX, false);
    let whole_large = largest_transactions(LARGE, usize::MAX, false);
    eprintln!("in one transaction: {whole_small:?} steps in {SMALL}, {whole_large:?} in {LARGE}");
    for (small, large) in whole_small.iter().zip(&whole_large) {
        assert!(*large > 8 * small, "one transaction grows with the mirror");
    }
}

/// A change made in the window while a full snapshot is written waits for
/// one of its transactions, not for all of them: it is saved while the
/// snapshot still has many to go, both when it comes between two of them
/// and when it comes in the middle of one, which then ends early and lets
/// it in before the next.
#[test]
fn a_window_change_does_not_wait_for_the_whole_snapshot() {
    let store = LocalStore::open_ephemeral().expect("store opens");
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account");
    let other = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account");
    store
        .replace_account_snapshot(other, &imap_snapshot(3, 0))
        .expect("the other account syncs");
    let thread_id = thread_of(&store, other, "INBOX", "t0").expect("a thread");
    let snapshot = imap_snapshot(300, 0);

    let (ask_window, window_asked) = mpsc::channel::<()>();
    let (tell_sync, sync_told) = mpsc::channel::<()>();
    let committed = Arc::new(AtomicU64::new(0));
    let (saved_at, total) = std::thread::scope(|scope| {
        let window_store = store.clone();
        let window_committed = committed.clone();
        let window = scope.spawn(move || {
            let mut saved_at = Vec::new();
            for read in [true, false] {
                window_asked.recv().expect("the sync asks");
                window_store
                    .set_thread_read(thread_id, read)
                    .expect("the change is saved");
                saved_at.push(window_committed.load(Ordering::Relaxed));
                let _ = tell_sync.send(());
            }
            saved_at
        });

        let hook_committed = committed.clone();
        let mut began = 0;
        YIELDS_IN_TESTS.with(|yields| yields.set(true));
        with_chunk_events(
            move |event| {
                match event {
                    ChunkEvent::Began => {
                        began += 1;
                        if began == 20 {
                            // In the middle of a transaction: the change
                            // waits for the lock.
                            ask_window.send(()).expect("the window listens");
                        }
                    }
                    ChunkEvent::Committed => {
                        if hook_committed.fetch_add(1, Ordering::Relaxed) + 1 == 5 {
                            // Between two transactions: the lock is free,
                            // and the snapshot waits for the change.
                            ask_window.send(()).expect("the window listens");
                            sync_told
                                .recv_timeout(Duration::from_secs(10))
                                .expect("the change is saved between two transactions");
                        }
                    }
                }
                Ok(())
            },
            || {
                store
                    .replace_account_snapshot(account_id, &snapshot)
                    .expect("the snapshot is written");
            },
        );
        YIELDS_IN_TESTS.with(|yields| yields.set(false));
        let saved_at = window.join().expect("the window finishes");
        (saved_at, committed.load(Ordering::Relaxed))
    });
    assert_eq!(saved_at[0], 5, "saved between the fifth and sixth");
    assert!(
        (19..60).contains(&saved_at[1]),
        "the change made during transaction 20 was saved after {} of {total}",
        saved_at[1]
    );
    assert!(total > 150, "{total} transactions");
}
