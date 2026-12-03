//! What every folder's count and first page cost, with and without the
//! query planner's statistics (#650).
//!
//! The window counts the folder it shows after every change and every
//! periodic refresh, reads its first page when it opens, and asks whether
//! it still lists the open conversation. #628's Reminders count walked
//! every conversation in the store because SQLite, with no `ANALYZE`
//! statistics, guessed the wrong way round. With statistics
//! (`LocalStore::optimize`) it chose worse still for some: a Unified
//! view's small folders (Snoozed, Drafts, Junk, Trash) look like the
//! average mailbox, so their counts scanned the whole store, and the
//! first page of Flagged read every conversation of a folder.
//!
//! These tests build a small and a large store of two accounts with the
//! same folders and count the SQLite VM steps of each folder's count,
//! first page, "does it list this conversation" and the marks of 500
//! selected conversations (a multi-row selection's) under each filter,
//! once without statistics and once with them. The folders grow at
//! different rates (the Inbox four times, the Archive twenty), and the
//! small ones not at all, so a plan that reads more than the folder it
//! counts costs more per conversation in the large store and fails, as
//! does a first page that costs more in the large store.
//!
//! VM steps do not depend on the machine or on what else it is doing.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use zmail_core::{
    AccountSyncSnapshot, MailboxRole, MailboxSelection, MailboxSnapshot, MessageAttachment,
    MessageSnapshot, ProtocolKind, SearchScope, ThreadCounts, ThreadFilter, ThreadSnapshot,
    VirtualMailbox,
};

use crate::{LocalStore, selection_filter, thread_filter_clause};

/// The rows a list page shows.
const PAGE: usize = 60;

/// The conversations a multi-row selection holds: as many as the
/// performance runs move to Spam at once.
const SELECTED: usize = 500;

/// How many conversations each account's growing folders hold.
/// Snoozed, Drafts, Spam and Trash keep [`FIXED`]'s sizes in both stores.
#[derive(Debug, Clone, Copy)]
struct Layout {
    inbox: usize,
    archive: usize,
    sent: usize,
    projects: usize,
}

/// The small store: 3,360 conversations in all.
const SMALL: Layout = Layout {
    inbox: 500,
    archive: 500,
    sent: 300,
    projects: 300,
};

/// The large store: the Inbox, Sent and Projects four times the small
/// store's, the Archive twenty times; 28,960 conversations in all.
const LARGE: Layout = Layout {
    inbox: 2_000,
    archive: 10_000,
    sent: 1_200,
    projects: 1_200,
};

/// The folders whose size does not change: name, role, conversations
/// and flagged conversations.
const FIXED: [(&str, &str, usize, usize); 4] = [
    ("Snoozed", "snoozed", 10, 0),
    ("Drafts", "drafts", 10, 0),
    ("Spam", "junk", 30, 3),
    ("Trash", "trash", 30, 3),
];

/// Flagged conversations in each account's Inbox, Archive and Projects,
/// the same in both stores: the Flagged view and filter read these.
const FLAGGED: [usize; 3] = [20, 10, 5];

/// Follow-up reminders on each account's newest Inbox and Archive
/// conversations.
const REMINDERS: [usize; 2] = [15, 5];

/// Whether the planner has statistics when the store is measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Statistics {
    /// None, as in every store before #650.
    Absent,
    /// As `LocalStore::optimize` gathers them in the app.
    Gathered,
}

