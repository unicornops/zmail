//! [`LocalStore::thread_batch`]: many conversation changes in one write
//! transaction, each doing what the single change does (#187).

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use zmail_core::{
    AccountSyncSnapshot, MailboxSnapshot, MessageSnapshot, ProtocolKind, ThreadSnapshot,
};

use crate::LocalStore;

/// A store with one account whose Inbox holds `count` conversations of
/// two messages (the first read), and an Archive and a Trash unless
/// `bare`. Returns the store, the account and the conversations.
fn store_with(count: usize, bare: bool) -> (LocalStore, i64, Vec<i64>) {
    let store = LocalStore::open_ephemeral().expect("store should open");
    let account_id = store
        .create_demo_account(ProtocolKind::Imap)
        .expect("account should be created");
    let message = |remote_id: String, is_read: bool, at: String| MessageSnapshot {
        remote_id,
        identity_email: "ops1@zmail.dev".to_owned(),
        sender: "Kai Santos <kai@example.com>".to_owned(),
        recipients: "ops1@zmail.dev".to_owned(),
        subject: "Report".to_owned(),
        body_preview: "Numbers attached".to_owned(),
        reply_to: None,
        body_text: None,
        sanitized_html: None,
        raw_html: None,
        has_remote_content: false,
        is_read,
        is_flagged: false,
        received_at: at,
        attachments: Vec::new(),
        headers: Default::default(),
    };
    let threads = (0..count)
        .map(|index| ThreadSnapshot {
            remote_thread_id: format!("thread-{index}"),
            subject: format!("Report {index}"),
            participants: "Kai Santos".to_owned(),
            preview: "Numbers attached".to_owned(),
            unread_count: 1,
            latest_message_at: format!("2026-02-01T10:{:02}:00Z", index % 60),
            messages: vec![
                message(
                    format!("{index}-1"),
                    true,
                    format!("2026-02-01T09:{:02}:00Z", index % 60),
                ),
                message(
                    format!("{index}-2"),
                    false,
                    format!("2026-02-01T10:{:02}:00Z", index % 60),
                ),
            ],
            is_flagged: false,
            has_attachments: false,
        })
        .collect();
    let mailbox = |name: &str, threads: Vec<ThreadSnapshot>| MailboxSnapshot {
        name: name.to_owned(),
        role: Some(name.to_lowercase()),
        threads,
        ..MailboxSnapshot::default()
    };
    let mut mailboxes = vec![mailbox("Inbox", threads)];
    if !bare {
        mailboxes.push(mailbox("Archive", Vec::new()));
        mailboxes.push(mailbox("Trash", Vec::new()));
    }
    store
        .replace_account_snapshot(
            account_id,
            &AccountSyncSnapshot {
                checkpoint: "test".to_owned(),
                detail: "test".to_owned(),
                identities: None,
                mailboxes,
            },
        )
        .expect("snapshot applies");
    let inbox = store
        .mailbox_id_by_role(account_id, "inbox")
        .expect("lookup")
        .expect("inbox exists");
    let threads = store
        .list_threads(inbox, 0..count)
        .expect("threads load")
        .into_iter()
        .map(|thread| thread.id)
        .collect();
    (store, account_id, threads)
}

/// What the changes left: each conversation's place and message states,
/// each mailbox's counts, and the queued write-back in order.
fn state(store: &LocalStore, account_id: i64, threads: &[i64]) -> String {
    let mut text = String::new();
    for &thread_id in threads {
        text.push_str(&format!(
            "{thread_id}: {:?}\n",
            store.thread_state(thread_id).expect("state loads")
        ));
    }
    for mailbox in store.list_mailboxes(account_id).expect("mailboxes load") {
        text.push_str(&format!(
            "{} {} {}\n",
            mailbox.name, mailbox.total_threads, mailbox.unread_threads
        ));
    }
    for op in store.list_pending_ops(account_id).expect("ops load") {
        text.push_str(&format!(
            "{:?} {} {} {:?}\n",
            op.kind, op.remote_id, op.source_mailbox, op.target_mailbox
        ));
    }
    text
}

/// Runs `write` and returns how many transactions the store's
/// connections on this thread committed for it.
fn commits(store: &LocalStore, write: impl FnOnce()) -> u64 {
    let counter = Arc::new(AtomicU64::new(0));
    let install = |counter: Option<Arc<AtomicU64>>| {
        // A thread keeps up to two connections to a store; both count.
        let mut first = store.connection().expect("connection");
        let mut second = store.connection().expect("connection");
        for conn in [&mut first, &mut second] {
            conn.commit_hook(counter.clone().map(|counter| {
                move || {
                    counter.fetch_add(1, Ordering::Relaxed);
                    false
                }
            }))
            .expect("commit hook");
        }
    };
    install(Some(counter.clone()));
    write();
    install(None);
    counter.load(Ordering::Relaxed)
}