/// A number from `key` that is the same in every run and in both
/// stores, so the folders the two share hold the same mail (FNV-1a, then
/// SplitMix64's finaliser).
fn mix(key: &str) -> u64 {
    let mut hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    hash = (hash ^ (hash >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    hash = (hash ^ (hash >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    hash ^ (hash >> 31)
}

/// One one-message conversation: a third unread, a quarter with an
/// attachment, at a time spread over two years.
fn conversation(id: &str, flagged: bool) -> ThreadSnapshot {
    let hash = mix(id);
    // The flagged ones, a fixed number in both stores, are escalations:
    // a word few conversations have.
    let subject = if flagged {
        format!("Escalation: quarterly figures {id}")
    } else {
        format!("Quarterly figures {id}")
    };
    let unread = hash.is_multiple_of(3);
    let attachment = (hash >> 8).is_multiple_of(4);
    let minutes_ago = (hash >> 16) % (2 * 365 * 24 * 60);
    let at = zmail_core::time::Stamp::from_seconds(1_790_812_800 - minutes_ago as i64 * 60)
        .unwrap_or(zmail_core::time::Stamp::EPOCH)
        .format_rfc3339_utc();
    ThreadSnapshot {
        remote_thread_id: id.to_owned(),
        subject: subject.clone(),
        participants: "Kai Santos".to_owned(),
        preview: "The figures are attached".to_owned(),
        is_flagged: flagged,
        has_attachments: attachment,
        unread_count: usize::from(unread),
        latest_message_at: at.clone(),
        messages: vec![MessageSnapshot {
            remote_id: format!("{id}-message"),
            identity_email: "ops1@zmail.dev".to_owned(),
            sender: "Kai Santos <kai@example.com>".to_owned(),
            reply_to: None,
            recipients: "ops1@zmail.dev".to_owned(),
            subject,
            body_preview: "The figures are attached".to_owned(),
            body_text: None,
            sanitized_html: None,
            raw_html: None,
            has_remote_content: false,
            is_read: !unread,
            is_flagged: flagged,
            received_at: at,
            attachments: if attachment {
                vec![MessageAttachment {
                    filename: "figures.pdf".to_owned(),
                    content_type: "application/pdf".to_owned(),
                    size_bytes: 1_024,
                    storage_path: format!("synthetic/{id}.pdf"),
                    content_id: None,
                    inline_only: false,
                }]
            } else {
                Vec::new()
            },
            headers: Default::default(),
        }],
    }
}

/// A folder of `size` conversations, `flagged` of them flagged and
/// spread through it.
fn folder(
    account: usize,
    name: &str,
    role: Option<&str>,
    size: usize,
    flagged: usize,
) -> MailboxSnapshot {
    let every = size.checked_div(flagged).unwrap_or(usize::MAX);
    MailboxSnapshot {
        name: name.to_owned(),
        role: role.map(str::to_owned),
        threads: (0..size)
            .map(|index| {
                let flag = index % every == 0 && index / every < flagged;
                conversation(&format!("{account}-{name}-{index}"), flag)
            })
            .collect(),
        ..Default::default()
    }
}

/// Two accounts with the same folders, sized by `layout`, with
/// [`REMINDERS`] set, and the statistics `statistics` says.
fn store(layout: Layout, statistics: Statistics) -> LocalStore {
    let store = LocalStore::open_ephemeral().expect("store should open");
    for account in 0..2 {
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        let mut mailboxes = vec![
            folder(account, "INBOX", Some("inbox"), layout.inbox, FLAGGED[0]),
            folder(
                account,
                "Archive",
                Some("archive"),
                layout.archive,
                FLAGGED[1],
            ),
            folder(account, "Sent", Some("sent"), layout.sent, 0),
            folder(account, "Projects", None, layout.projects, FLAGGED[2]),
        ];
        mailboxes.extend(
            FIXED.iter().map(|(name, role, size, flagged)| {
                folder(account, name, Some(role), *size, *flagged)
            }),
        );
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
            .expect("the mail is written");
        for (role, count) in ["inbox", "archive"].into_iter().zip(REMINDERS) {
            let mailbox = store
                .mailbox_id_by_role(account_id, role)
                .expect("the mailbox lookup works")
                .expect("the mailbox exists");
            let newest = store
                .list_threads(mailbox, 0..count)
                .expect("the folder lists")
                .into_iter()
                .map(|thread| thread.id)
                .collect::<Vec<_>>();
            store
                .thread_batch(|batch| {
                    newest.iter().try_for_each(|&thread_id| {
                        batch.set_follow_up_reminder(
                            thread_id,
                            "2099-01-01T08:00:00Z",
                            "2026-11-30T09:00:00Z",
                        )
                    })
                })
                .expect("the batch runs")
                .expect("the reminders are set");
        }
    }
    if statistics == Statistics::Gathered {
        let gathered = store.optimize().expect("the statistics are gathered");
        assert!(
            gathered.analysed.iter().any(|table| table == "threads") && !gathered.stopped_by_lock,
            "the statistics are gathered: {gathered:?}"
        );
    }
    store
}

/// Runs `read` and returns the SQLite virtual machine steps the store's
/// connections on this thread ran for it.
fn steps<T>(store: &LocalStore, read: impl FnOnce() -> T) -> (u64, T) {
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
        drop(second);
        drop(first);
    };
    install(Some(counter.clone()));
    let value = read();
    install(None);
    (counter.load(Ordering::Relaxed), value)
}

/// Every folder the window counts and lists: the first account's Inbox
/// and Drafts, each Unified view, Flagged and Reminders.
fn folders(store: &LocalStore) -> Vec<(String, MailboxSelection)> {
    let account_id = store.list_accounts().expect("the accounts list")[0].id;
    let mut folders = ["inbox", "drafts"]
        .into_iter()
        .map(|role| {
            let mailbox_id = store
                .mailbox_id_by_role(account_id, role)
                .expect("the mailbox lookup works")
                .expect("the mailbox exists");
            (
                format!("one account's {role}"),
                MailboxSelection::Mailbox {
                    account_id,
                    mailbox_id,
                },
            )
        })
        .collect::<Vec<_>>();
    folders.extend(MailboxRole::ALL.into_iter().map(|role| {
        (
            format!("Unified {}", role.label()),
            MailboxSelection::Virtual(VirtualMailbox::Unified(role)),
        )
    }));
    folders.push((
        "Flagged".to_owned(),
        MailboxSelection::Virtual(VirtualMailbox::Flagged),
    ));
    folders.push((
        "Reminders".to_owned(),
        MailboxSelection::Virtual(VirtualMailbox::Reminders),
    ));
    folders
}

/// The counts of `selection` under `filter` read without any index, and
/// how many conversations a count has to read for them: the folder's,
/// only its flagged ones for Flagged, or the reminded ones for
/// Reminders.
fn reference(
    store: &LocalStore,
    selection: &MailboxSelection,
    filter: ThreadFilter,
) -> (ThreadCounts, u64) {
    let conn = store.connection().expect("connection");
    let (clause, values) = selection_filter(selection);
    let count = |extra: &str| {
        conn.query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM(threads.unread_count > 0), 0) \
                 FROM threads NOT INDEXED WHERE {clause}{extra}"
            ),
            rusqlite::params_from_iter(values.iter()),
            |row| {
                Ok(ThreadCounts {
                    total_threads: row.get(0)?,
                    unread_threads: row.get(1)?,
                })
            },
        )
        .expect("the reference count runs")
    };
    let read = match (selection, filter) {
        (MailboxSelection::Virtual(VirtualMailbox::Reminders), _) => count(""),
        (MailboxSelection::Virtual(VirtualMailbox::Flagged), _) | (_, ThreadFilter::Flagged) => {
            count(" AND threads.is_flagged = 1")
        }
        _ => count(""),
    };
    (
        count(thread_filter_clause(filter)),
        read.total_threads.max(1) as u64,
    )
}

/// One folder under one filter, measured in one store.
#[derive(Debug, Clone, Copy)]
struct Measured {
    count: u64,
    /// Conversations the count has to read ([`reference`]).
    read: u64,
    page: u64,
    contains: Option<u64>,
    /// The marks of the first [`SELECTED`] conversations, as a multi-row
    /// selection reads them.
    marks: Option<u64>,
}

/// Measures every folder under every filter, checking each count against
/// [`reference`].
fn measure(store: &LocalStore) -> Vec<(String, Measured)> {
    let mut measured = Vec::new();
    for (name, selection) in folders(store) {
        for filter in ThreadFilter::ALL {
            let label = format!("{name} / {}", filter.label());
            let (expected, read) = reference(store, &selection, filter);
            let (count, counts) = steps(store, || {
                store
                    .filtered_counts(&selection, filter)
                    .expect("the folder counts")
            });
            assert_eq!(counts, expected, "{label}");
            let (page, rows) = steps(store, || {
                store
                    .list_filtered_threads(&selection, filter, 0..PAGE)
                    .expect("the folder lists")
            });
            assert_eq!(rows.len(), PAGE.min(expected.total_threads), "{label}");
            // Whether the folder still lists the open conversation, which
            // every refresh asks.
            let contains = (filter == ThreadFilter::All)
                .then(|| rows.get(rows.len() / 2))
                .flatten()
                .map(|row| {
                    let (cost, listed) = steps(store, || {
                        store
                            .selection_contains(&selection, row.id)
                            .expect("the lookup works")
                    });
                    assert!(listed, "{label} lists its own row");
                    cost
                });
            let marks = (filter == ThreadFilter::All && !rows.is_empty()).then(|| {
                let ids = store
                    .list_filtered_threads(&selection, filter, 0..SELECTED)
                    .expect("the folder lists")
                    .into_iter()
                    .map(|row| row.id)
                    .collect::<Vec<_>>();
                let (cost, marks) = steps(store, || {
                    store
                        .thread_marks(&ids, Some(&selection))
                        .expect("the marks read")
                });
                assert_eq!(marks.len(), ids.len(), "{label} lists its own rows");
                cost
            });
            measured.push((
                label,
                Measured {
                    count,
                    read,
                    page,
                    contains,
                    marks,
                },
            ));
        }
    }
    measured
}