#[test]
fn a_batch_commits_once_and_leaves_what_the_single_changes_leave() {
    const COUNT: usize = 60;
    let (batched, account_id, threads) = store_with(COUNT, false);
    let (single, single_account_id, single_threads) = store_with(COUNT, false);
    assert_eq!(threads, single_threads);
    let archive = batched
        .mailbox_id_by_role(account_id, "archive")
        .expect("lookup")
        .expect("archive exists");
    let inbox = batched
        .mailbox_id_by_role(account_id, "inbox")
        .expect("lookup")
        .expect("inbox exists");

    // Every kind of change, on every conversation, in the order a user
    // might make them; each conversation's undo restores its first state.
    let first_states = threads
        .iter()
        .map(|&id| {
            batched
                .thread_state(id)
                .expect("state loads")
                .expect("thread exists")
                .messages
        })
        .collect::<Vec<_>>();
    let committed = commits(&batched, || {
        batched
            .thread_batch(|batch| {
                for (index, &id) in threads.iter().enumerate() {
                    batch.set_thread_flagged(id, true)?;
                    batch.set_thread_read(id, true)?;
                    match index % 3 {
                        0 => batch.archive_thread(id)?,
                        1 => batch.delete_thread(id)?,
                        _ => batch.move_thread(id, archive)?,
                    }
                    if index % 2 == 0 {
                        batch.move_thread(id, inbox)?;
                        batch.restore_message_flag_states(id, &first_states[index])?;
                    }
                    // Reads see the batch's own changes.
                    let now = batch
                        .thread_state(id)?
                        .expect("the conversation is still there");
                    assert_eq!(now.account_id, account_id);
                }
                anyhow::Ok(())
            })
            .expect("the batch commits")
            .expect("every change works");
    });
    assert_eq!(committed, 1, "one transaction for the whole batch");

    for (index, &id) in single_threads.iter().enumerate() {
        single.set_thread_flagged(id, true).expect("flag");
        single.set_thread_read(id, true).expect("read");
        match index % 3 {
            0 => single.archive_thread(id).expect("archive"),
            1 => single.delete_thread(id).expect("delete"),
            _ => single.move_thread(id, archive).expect("move"),
        }
        if index % 2 == 0 {
            single.move_thread(id, inbox).expect("move back");
            single
                .restore_message_flag_states(id, &first_states[index])
                .expect("restore");
        }
    }
    assert_eq!(
        state(&batched, account_id, &threads),
        state(&single, single_account_id, &single_threads)
    );
}

#[test]
fn a_failed_change_leaves_nothing_and_the_changes_before_it_stand() {
    // No archive mailbox: archiving fails, after the flag before it.
    let (store, account_id, threads) = store_with(3, true);
    let before = state(&store, account_id, &threads);
    let result = store
        .thread_batch(|batch| {
            batch.set_thread_flagged(threads[0], true)?;
            batch.archive_thread(threads[1])?;
            batch.set_thread_flagged(threads[2], true)
        })
        .expect("the batch commits");
    let error = result.expect_err("archiving fails without an archive mailbox");
    assert!(
        error.to_string().contains("no archive mailbox"),
        "{error:#}"
    );

    let (alone, alone_account_id, alone_threads) = store_with(3, true);
    alone
        .set_thread_flagged(alone_threads[0], true)
        .expect("flag");
    assert!(alone.archive_thread(alone_threads[1]).is_err());
    assert_eq!(
        state(&store, account_id, &threads),
        state(&alone, alone_account_id, &alone_threads)
    );
    assert_ne!(state(&store, account_id, &threads), before);
    let flagged = |id: i64| {
        store
            .thread_state(id)
            .expect("state loads")
            .expect("thread exists")
            .is_flagged()
    };
    assert!(flagged(threads[0]));
    assert!(!flagged(threads[2]), "nothing ran after the failure");
}

/// #624: a sync write can hold the store's write lock for longer than
/// the 5 s a connection used to wait for it: a full snapshot of a
/// 100,000-conversation IMAP account took 6.4 s, and a Proton stretch
/// that rebuilds the address history 5.8 s at a million. A change made
/// in the window meanwhile waits for the write to commit and is saved,
/// rather than failing with "database is locked".
#[test]
fn a_change_waits_out_a_sync_write_longer_than_five_seconds() {
    const SYNC_WRITE: Duration = Duration::from_secs(6);
    let (store, account_id, threads) = store_with(1, false);
    let sync = crate::connection::open_keyed(store.path(), store.store_key())
        .expect("the sync's connection opens");
    sync.execute_batch("BEGIN IMMEDIATE; UPDATE mailboxes SET sort_order = sort_order;")
        .expect("the sync write takes the lock");

    std::thread::scope(|scope| {
        let change = scope.spawn(|| {
            let started = Instant::now();
            let result = store.archive_thread(threads[0]);
            (result, started.elapsed())
        });
        std::thread::sleep(SYNC_WRITE);
        sync.execute_batch("COMMIT")
            .expect("the sync write commits");
        let (result, waited) = change.join().expect("the change finishes");
        result.expect("the archive is saved once the sync write commits");
        assert!(
            waited >= SYNC_WRITE - Duration::from_millis(500),
            "the archive waited {waited:?} for the sync write"
        );
    });
    let archive = store
        .mailbox_id_by_role(account_id, "archive")
        .expect("lookup")
        .expect("archive exists");
    assert_eq!(
        store
            .thread_state(threads[0])
            .expect("state loads")
            .expect("thread exists")
            .mailbox_id,
        archive
    );
}