/// Measures both stores with `statistics` and fails, listing every
/// folder that broke it, unless each count costs a few steps per
/// conversation it has to read, as many in the small as in the large
/// store, and each first page and lookup costs the same in both.
fn every_folder_costs_the_same(statistics: Statistics) {
    let small = measure(&store(SMALL, statistics));
    let large = measure(&store(LARGE, statistics));
    let mut table = String::new();
    let mut failures = Vec::new();
    for ((name, small), (_, large)) in small.iter().zip(&large) {
        table.push_str(&format!(
            "{name:<38} count {:>7} -> {:>7} for {:>5} -> {:>5} read, \
             page {:>6} -> {:>6}, contains {:?} -> {:?}, marks {:?} -> {:?}\n",
            small.count,
            large.count,
            small.read,
            large.read,
            small.page,
            large.page,
            small.contains,
            large.contains,
            small.marks,
            large.marks
        ));
        // As many steps per conversation read in the large store, give or
        // take half again and the cost of finding the folder's mailboxes.
        if large.count * small.read * 2 > (small.count * large.read + 300 * small.read) * 3 {
            failures.push(format!(
                "{name}: the count took {} steps for {} conversations, then {} for {}",
                small.count, small.read, large.count, large.read
            ));
        }
        // And in each store a few steps per conversation read, not a
        // walk of other folders: the Reminders view looks each reminded
        // conversation up in every folder of its account.
        let per_read = if name.starts_with("Reminders") {
            300
        } else {
            40
        };
        for (store, measured) in [("small", small), ("large", large)] {
            if measured.count > 400 + per_read * measured.read {
                failures.push(format!(
                    "{name}: the count took {} steps for {} conversations in the {store} store",
                    measured.count, measured.read
                ));
            }
        }
        if large.page * 2 > (small.page + 300) * 3 {
            failures.push(format!(
                "{name}: the first page took {} steps, then {}",
                small.page, large.page
            ));
        }
        if let (Some(small), Some(large)) = (small.contains, large.contains)
            && large * 2 > (small + 100) * 3
        {
            failures.push(format!(
                "{name}: whether it lists a conversation took {small} steps, then {large}"
            ));
        }
        if let (Some(small), Some(large)) = (small.marks, large.marks)
            && large * 2 > (small + 300) * 3
        {
            failures.push(format!(
                "{name}: the marks of {SELECTED} selected conversations took {small} steps, \
                 then {large}"
            ));
        }
    }
    eprintln!("{statistics:?} statistics, small store -> large store:\n{table}");
    assert!(
        failures.is_empty(),
        "with statistics {statistics:?}, these cost more in the large store:\n{}\n\n{table}",
        failures.join("\n")
    );
}

#[test]
fn every_folders_count_and_first_page_cost_the_same_in_a_large_store_without_statistics() {
    every_folder_costs_the_same(Statistics::Absent);
}

#[test]
fn every_folders_count_and_first_page_cost_the_same_in_a_large_store_with_statistics() {
    every_folder_costs_the_same(Statistics::Gathered);
}

/// The searches the window runs as the user types, in each scope.
fn searches(store: &LocalStore) -> Vec<(String, SearchScope, &'static str)> {
    let account_id = store.list_accounts().expect("the accounts list")[0].id;
    let inbox = store
        .mailbox_id_by_role(account_id, "inbox")
        .expect("the mailbox lookup works")
        .expect("the Inbox exists");
    let scopes = [
        (
            "one account's Inbox",
            SearchScope::Folder(MailboxSelection::Mailbox {
                account_id,
                mailbox_id: inbox,
            }),
        ),
        (
            "the Unified Inbox",
            SearchScope::Folder(MailboxSelection::Virtual(VirtualMailbox::Unified(
                MailboxRole::Inbox,
            ))),
        ),
        (
            "Flagged",
            SearchScope::Folder(MailboxSelection::Virtual(VirtualMailbox::Flagged)),
        ),
        ("one account", SearchScope::Account(account_id)),
        ("every account", SearchScope::AllAccounts),
    ];
    let mut searches = Vec::new();
    for (name, scope) in scopes {
        for query in [
            "escalation",
            "escalation is:unread",
            "quarterly",
            "figures is:unread",
            "from:kai",
            "has:attachment",
            "is:unread",
            "is:flagged",
        ] {
            searches.push((format!("{query:?} in {name}"), scope, query));
        }
    }
    searches
}

/// The steps of each search's first 50 results in `store`.
fn search_steps(store: &LocalStore) -> Vec<(String, u64)> {
    searches(store)
        .into_iter()
        .map(|(name, scope, query)| {
            let (cost, _) = steps(store, || {
                store
                    .search_threads_in(&scope, query, 50)
                    .expect("the search runs")
            });
            (name, cost)
        })
        .collect()
}

/// Statistics change the plans of the searches too. A search in one
/// folder walks the folder's order index whatever they say; the wider
/// ones are left to the planner. In the large store none costs more with
/// them than without, give or take a fifth.
#[test]
fn statistics_make_no_search_dearer() {
    let store = store(LARGE, Statistics::Absent);
    let without = search_steps(&store);
    store.optimize().expect("the statistics are gathered");
    let with = search_steps(&store);
    let mut table = String::new();
    let mut failures = Vec::new();
    for ((name, without), (_, with)) in without.iter().zip(&with) {
        table.push_str(&format!("{name:<45} {without:>7} -> {with:>7}\n"));
        if with * 5 > (without + 500) * 6 {
            failures.push(format!(
                "{name}: {without} steps without statistics, {with} with"
            ));
        }
    }
    eprintln!("searches, without statistics -> with:\n{table}");
    assert!(
        failures.is_empty(),
        "these searches cost more with statistics:\n{}\n\n{table}",
        failures.join("\n")
    );
}
