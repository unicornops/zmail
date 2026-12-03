//! Partial writes keep the mailbox counters and the address history up
//! to date from what they add (#478), and every write keeps the history
//! up to date from what it adds and takes away (#629). These tests hold
//! that to two things: the result is what counting every thread and
//! rebuilding the history after every write gave, and the work one write
//! does no longer grows with the mirror.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use rusqlite::params;
use zmail_core::{
    AccountSyncSnapshot, MailDelta, MailboxRename, MailboxSnapshot, MessageSnapshot, NewIdentity,
    ProtocolKind, ThreadSnapshot,
};
use zmail_test_support::{
    PROTON_STRETCH_MESSAGES, SyntheticMailboxSpec, proton_mirror_relist, proton_mirror_stretch,
};

use super::snapshot::{CHUNK_EVENTS, CHUNK_ROWS_FOR_TESTS, ChunkEvent};
use crate::{
    LocalStore,
    address_history::{ALWAYS_REBUILD, OUTBOX_NOW, REBUILDS, rebuild_account_address_history},
};

/// The demo Proton account's addresses.
const OWN: &str = "private1@proton.zmail.dev";
const ALIAS: &str = "alias1@proton.zmail.dev";

const MAILBOXES: &[(&str, Option<&str>)] = &[
    ("All Mail", None),
    ("INBOX", Some("inbox")),
    ("Archive", Some("archive")),
    ("Sent", Some("sent")),
    ("Spam", Some("junk")),
    ("Labels/Later", None),
];

/// The same people under different display names, and without one.
const PEOPLE: &[&str] = &[
    "Ann <ann@example.com>",
    "Ann Archer <ann@example.com>",
    "ann@example.com",
    "Bea <bea@example.com>",
    "Bea Brook <BEA@example.com>",
    "Cy <cy@example.org>",
    "cy@example.org",
    "Dee Dale <dee@example.org>",
    "Eve <eve@example.net>",
];

/// Who the outbox's drafts go to.
const OUTBOX_TO: &[&str] = &["ann@example.com", "bea@example.com", "cy@example.org"];

/// The names the outbox's drafts give them, or none (#709).
const OUTBOX_NAMES: &[&str] = &["Pen Name", "", "Other Name", "Zed Name"];

pub(super) struct Random(pub(super) u64);

impl Random {
    pub(super) fn below(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % bound.max(1) as u64) as usize
    }

    pub(super) fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

/// A message as the server has it.
#[derive(Clone)]
pub(super) struct ServerMessage {
    conversation: String,
    sender: String,
    recipients: String,
    received_at: String,
    read: bool,
    places: BTreeSet<&'static str>,
    /// The Message-ID of a draft sent from here, for its copy.
    message_id: Option<String>,
}

impl ServerMessage {
    fn random(random: &mut Random, number: usize) -> Self {
        let outgoing = random.chance(25);
        let person = |random: &mut Random| PEOPLE[random.below(PEOPLE.len())].to_owned();
        let (sender, recipients) = if outgoing {
            let own = if random.chance(80) { OWN } else { ALIAS };
            let mut to = person(random);
            if random.chance(30) {
                to = format!("{to}, {}", person(random));
            }
            (format!("Private Desk <{own}>"), to)
        } else {
            (person(random), OWN.to_owned())
        };
        let mut places = BTreeSet::from(["All Mail"]);
        places.insert(match random.below(10) {
            0 => "Spam",
            1 | 2 => "Sent",
            3..=5 => "Archive",
            _ => "INBOX",
        });
        if random.chance(25) {
            places.insert("Labels/Later");
        }
        Self {
            conversation: format!("c{}", number / 3),
            sender,
            recipients,
            // Few distinct times, so display names tie on them.
            received_at: format!("2026-10-{:02}T12:00:00+00:00", 1 + random.below(20)),
            read: random.chance(70),
            places,
            message_id: None,
        }
    }

    /// A copy of outbox draft `draft` (see [`OutboxStep`]), in Sent.
    fn copy(random: &mut Random, draft: usize) -> Self {
        Self {
            conversation: format!("c{}", random.below(12)),
            sender: format!("Private Desk <{OWN}>"),
            recipients: PEOPLE[random.below(PEOPLE.len())].to_owned(),
            received_at: format!("2026-10-{:02}T12:00:00+00:00", 1 + random.below(20)),
            read: true,
            places: BTreeSet::from(["All Mail", "Sent"]),
            message_id: Some(outbox_message_id(draft)),
        }
    }

    fn snapshot(&self, id: &str) -> MessageSnapshot {
        MessageSnapshot {
            remote_id: id.to_owned(),
            identity_email: OWN.to_owned(),
            sender: self.sender.clone(),
            reply_to: None,
            recipients: self.recipients.clone(),
            subject: format!("Subject {}", self.conversation),
            body_preview: String::new(),
            body_text: None,
            sanitized_html: None,
            raw_html: None,
            has_remote_content: false,
            is_read: self.read,
            is_flagged: false,
            received_at: self.received_at.clone(),
            attachments: Vec::new(),
            headers: zmail_core::MessageHeaders {
                captured: self.message_id.is_some(),
                message_id: self.message_id.clone(),
                ..Default::default()
            },
        }
    }
}

/// The mailboxes holding `messages`, each in all of its places, as the
/// Proton adapter builds them.
pub(super) fn mailboxes_of<'a>(
    messages: impl IntoIterator<Item = (&'a String, &'a ServerMessage)>,
) -> Vec<MailboxSnapshot> {
    let mut placed: BTreeMap<&str, BTreeMap<&str, Vec<MessageSnapshot>>> = BTreeMap::new();
    for (id, message) in messages {
        for place in &message.places {
            placed
                .entry(place)
                .or_default()
                .entry(&message.conversation)
                .or_default()
                .push(message.snapshot(id));
        }
    }
    placed
        .into_iter()
        .map(|(name, threads)| MailboxSnapshot {
            name: name.to_owned(),
            role: MAILBOXES
                .iter()
                .find(|(mailbox, _)| *mailbox == name)
                .and_then(|(_, role)| role.map(str::to_owned)),
            threads: threads
                .into_iter()
                .map(|(conversation, mut messages)| {
                    messages.sort_by(|left, right| {
                        left.received_at
                            .cmp(&right.received_at)
                            .then_with(|| left.remote_id.cmp(&right.remote_id))
                    });
                    let newest = messages.last().expect("a message");
                    let mut participants: Vec<&str> = Vec::new();
                    for message in messages.iter().rev() {
                        if !participants.contains(&message.sender.as_str()) {
                            participants.push(&message.sender);
                        }
                    }
                    ThreadSnapshot {
                        remote_thread_id: conversation.to_owned(),
                        subject: newest.subject.clone(),
                        participants: participants.join(", "),
                        preview: String::new(),
                        is_flagged: false,
                        has_attachments: false,
                        unread_count: messages.iter().filter(|message| !message.is_read).count(),
                        latest_message_at: newest.received_at.clone(),
                        messages,
                    }
                })
                .collect(),
            ..MailboxSnapshot::default()
        })
        .collect()
}

pub(super) fn snapshot(mailboxes: Vec<MailboxSnapshot>) -> AccountSyncSnapshot {
    AccountSyncSnapshot {
        checkpoint: "checkpoint".to_owned(),
        detail: "detail".to_owned(),
        identities: None,
        mailboxes,
    }
}

/// One write to the store, as a sync or the user makes it.
pub(super) enum Write {
    Merge(AccountSyncSnapshot),
    Delta(MailDelta),
    Replace(AccountSyncSnapshot),
    /// The user deletes a conversation.
    Delete(&'static str, String),
    /// The user moves a conversation to another mailbox.
    Move(&'static str, String, &'static str),
    /// The user marks a conversation read or unread.
    Read(&'static str, String, bool),
    /// The outbox sends, or stops sending, one of its drafts.
    Outbox(OutboxStep),
    /// A message's headers read again, with another Message-ID or none.
    Headers(HeaderRead),
}

/// The headers of every stored row of message `remote_id` read again, as
/// fetching its body (`hydrate`) or a JMAP account's header read does,
/// now with Message-ID `message_id` (#709).
pub(super) struct HeaderRead {
    remote_id: String,
    message_id: Option<String>,
    hydrate: bool,
    /// The Message-ID the message had, for the test's tally.
    was: Option<String>,
}

/// What the outbox does with draft number `n` of a session, which goes
/// with the Message-ID [`outbox_message_id`] gives it.
#[derive(Clone, Copy)]
pub(super) enum OutboxStep {
    /// A new draft to someone is queued and starts sending.
    Send(usize),
    /// Its send fails for good.
    Fail(usize),
    /// Its send fails, to be retried.
    RetryLater(usize),
    /// Its send was interrupted and is put back in the queue.
    Requeue(usize),
    /// A send that stopped starts again (retried by hand if it failed).
    Resume(usize),
    /// Its send is made.
    Sent(usize),
}

/// Where the session's one draft not yet sent is.
#[derive(Clone, Copy, PartialEq)]
enum OutboxPhase {
    Sending,
    Stopped,
}

/// The outbox of a session: how many drafts it has sent or tried to, and
/// the one not yet sent, if any. One at a time, so each claim takes it.
#[derive(Default)]
pub(super) struct Outbox {
    drafts: usize,
    active: Option<(usize, OutboxPhase)>,
}

/// The Message-ID outbox draft `n` is sent with.
fn outbox_message_id(n: usize) -> String {
    format!("outbox-{n}.zmail@proton.zmail.dev")
}

/// A store with one Proton account. `counting` makes every partial write
/// count its mailboxes and rebuild the history, as before #478.
pub(super) struct Mirror {
    pub(super) store: LocalStore,
    pub(super) account_id: i64,
    counting: bool,
    rebuilds: usize,
    /// Writes a full snapshot in one transaction, as before #629.
    pub(super) single_transaction: bool,
    /// Stops the next full snapshot after this many transactions, before
    /// writing it whole.
    interrupt: Option<usize>,
    /// Full snapshots stopped part way.
    interrupted: usize,
    /// Each outbox draft's id and its job's.
    outbox: Vec<(i64, i64)>,
    /// Writes applied: the outbox records a send at a time that moves
    /// twelve hours with each, through the mirror's times and past them (#709).
    clock: i64,
}

impl Mirror {
    /// A view of `account_id` in `store`, for reading what it holds.
    pub(super) fn view(store: LocalStore, account_id: i64) -> Self {
        Self {
            store,
            account_id,
            counting: false,
            rebuilds: 0,
            single_transaction: false,
            interrupt: None,
            interrupted: 0,
            outbox: Vec::new(),
            clock: 0,
        }
    }

    pub(super) fn new(counting: bool) -> Self {
        let store = LocalStore::open_ephemeral().expect("store should open");
        let account_id = store
            .create_demo_account(ProtocolKind::Proton)
            .expect("account should be created");
        Self {
            store,
            account_id,
            counting,
            rebuilds: 0,
            single_transaction: false,
            interrupt: None,
            interrupted: 0,
            outbox: Vec::new(),
            clock: 0,
        }
    }

    fn thread_id(&self, mailbox: &str, conversation: &str) -> Option<i64> {
        let conn = self.store.connection().expect("connection");
        conn.query_row(
            "SELECT threads.id FROM threads JOIN mailboxes ON mailboxes.id = threads.mailbox_id \
             WHERE mailboxes.account_id = ?1 AND mailboxes.name = ?2 \
               AND threads.remote_thread_id = ?3 ORDER BY threads.id LIMIT 1",
            params![self.account_id, mailbox, conversation],
            |row| row.get(0),
        )
        .ok()
    }

    fn mailbox_id(&self, mailbox: &str) -> Option<i64> {
        self.store
            .list_mailboxes(self.account_id)
            .expect("mailboxes")
            .into_iter()
            .find(|stored| stored.name == mailbox)
            .map(|stored| stored.id)
    }

    pub(super) fn apply(&mut self, write: &Write) {
        ALWAYS_REBUILD.with(|always| always.set(self.counting));
        let before = REBUILDS.with(std::cell::Cell::get);
        // From 2026-10-01, the first of the mirror's days.
        let now = zmail_core::time::Stamp::from_seconds(1_790_812_800 + self.clock * 12 * 3_600)
            .expect("a time")
            .format_utc();
        assert!(now.starts_with("2026-"), "{now}");
        OUTBOX_NOW.with(|outbox_now| *outbox_now.borrow_mut() = Some(now));
        self.clock += 1;
        match write {
            Write::Merge(snapshot) => self
                .store
                .merge_account_snapshot(self.account_id, snapshot)
                .expect("merge"),
            Write::Delta(delta) => {
                self.store
                    .apply_mail_delta(self.account_id, delta)
                    .expect("delta");
            }
            Write::Replace(snapshot) => {
                if let Some(stop_after) = self.interrupt.take() {
                    // A sync that stops part way, then the next sync
                    // writing the same snapshot again (#629).
                    let mut committed = 0;
                    CHUNK_EVENTS.with(|hook| {
                        *hook.borrow_mut() = Some(Box::new(move |event| {
                            if event == ChunkEvent::Committed {
                                committed += 1;
                                if committed > stop_after {
                                    anyhow::bail!("interrupted");
                                }
                            }
                            Ok(())
                        }));
                    });
                    let interrupted = self
                        .store
                        .replace_account_snapshot(self.account_id, snapshot);
                    CHUNK_EVENTS.with(|hook| *hook.borrow_mut() = None);
                    if interrupted.is_err() {
                        self.interrupted += 1;
                    }
                }
                let rows = self.single_transaction.then_some(usize::MAX);
                CHUNK_ROWS_FOR_TESTS.with(|limit| limit.set(rows));
                self.store
                    .replace_account_snapshot(self.account_id, snapshot)
                    .expect("replace");
                CHUNK_ROWS_FOR_TESTS.with(|limit| limit.set(None));
            }
            Write::Delete(mailbox, conversation) => {
                if let Some(thread_id) = self.thread_id(mailbox, conversation) {
                    self.store.delete_thread(thread_id).expect("delete");
                }
            }
            Write::Move(mailbox, conversation, to) => {
                if let (Some(thread_id), Some(to)) =
                    (self.thread_id(mailbox, conversation), self.mailbox_id(to))
                {
                    self.store.move_thread(thread_id, to).expect("move");
                }
            }
            Write::Read(mailbox, conversation, read) => {
                if let Some(thread_id) = self.thread_id(mailbox, conversation) {
                    self.store.set_thread_read(thread_id, *read).expect("read");
                }
            }
            Write::Outbox(step) => self.outbox(*step),
            Write::Headers(read) => self.read_headers(read),
        }
        self.rebuilds += REBUILDS.with(std::cell::Cell::get) - before;
        ALWAYS_REBUILD.with(|always| always.set(false));
        OUTBOX_NOW.with(|outbox_now| *outbox_now.borrow_mut() = None);
    }

    /// Reads the headers of each stored row of a message again.
    fn read_headers(&self, read: &HeaderRead) {
        let rows: Vec<i64> = {
            let conn = self.store.connection().expect("connection");
            let mut statement = conn
                .prepare(
                    "SELECT messages.id FROM messages \
                     JOIN threads ON threads.id = messages.thread_id \
                     JOIN mailboxes ON mailboxes.id = threads.mailbox_id \
                     WHERE mailboxes.account_id = ?1 AND messages.remote_id = ?2 \
                     ORDER BY messages.id",
                )
                .expect("statement");
            statement
                .query_map(params![self.account_id, read.remote_id], |row| row.get(0))
                .expect("rows")
                .collect::<rusqlite::Result<_>>()
                .expect("rows")
        };
        let headers = zmail_core::MessageHeaders {
            captured: true,
            message_id: read.message_id.clone(),
            ..Default::default()
        };
        for row in rows {
            if read.hydrate {
                self.store
                    .hydrate_message_body(
                        row,
                        &zmail_core::HydratedBody {
                            body_text: Some("Fetched.".to_owned()),
                            sanitized_html: None,
                            raw_html: None,
                            has_remote_content: false,
                            body_preview: "Fetched.".to_owned(),
                            attachments: Vec::new(),
                            headers: headers.clone(),
                        },
                    )
                    .expect("hydrate");
            } else {
                assert!(
                    self.store
                        .set_message_headers(row, &headers)
                        .expect("headers")
                );
            }
        }
    }

    /// Runs one outbox step.
    fn outbox(&mut self, step: OutboxStep) {
        let claim = |store: &LocalStore, job_id: i64| {
            let claimed = store
                .claim_due_outbox_job(Some(self.account_id))
                .expect("claim")
                .expect("the job is due");
            assert_eq!(claimed.job_id, job_id, "the one job due is claimed");
        };
        match step {
            OutboxStep::Send(n) => {
                assert_eq!(n, self.outbox.len());
                let identity_id = self
                    .store
                    .list_identities(self.account_id)
                    .expect("identities")[0]
                    .id;
                let draft_id = self
                    .store
                    .create_draft(&zmail_core::NewDraft {
                        account_id: self.account_id,
                        identity_id,
                        // With a display name or without, which the outbox
                        // keeps apart from the mirror's names (#709).
                        to: vec![match OUTBOX_NAMES[(n / 2) % OUTBOX_NAMES.len()] {
                            "" => OUTBOX_TO[n % OUTBOX_TO.len()].to_owned(),
                            name => format!("{name} <{}>", OUTBOX_TO[n % OUTBOX_TO.len()]),
                        }],
                        cc: Vec::new(),
                        bcc: Vec::new(),
                        subject: format!("Outbox {n}"),
                        body: String::new(),
                        threading: Default::default(),
                    })
                    .expect("draft");
                // The same Message-ID in both stores, given before the
                // first claim would give it a random one.
                self.store
                    .connection()
                    .expect("connection")
                    .execute(
                        "UPDATE drafts SET message_id_header = ?2 WHERE id = ?1",
                        params![draft_id, outbox_message_id(n)],
                    )
                    .expect("message id");
                let job_id = self.store.queue_draft(draft_id).expect("queue");
                claim(&self.store, job_id);
                self.outbox.push((draft_id, job_id));
            }
            OutboxStep::Fail(n) => self
                .store
                .record_outbox_failure(self.outbox[n].1, "refused")
                .expect("failure"),
            OutboxStep::RetryLater(n) => self
                .store
                .record_outbox_retry(self.outbox[n].1, "busy", std::time::Duration::ZERO)
                .expect("retry"),
            OutboxStep::Requeue(n) => self
                .store
                .requeue_interrupted_outbox_job(self.outbox[n].1)
                .expect("requeue"),
            OutboxStep::Resume(n) => {
                let job_id = self.outbox[n].1;
                let failed = self
                    .store
                    .list_outbox_jobs(Some(self.account_id))
                    .expect("jobs")
                    .into_iter()
                    .any(|job| job.id == job_id && job.state == zmail_core::OutboxJobState::Failed);
                if failed {
                    self.store.retry_outbox_job(job_id).expect("retry");
                }
                claim(&self.store, job_id);
            }
            OutboxStep::Sent(n) => self
                .store
                .record_outbox_sent(self.outbox[n].1)
                .expect("sent"),
        }
    }

    /// How many copies of outbox draft `n` are mirrored outside Spam.
    fn counted_copies(&self, n: usize) -> usize {
        let conn = self.store.connection().expect("connection");
        conn.query_row(
            "SELECT COUNT(*) FROM messages JOIN threads ON threads.id = messages.thread_id \
             JOIN mailboxes ON mailboxes.id = threads.mailbox_id \
             WHERE mailboxes.account_id = ?1 AND mailboxes.name <> 'Spam' \
               AND messages.message_id_header = ?2",
            params![self.account_id, outbox_message_id(n)],
            |row| row.get(0),
        )
        .expect("copies")
    }

    /// Of the addresses the outbox has named, how many are shown under
    /// the outbox's name, and how many under another (the mirror's,
    /// newer).
    fn outbox_names_shown(&self) -> (usize, usize) {
        let conn = self.store.connection().expect("connection");
        conn.query_row(
            "SELECT COALESCE(SUM(display_name = outbox_display_name), 0), \
                    COALESCE(SUM(display_name <> outbox_display_name), 0) \
             FROM address_history WHERE account_id = ?1 AND outbox_display_name <> ''",
            params![self.account_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("names")
    }

    /// Every address history row of the account.
    pub(super) fn history(&self) -> Vec<String> {
        let conn = self.store.connection().expect("connection");
        let mut statement = conn
            .prepare(
                "SELECT address || '|' || display_name || '|' || sent_count || '|' \
                 || received_count || '|' || COALESCE(mirror_last_used_at, '-') || '|' \
                 || COALESCE(mirror_named_at, '-') || '|' || outbox_sent_count \
                 FROM address_history WHERE account_id = ?1 ORDER BY address",
            )
            .expect("statement");
        statement
            .query_map(params![self.account_id], |row| row.get(0))
            .expect("rows")
            .collect::<rusqlite::Result<Vec<String>>>()
            .expect("history")
    }

    /// Every `address_history_times` row of the account (#629).
    pub(super) fn times(&self) -> Vec<String> {
        let conn = self.store.connection().expect("connection");
        let mut statement = conn
            .prepare(
                "SELECT address || '|' || named || '|' || used_at || '|' || name || '|' || uses \
                 FROM address_history_times WHERE account_id = ?1 \
                 ORDER BY address, named, used_at, name",
            )
            .expect("statement");
        statement
            .query_map(params![self.account_id], |row| row.get(0))
            .expect("rows")
            .collect::<rusqlite::Result<Vec<String>>>()
            .expect("times")
    }

    /// Each mailbox's stored counters.
    pub(super) fn counters(&self) -> Vec<(String, usize, usize)> {
        let mut counters: Vec<(String, usize, usize)> = self
            .store
            .list_mailboxes(self.account_id)
            .expect("mailboxes")
            .into_iter()
            .map(|mailbox| (mailbox.name, mailbox.total_threads, mailbox.unread_threads))
            .collect();
        counters.sort();
        counters
    }

    /// Each mailbox's threads, counted.
    pub(super) fn counted(&self) -> Vec<(String, usize, usize)> {
        let conn = self.store.connection().expect("connection");
        let mut statement = conn
            .prepare(
                "SELECT name, \
                   (SELECT COUNT(*) FROM threads WHERE mailbox_id = mailboxes.id), \
                   (SELECT COUNT(*) FROM threads WHERE mailbox_id = mailboxes.id \
                      AND unread_count > 0) \
                 FROM mailboxes WHERE account_id = ?1 ORDER BY name",
            )
            .expect("statement");
        statement
            .query_map(params![self.account_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .expect("rows")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("counts")
    }

    /// The history after rebuilding it from the mirror.
    pub(super) fn rebuilt_history(&self) -> Vec<String> {
        {
            let mut conn = self.store.connection().expect("connection");
            let transaction = conn.transaction().expect("transaction");
            rebuild_account_address_history(&transaction, self.account_id).expect("rebuild");
            transaction.commit().expect("commit");
        }
        self.history()
    }

    /// The history a rebuild from the mirror gives, without keeping it.
    pub(super) fn rebuilt_history_unkept(&self) -> Vec<String> {
        let mut conn = self.store.connection().expect("connection");
        let transaction = conn.transaction().expect("transaction");
        rebuild_account_address_history(&transaction, self.account_id).expect("rebuild");
        let mut statement = transaction
            .prepare(
                "SELECT address || '|' || display_name || '|' || sent_count || '|' \
                 || received_count || '|' || COALESCE(mirror_last_used_at, '-') || '|' \
                 || COALESCE(mirror_named_at, '-') || '|' || outbox_sent_count \
                 FROM address_history WHERE account_id = ?1 ORDER BY address",
            )
            .expect("statement");
        statement
            .query_map(params![self.account_id], |row| row.get(0))
            .expect("rows")
            .collect::<rusqlite::Result<Vec<String>>>()
            .expect("history")
    }

    /// Everything the account's mirror holds that a reader sees, without
    /// row ids: each mailbox and its counters, each thread, each message
    /// with its local state, the queued write-backs, and the address
    /// history. Two stores with the same dump hold the same mail.
    pub(super) fn dump(&self) -> Vec<String> {
        let conn = self.store.connection().expect("connection");
        let rows = |sql: &str| -> Vec<String> {
            let mut statement = conn.prepare(sql).expect("statement");
            let mut rows = statement
                .query_map(params![self.account_id], |row| row.get::<_, String>(0))
                .expect("rows")
                .collect::<rusqlite::Result<Vec<String>>>()
                .expect("dump");
            rows.sort();
            rows
        };
        let mut dump = rows(
            "SELECT 'mailbox|' || name || '|' || COALESCE(role, '-') || '|' || sort_order \
               || '|' || total_threads || '|' || unread_threads \
             FROM mailboxes WHERE account_id = ?1",
        );
        dump.extend(rows(
            "SELECT 'thread|' || mailboxes.name || '|' || COALESCE(threads.remote_thread_id, '-') \
               || '|' || threads.subject || '|' || threads.participants || '|' || threads.preview \
               || '|' || threads.is_flagged || '|' || threads.has_attachments \
               || '|' || threads.message_count || '|' || threads.unread_count \
               || '|' || threads.latest_message_at \
               || '|' || COALESCE((SELECT remote_id FROM messages \
                                   WHERE messages.id = threads.latest_message_id), '-') \
             FROM threads JOIN mailboxes ON mailboxes.id = threads.mailbox_id \
             WHERE mailboxes.account_id = ?1",
        ));
        dump.extend(rows(
            "SELECT 'message|' || mailboxes.name || '|' || COALESCE(threads.remote_thread_id, '-') \
               || '|' || COALESCE(messages.remote_id, '-') || '|' || messages.sender \
               || '|' || messages.recipients || '|' || messages.subject \
               || '|' || messages.received_at || '|' || messages.is_read \
               || '|' || messages.is_flagged || '|' || COALESCE(messages.message_id_header, '-') \
             FROM messages JOIN threads ON threads.id = messages.thread_id \
             JOIN mailboxes ON mailboxes.id = threads.mailbox_id \
             WHERE mailboxes.account_id = ?1",
        ));
        dump.extend(rows(
            "SELECT 'op|' || op || '|' || COALESCE(source_mailbox, '-') || '|' || remote_id \
               || '|' || COALESCE(target_mailbox, '-') || '|' || state \
             FROM pending_ops WHERE account_id = ?1",
        ));
        drop(conn);
        dump.extend(
            self.history()
                .into_iter()
                .map(|row| format!("history|{row}")),
        );
        dump.extend(self.times().into_iter().map(|row| format!("times|{row}")));
        dump
    }
}

/// The next write of a random session: a backfill stretch, an event
/// batch (new mail, moves, deletions, read changes, a message back under
/// a new id, a changed sender, mailbox and address changes), a full
/// resync, or something the user does.
pub(super) fn next_write(
    random: &mut Random,
    server: &mut BTreeMap<String, ServerMessage>,
    listed: &mut BTreeSet<String>,
    next_number: &mut usize,
    outbox: &mut Outbox,
) -> Write {
    let conversation = |random: &mut Random| format!("c{}", random.below(12));
    let mailbox = |random: &mut Random| MAILBOXES[random.below(MAILBOXES.len())].0;
    if random.chance(15) {
        return next_outbox_write(random, server, listed, next_number, outbox);
    }
    match random.below(100) {
        // A stretch of mail the mirror does not hold yet.
        0..=34 => {
            let mut stretch = Vec::new();
            for _ in 0..1 + random.below(6) {
                let id = format!("m{next_number}");
                server.insert(id.clone(), ServerMessage::random(random, *next_number % 36));
                listed.insert(id.clone());
                stretch.push(id);
                *next_number += 1;
            }
            Write::Merge(snapshot(mailboxes_of(
                server.iter().filter(|(id, _)| stretch.contains(id)),
            )))
        }
        // A stretch listed again, some of it read since.
        35..=44 => {
            let again: Vec<String> = listed
                .iter()
                .filter(|_| random.chance(30))
                .cloned()
                .collect();
            for id in &again {
                if let Some(message) = server.get_mut(id)
                    && random.chance(40)
                {
                    message.read = !message.read;
                }
            }
            Write::Merge(snapshot(mailboxes_of(
                server.iter().filter(|(id, _)| again.contains(id)),
            )))
        }
        // An event batch.
        45..=74 => {
            let mut touched = BTreeSet::new();
            let mut delta = MailDelta::default();
            for _ in 0..1 + random.below(4) {
                let known: Vec<String> = listed.iter().cloned().collect();
                let pick = (!known.is_empty()).then(|| known[random.below(known.len())].clone());
                match (random.below(8), pick) {
                    // New mail.
                    (0..=2, _) | (_, None) => {
                        let id = format!("m{next_number}");
                        server.insert(id.clone(), ServerMessage::random(random, *next_number % 36));
                        listed.insert(id.clone());
                        touched.insert(id);
                        *next_number += 1;
                    }
                    // Moved to other mailboxes.
                    (3, Some(id)) => {
                        if let Some(message) = server.get_mut(&id) {
                            message.places = ServerMessage::random(random, 0).places;
                        }
                        touched.insert(id);
                    }
                    // Deleted.
                    (4, Some(id)) => {
                        server.remove(&id);
                        listed.remove(&id);
                        touched.insert(id);
                    }
                    // Read or unread.
                    (5, Some(id)) => {
                        if let Some(message) = server.get_mut(&id) {
                            message.read = !message.read;
                        }
                        touched.insert(id);
                    }
                    // Back under a new remote id, as a move is on some
                    // servers.
                    (6, Some(id)) => {
                        if let Some(message) = server.remove(&id) {
                            let twin = format!("m{next_number}");
                            *next_number += 1;
                            server.insert(twin.clone(), message);
                            listed.insert(twin.clone());
                            touched.insert(twin);
                        }
                        listed.remove(&id);
                        touched.insert(id);
                    }
                    // Another sender.
                    (_, Some(id)) => {
                        if let Some(message) = server.get_mut(&id) {
                            message.sender = PEOPLE[random.below(PEOPLE.len())].to_owned();
                        }
                        touched.insert(id);
                    }
                }
            }
            if random.chance(6) {
                delta.removed.push("Labels/Later".to_owned());
                for message in server.values_mut() {
                    message.places.remove("Labels/Later");
                }
            }
            if random.chance(4) {
                delta.renamed.push(MailboxRename {
                    from: "Archive".to_owned(),
                    to: "Archive".to_owned(),
                    parent: None,
                });
            }
            if random.chance(8) {
                let mut identities = vec![NewIdentity {
                    display_name: "Private Desk".to_owned(),
                    email_address: OWN.to_owned(),
                    signature: String::new(),
                    is_primary: true,
                }];
                // The alias comes and goes, and with it whether mail from
                // it counts as sent.
                if random.chance(50) {
                    identities.push(NewIdentity {
                        display_name: "Private Alias".to_owned(),
                        email_address: ALIAS.to_owned(),
                        signature: String::new(),
                        is_primary: false,
                    });
                }
                delta.identities = Some(identities);
            }
            delta.mailboxes = mailboxes_of(server.iter().filter(|(id, _)| touched.contains(*id)));
            delta.message_ids = touched.into_iter().collect();
            Write::Delta(delta)
        }
        // A full resync of what has been listed.
        75..=79 => Write::Replace(snapshot(mailboxes_of(
            server.iter().filter(|(id, _)| listed.contains(*id)),
        ))),
        80..=86 => Write::Delete(mailbox(random), conversation(random)),
        87..=93 => Write::Move(
            mailbox(random),
            conversation(random),
            if random.chance(50) { "Spam" } else { "Archive" },
        ),
        _ => Write::Read(mailbox(random), conversation(random), random.chance(50)),
    }
}

/// A listed message's headers read again under another Message-ID: one
/// of the outbox's, which puts it among the mail sent from here or the
/// copies of a send not yet made, another, or none. The server has the
/// message so, for later writes to list it again.
fn next_header_read(
    random: &mut Random,
    server: &mut BTreeMap<String, ServerMessage>,
    listed: &BTreeSet<String>,
    outbox: &Outbox,
) -> Write {
    let known: Vec<&String> = listed.iter().collect();
    let remote_id = known[random.below(known.len())].clone();
    let message_id = match random.below(10) {
        0..=4 if outbox.drafts > 0 => Some(outbox_message_id(random.below(outbox.drafts))),
        0..=6 => Some(format!("other-{}@example.com", random.below(4))),
        _ => None,
    };
    let was = server
        .get_mut(&remote_id)
        .and_then(|message| std::mem::replace(&mut message.message_id, message_id.clone()));
    Write::Headers(HeaderRead {
        remote_id,
        message_id,
        hydrate: random.chance(50),
        was,
    })
}

/// The outbox's next step, or the copy of one of its drafts reaching the
/// server (in Sent, as a JMAP server keeps it while sending, or as a
/// send that failed after the server had it), written as a stretch. The
/// copy is then on the server like any other mail, for later writes to
/// move, delete or list again.
fn next_outbox_write(
    random: &mut Random,
    server: &mut BTreeMap<String, ServerMessage>,
    listed: &mut BTreeSet<String>,
    next_number: &mut usize,
    outbox: &mut Outbox,
) -> Write {
    let copy_of = |random: &mut Random,
                   server: &mut BTreeMap<String, ServerMessage>,
                   listed: &mut BTreeSet<String>,
                   next_number: &mut usize,
                   draft: usize| {
        let id = format!("m{next_number}");
        *next_number += 1;
        server.insert(id.clone(), ServerMessage::copy(random, draft));
        listed.insert(id.clone());
        Write::Merge(snapshot(mailboxes_of(
            server.iter().filter(|(stored, _)| **stored == id),
        )))
    };
    match outbox.active {
        None if outbox.drafts > 0 && random.chance(30) => {
            // A copy of a draft already sent.
            let draft = random.below(outbox.drafts);
            copy_of(random, server, listed, next_number, draft)
        }
        None => {
            let n = outbox.drafts;
            outbox.drafts += 1;
            outbox.active = Some((n, OutboxPhase::Sending));
            Write::Outbox(OutboxStep::Send(n))
        }
        Some((n, _)) if random.chance(35) => copy_of(random, server, listed, next_number, n),
        Some((n, OutboxPhase::Sending)) => {
            let (step, next) = match random.below(4) {
                0 => (OutboxStep::Fail(n), Some((n, OutboxPhase::Stopped))),
                1 => (OutboxStep::RetryLater(n), Some((n, OutboxPhase::Stopped))),
                2 => (OutboxStep::Requeue(n), Some((n, OutboxPhase::Stopped))),
                _ => (OutboxStep::Sent(n), None),
            };
            outbox.active = next;
            Write::Outbox(step)
        }
        Some((n, OutboxPhase::Stopped)) => {
            outbox.active = Some((n, OutboxPhase::Sending));
            Write::Outbox(OutboxStep::Resume(n))
        }
    }
}

/// Whatever is written, in whatever order, the counters and the history
/// are what counting and rebuilding after every write give, and what a
/// rebuild from the mirror gives. That holds after every write, the
/// user's and the outbox's too: a conversation deleted for good (the
/// account has no Trash) or moved into or out of Spam, and a send that
/// stops without being sent or starts again after its copy synced,
/// change the history at once (#629). So do a message's headers read
/// again under another Message-ID, which can make it a copy of a send
/// from here or stop it being one, and the names the outbox gives its
/// recipients, which compete with the mirror's (#709). Only a change to
/// the account's own addresses rebuilds it.
///
/// A full snapshot is written in transactions of five rows (#629), and
/// gives exactly the store that writing it in one transaction gives;
/// one in two is first stopped after a random number of transactions,
/// as a sync that fails part way, and then written again whole, as the
/// next sync does, with the same result.
#[test]
fn any_sequence_of_writes_matches_counting_and_rebuilding_every_time() {
    let mut saved_rebuilds = 0;
    // Sends that stopped or started again with a copy the history counts
    // or will.
    let mut copies_followed = 0;
    // Header reads that moved a message into or out of the outbox's.
    let mut outbox_ids_read = 0;
    // Steps that ended with an outbox name shown, and with a mirror name
    // shown for an address the outbox named.
    let (mut outbox_names_shown, mut mirror_names_shown) = (0, 0);
    let mut interrupted = 0;
    for seed in 0..8 {
        // A new account's history starts stale, and a change to its own
        // addresses marks it stale: those rebuild, nothing else does.
        let mut stale_marks = 1;
        let mut random = Random(seed * 7_919 + 1);
        let mut incremental = Mirror::new(false);
        let mut counting = Mirror::new(true);
        let mut single = Mirror::new(false);
        single.single_transaction = true;
        let mut server = BTreeMap::new();
        let mut listed = BTreeSet::new();
        let mut next_number = 0;
        let mut outbox = Outbox::default();
        for step in 0..80 {
            let write = if random.chance(8) && !listed.is_empty() {
                next_header_read(&mut random, &mut server, &listed, &outbox)
            } else {
                next_write(
                    &mut random,
                    &mut server,
                    &mut listed,
                    &mut next_number,
                    &mut outbox,
                )
            };
            if let Write::Delta(delta) = &write
                && delta.identities.is_some()
            {
                stale_marks += 1;
            }
            if let Write::Outbox(
                OutboxStep::Fail(n)
                | OutboxStep::RetryLater(n)
                | OutboxStep::Requeue(n)
                | OutboxStep::Resume(n),
            ) = &write
                && incremental.counted_copies(*n) > 0
            {
                copies_followed += 1;
            }
            if let Write::Headers(read) = &write {
                let outbox_id =
                    |id: &Option<String>| id.as_deref().is_some_and(|id| id.starts_with("outbox-"));
                if read.message_id != read.was
                    && (outbox_id(&read.message_id) || outbox_id(&read.was))
                {
                    outbox_ids_read += 1;
                }
            }
            if matches!(write, Write::Replace(_)) && random.chance(50) {
                incremental.interrupt = Some(random.below(8));
            }
            incremental.apply(&write);
            counting.apply(&write);
            single.apply(&write);
            assert_eq!(
                incremental.dump(),
                single.dump(),
                "the store, seed {seed} step {step}"
            );
            assert_eq!(
                incremental.history(),
                counting.history(),
                "address history, seed {seed} step {step}"
            );
            assert_eq!(
                incremental.times(),
                counting.times(),
                "address history times, seed {seed} step {step}"
            );
            assert_eq!(
                incremental.counters(),
                counting.counters(),
                "counters, seed {seed} step {step}"
            );
            assert_eq!(
                incremental.counters(),
                incremental.counted(),
                "counted threads, seed {seed} step {step}"
            );
            // A rebuild now, after the outbox's writes too, gives the same
            // history, names included (#709).
            assert_eq!(
                incremental.history(),
                incremental.rebuilt_history_unkept(),
                "rebuilt address history, seed {seed} step {step}"
            );
            let (outbox_shown, mirror_shown) = incremental.outbox_names_shown();
            outbox_names_shown += outbox_shown;
            mirror_names_shown += mirror_shown;
        }
        let history = incremental.history();
        let times = incremental.times();
        assert_eq!(history, incremental.rebuilt_history(), "seed {seed}");
        assert_eq!(times, incremental.times(), "seed {seed}");
        assert!(!history.is_empty());
        assert!(
            incremental.rebuilds <= stale_marks,
            "seed {seed}: {} rebuilds, {stale_marks} stale marks",
            incremental.rebuilds
        );
        saved_rebuilds += counting.rebuilds - incremental.rebuilds;
        interrupted += incremental.interrupted;
    }
    eprintln!("{interrupted} full snapshots stopped part way and written again");
    assert!(interrupted > 3, "{interrupted} snapshots stopped part way");
    eprintln!("{saved_rebuilds} rebuilds saved, {copies_followed} sends with copies followed");
    assert!(copies_followed > 10, "{copies_followed} sends with copies");
    eprintln!(
        "{outbox_ids_read} header reads into or out of the outbox's Message-IDs; \
         {outbox_names_shown} outbox names and {mirror_names_shown} newer mirror names shown"
    );
    assert!(outbox_ids_read > 10, "{outbox_ids_read} header reads");
    assert!(outbox_names_shown > 20, "{outbox_names_shown} outbox names");
    assert!(mirror_names_shown > 20, "{mirror_names_shown} mirror names");
    // Every write that changes mail rebuilt before; now only the few that
    // change the account's addresses do.
    assert!(saved_rebuilds > 400, "{saved_rebuilds} rebuilds saved");
}

fn message(id: &str, sender: &str, recipients: &str, at: &str) -> (String, ServerMessage) {
    (
        id.to_owned(),
        ServerMessage {
            conversation: format!("conversation-{id}"),
            sender: sender.to_owned(),
            recipients: recipients.to_owned(),
            received_at: at.to_owned(),
            read: true,
            places: BTreeSet::from(["All Mail", "INBOX"]),
            message_id: None,
        },
    )
}

fn stretch(messages: &[(String, ServerMessage)]) -> Write {
    Write::Merge(snapshot(mailboxes_of(
        messages.iter().map(|(id, message)| (id, message)),
    )))
}

#[test]
fn a_stretch_of_older_mail_adds_to_the_history_without_a_rebuild() {
    let mut mirror = Mirror::new(false);
    mirror.apply(&Write::Replace(snapshot(mailboxes_of(
        [message(
            "m2",
            "Ann Archer <ann@example.com>",
            OWN,
            "2026-10-02T00:00:00+00:00",
        )]
        .iter()
        .map(|(id, message)| (id, message)),
    ))));
    assert_eq!(mirror.rebuilds, 1, "a full snapshot rebuilds");

    // Older mail: Ann under an older name, and someone new.
    mirror.apply(&stretch(&[
        message(
            "m1",
            "Ann <ann@example.com>",
            OWN,
            "2026-09-01T00:00:00+00:00",
        ),
        message(
            "m0",
            "Bea <bea@example.com>",
            OWN,
            "2026-08-01T00:00:00+00:00",
        ),
    ]));
    assert_eq!(mirror.rebuilds, 1, "an additive stretch does not");
    // Each message is in All Mail and the Inbox, and counts in both.
    assert_eq!(
        mirror.history(),
        [
            "ann@example.com|Ann Archer|0|4|2026-10-02T00:00:00Z|2026-10-02T00:00:00Z|0",
            "bea@example.com|Bea|0|2|2026-08-01T00:00:00Z|2026-08-01T00:00:00Z|0",
        ]
    );
    assert_eq!(mirror.history(), mirror.rebuilt_history());

    // Merging the same stretch again changes nothing and counts nothing.
    mirror.apply(&stretch(&[message(
        "m1",
        "Ann <ann@example.com>",
        OWN,
        "2026-09-01T00:00:00+00:00",
    )]));
    assert_eq!(mirror.history()[0].split('|').nth(3), Some("4"));
}

#[test]
fn a_message_back_under_a_new_remote_id_is_not_counted_twice() {
    let mut mirror = Mirror::new(false);
    let original = message(
        "m1",
        "Ann <ann@example.com>",
        OWN,
        "2026-09-01T00:00:00+00:00",
    );
    mirror.apply(&stretch(std::slice::from_ref(&original)));
    assert_eq!(mirror.history()[0].split('|').nth(3), Some("2"));

    // The same message, moved on the server and listed under a new id.
    let mut twin = original.1.clone();
    twin.places = BTreeSet::from(["All Mail", "Archive"]);
    let twin = ("m1-moved".to_owned(), twin);
    let rebuilds = mirror.rebuilds;
    mirror.apply(&Write::Delta(MailDelta {
        mailboxes: mailboxes_of([(&twin.0, &twin.1)]),
        message_ids: vec!["m1".to_owned(), "m1-moved".to_owned()],
        ..MailDelta::default()
    }));
    assert_eq!(mirror.rebuilds, rebuilds, "removed mail does not rebuild");
    assert_eq!(
        mirror.history(),
        ["ann@example.com|Ann|0|2|2026-09-01T00:00:00Z|2026-09-01T00:00:00Z|0"]
    );
    assert_eq!(mirror.history(), mirror.rebuilt_history());
}

#[test]
fn what_the_user_removes_leaves_the_history_at_once() {
    let mut mirror = Mirror::new(false);
    let empty = |name: &str, role: &str| MailboxSnapshot {
        name: name.to_owned(),
        role: Some(role.to_owned()),
        ..MailboxSnapshot::default()
    };
    mirror.apply(&Write::Merge(snapshot(vec![
        empty("Spam", "junk"),
        empty("Archive", "archive"),
    ])));
    mirror.apply(&stretch(&[
        message(
            "m1",
            "Ann <ann@example.com>",
            OWN,
            "2026-09-01T00:00:00+00:00",
        ),
        message(
            "m2",
            "Bea <bea@example.com>",
            OWN,
            "2026-09-02T00:00:00+00:00",
        ),
        message(
            "m3",
            "Ann Archer <ann@example.com>",
            OWN,
            "2026-09-03T00:00:00+00:00",
        ),
    ]));
    // A new account's history starts stale, so its first write rebuilt.
    assert_eq!(mirror.rebuilds, 1);
    assert_eq!(
        mirror.history()[0],
        "ann@example.com|Ann Archer|0|4|2026-09-03T00:00:00Z|2026-09-03T00:00:00Z|0"
    );

    // Ann's newest message deleted here for good from both of its
    // mailboxes (the account has no Trash): her last use and name go back
    // to the message before.
    mirror.apply(&Write::Delete("INBOX", "conversation-m3".to_owned()));
    mirror.apply(&Write::Delete("All Mail", "conversation-m3".to_owned()));
    assert_eq!(
        mirror.history(),
        [
            "ann@example.com|Ann|0|2|2026-09-01T00:00:00Z|2026-09-01T00:00:00Z|0",
            "bea@example.com|Bea|0|2|2026-09-02T00:00:00Z|2026-09-02T00:00:00Z|0",
        ]
    );
    // Bea's moved into Spam from the Inbox, then from All Mail: she goes.
    mirror.apply(&Write::Move("INBOX", "conversation-m2".to_owned(), "Spam"));
    assert_eq!(mirror.history()[1].split('|').nth(3), Some("1"));
    mirror.apply(&Write::Move(
        "All Mail",
        "conversation-m2".to_owned(),
        "Spam",
    ));
    assert_eq!(mirror.history().len(), 1);
    assert_eq!(mirror.history(), mirror.rebuilt_history());
    // And back out of Spam into the Archive: she is back as she was.
    mirror.apply(&Write::Move(
        "Spam",
        "conversation-m2".to_owned(),
        "Archive",
    ));
    assert_eq!(
        mirror.history()[1],
        "bea@example.com|Bea|0|1|2026-09-02T00:00:00Z|2026-09-02T00:00:00Z|0"
    );
    assert_eq!(mirror.rebuilds, 1, "no change rebuilt");
    assert_eq!(mirror.history(), mirror.rebuilt_history());
}

#[test]
fn a_time_written_another_way_is_followed_without_a_rebuild() {
    let mut mirror = Mirror::new(false);
    mirror.apply(&stretch(&[message(
        "m1",
        "Ann <ann@example.com>",
        OWN,
        "2026-09-01T00:00:00+00:00",
    )]));
    let rebuilds = mirror.rebuilds;
    // The same second, written with another offset and a fraction, under
    // a greater name: the names tie on the time, so the greater wins.
    mirror.apply(&stretch(&[message(
        "m2",
        "Anne <ann@example.com>",
        OWN,
        "2026-09-01T02:00:00.25+02:00",
    )]));
    assert_eq!(mirror.rebuilds, rebuilds);
    assert_eq!(
        mirror.history(),
        ["ann@example.com|Anne|0|4|2026-09-01T00:00:00Z|2026-09-01T00:00:00Z|0"]
    );
    assert_eq!(mirror.history(), mirror.rebuilt_history());
    // Taking it away again leaves the first name.
    mirror.apply(&Write::Delete("INBOX", "conversation-m2".to_owned()));
    mirror.apply(&Write::Delete("All Mail", "conversation-m2".to_owned()));
    assert_eq!(
        mirror.history(),
        ["ann@example.com|Ann|0|2|2026-09-01T00:00:00Z|2026-09-01T00:00:00Z|0"]
    );
    assert_eq!(mirror.history(), mirror.rebuilt_history());
}

/// A row the history never counted is taken away: the history had
/// drifted from the mirror, so the sync's write rebuilds it, and the
/// user's change marks it stale for the next sync instead of rebuilding
/// on the window's thread.
#[test]
fn taking_away_what_was_never_counted_rebuilds() {
    let mut mirror = Mirror::new(false);
    mirror.apply(&stretch(&[
        message(
            "m1",
            "Ann <ann@example.com>",
            OWN,
            "2026-09-01T00:00:00+00:00",
        ),
        message(
            "m2",
            "Bea <bea@example.com>",
            OWN,
            "2026-09-02T00:00:00+00:00",
        ),
    ]));
    let forget = |mirror: &Mirror, address: &str| {
        let conn = mirror.store.connection().expect("connection");
        conn.execute(
            "DELETE FROM address_history_times WHERE address = ?1",
            params![address],
        )
        .expect("forgotten");
    };
    forget(&mirror, "ann@example.com");
    let rebuilds = mirror.rebuilds;
    mirror.apply(&Write::Delete("INBOX", "conversation-m1".to_owned()));
    assert_eq!(
        mirror.rebuilds, rebuilds,
        "the user's change does not rebuild"
    );
    mirror.apply(&stretch(&[message(
        "m3",
        "Cy <cy@example.org>",
        OWN,
        "2026-09-03T00:00:00+00:00",
    )]));
    assert_eq!(mirror.rebuilds, rebuilds + 1, "the next sync's write does");
    assert_eq!(mirror.history(), mirror.rebuilt_history());

    forget(&mirror, "bea@example.com");
    mirror.apply(&Write::Delta(MailDelta {
        message_ids: vec!["m2".to_owned()],
        ..MailDelta::default()
    }));
    assert_eq!(
        mirror.rebuilds,
        rebuilds + 2,
        "a sync's write rebuilds at once"
    );
    assert_eq!(mirror.history(), mirror.rebuilt_history());
}

/// Runs `write` and returns the SQLite virtual machine steps the store's
/// connections on this thread ran for it: a measure of the work that
/// does not depend on the machine or on what else it is doing.
fn steps(store: &LocalStore, write: impl FnOnce()) -> u64 {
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
    write();
    install(None);
    counter.load(Ordering::Relaxed)
}

/// A Proton-shaped mirror of `messages` messages and the steps it takes
/// to write the next stretch into it: merged as the backfill merges it,
/// written as a relist delta of mail the mirror does not hold, that delta
/// again, when it changes nothing, and merged while counting the
/// mailboxes and rebuilding the history as every stretch did before.
/// With `statistics`, the query planner's statistics are gathered once
/// the mirror is seeded, as the app does (#650).
fn stretch_steps(messages: usize, statistics: bool) -> [u64; 4] {
    let store = LocalStore::open_ephemeral().expect("store should open");
    let account_id = store
        .create_demo_account(ProtocolKind::Proton)
        .expect("account should be created");
    let mut held = 0;
    while held < messages {
        let end = messages.min(held + 4 * PROTON_STRETCH_MESSAGES);
        store
            .merge_account_snapshot(account_id, &proton_mirror_stretch(OWN, held..end))
            .expect("the mirror should grow");
        held = end;
    }
    if statistics {
        store.optimize().expect("the statistics are gathered");
    }

    let merged = steps(&store, || {
        store
            .merge_account_snapshot(
                account_id,
                &proton_mirror_stretch(OWN, held..held + PROTON_STRETCH_MESSAGES),
            )
            .expect("merge");
    });
    held += PROTON_STRETCH_MESSAGES;
    let delta = proton_mirror_relist(OWN, held..held + PROTON_STRETCH_MESSAGES);
    let relisted_new = steps(&store, || {
        store.apply_mail_delta(account_id, &delta).expect("delta");
    });
    let relisted_same = steps(&store, || {
        store.apply_mail_delta(account_id, &delta).expect("delta");
    });
    held += PROTON_STRETCH_MESSAGES;
    ALWAYS_REBUILD.with(|always| always.set(true));
    let counting = steps(&store, || {
        store
            .merge_account_snapshot(
                account_id,
                &proton_mirror_stretch(OWN, held..held + PROTON_STRETCH_MESSAGES),
            )
            .expect("merge");
    });
    ALWAYS_REBUILD.with(|always| always.set(false));
    [merged, relisted_new, relisted_same, counting]
}

/// The scaling guard of #478: writing a stretch into a mirror sixteen
/// times larger must not take much more work. Before the fix every
/// stretch read the whole mirror three times over (the mailbox's threads
/// to match against, its threads again to count them, and every message
/// to rebuild the address history), so the work grew with the mirror and
/// a backfill was quadratic.
#[test]
fn writing_a_stretch_costs_the_same_in_a_small_and_a_large_mirror() {
    const SMALL: usize = 2 * PROTON_STRETCH_MESSAGES;
    const LARGE: usize = 16 * SMALL;
    // Without the query planner's statistics, as every store was before
    // #650, then with them.
    let mut without = None;
    for statistics in [false, true] {
        let small = stretch_steps(SMALL, statistics);
        let large = stretch_steps(LARGE, statistics);
        for (name, small, large) in [
            ("a merged stretch", small[0], large[0]),
            ("a relisted stretch of new mail", small[1], large[1]),
            (
                "a relisted stretch that changes nothing",
                small[2],
                large[2],
            ),
        ] {
            eprintln!(
                "{name}, statistics {statistics}: {small} steps into {SMALL} messages, \
                 {large} into {LARGE}"
            );
            // Deeper indexes cost a little more; reading the mirror would
            // cost several times more.
            assert!(
                large * 4 < small * 5,
                "{name}, statistics {statistics}, took {small} steps into a mirror of \
                 {SMALL} messages and {large} into one of {LARGE}"
            );
        }
        without.get_or_insert((small, large));
    }
    let (small, large) = without.expect("measured without statistics");

    // The measure sees what it guards against: counting and rebuilding on
    // every stretch, as before, costs far more in the larger mirror.
    eprintln!(
        "counting and rebuilding: {} steps into {SMALL} messages, {} into {LARGE}",
        small[3], large[3]
    );
    assert!(large[3] > 2 * small[3]);
}

/// A Proton account seeded as the window's benchmarks seed it (#137): an
/// Inbox of `conversations` synthetic one-message conversations, written
/// as a full snapshot, then a first stretch of older mail. Returns the
/// store, the account and the positions held.
fn seeded_proton_mirror(conversations: usize) -> (LocalStore, i64, usize) {
    let store = LocalStore::open_ephemeral().expect("store should open");
    let account_id = store
        .create_demo_account(ProtocolKind::Proton)
        .expect("account should be created");
    let spec = SyntheticMailboxSpec {
        mailbox_count: 1,
        threads_per_mailbox: conversations,
        messages_per_thread: 1,
        average_body_bytes: 200,
    };
    let mut inbox = spec
        .snapshot(7, 0)
        .mailboxes
        .into_iter()
        .next()
        .expect("one mailbox");
    inbox.name = "INBOX".to_owned();
    inbox.role = Some("inbox".to_owned());
    store
        .replace_account_snapshot(account_id, &snapshot(vec![inbox]))
        .expect("the Inbox is written");
    store
        .merge_account_snapshot(
            account_id,
            &proton_mirror_stretch(OWN, 0..PROTON_STRETCH_MESSAGES),
        )
        .expect("the first stretch is written");
    (store, account_id, PROTON_STRETCH_MESSAGES)
}

/// #624: an Archive, a Delete into the Trash and the undo of each move a
/// conversation between mailboxes the address history counts alike, so
/// they leave the history as it was, and the sync write after them adds
/// to it as any other write does. Before, every move marked the history
/// stale, and the next write rebuilt it from the whole mirror: 0.8 s at
/// 100,000 conversations and 5.8 s at a million, past the 5 s a user's
/// change waited for the write lock. Since #629 a move into or out of
/// Spam, and a delete for good, adjust the history themselves, so the
/// write after them is no different either.
#[test]
fn the_sync_write_after_an_archive_costs_what_any_other_does() {
    let (store, account_id, mut held) = seeded_proton_mirror(20_000);
    let mut next_stretch = |store: &LocalStore| {
        let stretch = proton_mirror_stretch(OWN, held..held + PROTON_STRETCH_MESSAGES);
        held += PROTON_STRETCH_MESSAGES;
        let rebuilds = REBUILDS.with(std::cell::Cell::get);
        let steps = steps(store, || {
            store
                .merge_account_snapshot(account_id, &stretch)
                .expect("the stretch is written");
        });
        (steps, REBUILDS.with(std::cell::Cell::get) - rebuilds)
    };
    let role = |role: &str| {
        store
            .mailbox_id_by_role(account_id, role)
            .expect("the mailbox lookup works")
            .expect("the mailbox exists")
    };
    let (inbox, spam) = (role("inbox"), role("junk"));
    let conversation = store.list_threads(inbox, 10..11).expect("the Inbox lists")[0].id;

    let (normal, rebuilt) = next_stretch(&store);
    assert_eq!(rebuilt, 0, "a stretch adds to the history");
    let changes: [(&str, &dyn Fn()); 4] = [
        ("an Archive", &|| {
            store.archive_thread(conversation).expect("archive works");
        }),
        ("its undo", &|| {
            store.move_thread(conversation, inbox).expect("undo works");
        }),
        ("a Delete into the Trash", &|| {
            store.delete_thread(conversation).expect("delete works");
        }),
        ("its undo", &|| {
            store.move_thread(conversation, inbox).expect("undo works");
        }),
    ];
    for (name, change) in changes {
        change();
        let (after, rebuilt) = next_stretch(&store);
        eprintln!("a stretch: {normal} steps; the stretch after {name}: {after} steps");
        assert!(
            after * 2 < normal * 3,
            "the stretch after {name} took {after} steps, against {normal} for a stretch \
             after none"
        );
        assert_eq!(rebuilt, 0, "the stretch after {name} rebuilt the history");
    }

    // Junk is not counted: a move into Spam takes the conversation's mail
    // out of the history, a move out puts it back, and a delete from the
    // Trash takes it out for good, each at once (#629).
    let trash = role("trash");
    let changes: [(&str, &dyn Fn()); 4] = [
        ("a move into Spam", &|| {
            store.move_thread(conversation, spam).expect("move works");
        }),
        ("a move out of Spam", &|| {
            store.move_thread(conversation, inbox).expect("move works");
        }),
        ("a Delete into the Trash", &|| {
            store.delete_thread(conversation).expect("delete works");
        }),
        ("a delete for good from the Trash", &|| {
            assert_eq!(
                store
                    .thread_state(conversation)
                    .expect("state")
                    .map(|state| state.mailbox_id),
                Some(trash)
            );
            store.delete_thread(conversation).expect("delete works");
        }),
    ];
    for (name, change) in changes {
        let rebuilds = REBUILDS.with(std::cell::Cell::get);
        change();
        assert_eq!(
            REBUILDS.with(std::cell::Cell::get),
            rebuilds,
            "{name} rebuilt the history"
        );
        let (after, rebuilt) = next_stretch(&store);
        eprintln!("the stretch after {name}: {after} steps");
        assert!(
            after * 2 < normal * 3,
            "the stretch after {name} took {after} steps, against {normal} for a stretch \
             after none"
        );
        assert_eq!(rebuilt, 0, "the stretch after {name} rebuilt the history");
    }

    let mirror = Mirror::view(store, account_id);
    assert_eq!(mirror.history(), mirror.rebuilt_history());
}

/// A Proton-shaped mirror of `messages` messages, and the steps each
/// change of #629 takes in it: a conversation deleted for good from the
/// Trash, one moved into Spam and one moved out (each with the stretch
/// written after it, which is where the rebuild the change asked for used
/// to run), and a delta of one message deleted on the server.
/// With `statistics`, the query planner's statistics are gathered once
/// the mirror is seeded, as the app does (#650).
fn removal_steps(messages: usize, statistics: bool) -> [u64; 4] {
    let store = LocalStore::open_ephemeral().expect("store should open");
    let account_id = store
        .create_demo_account(ProtocolKind::Proton)
        .expect("account should be created");
    let mut held = 0;
    while held < messages {
        let end = messages.min(held + 4 * PROTON_STRETCH_MESSAGES);
        store
            .merge_account_snapshot(account_id, &proton_mirror_stretch(OWN, held..end))
            .expect("the mirror should grow");
        held = end;
    }
    if statistics {
        store.optimize().expect("the statistics are gathered");
    }
    let role = |role: &str| {
        store
            .mailbox_id_by_role(account_id, role)
            .expect("the mailbox lookup works")
            .expect("the mailbox exists")
    };
    let (inbox, trash, spam) = (role("inbox"), role("trash"), role("junk"));
    let top = |mailbox: i64| store.list_threads(mailbox, 0..1).expect("lists")[0].id;
    let (deleted, moved_in, moved_out) = (top(trash), top(inbox), top(spam));
    let rebuilds = REBUILDS.with(std::cell::Cell::get);
    let mut with_the_next_stretch = |change: &dyn Fn()| {
        let stretch = proton_mirror_stretch(OWN, held..held + PROTON_STRETCH_MESSAGES);
        held += PROTON_STRETCH_MESSAGES;
        steps(&store, || {
            change();
            store
                .merge_account_snapshot(account_id, &stretch)
                .expect("the stretch is written");
        })
    };
    let removed = [
        with_the_next_stretch(&|| store.delete_thread(deleted).expect("delete works")),
        with_the_next_stretch(&|| store.move_thread(moved_in, spam).expect("move works")),
        with_the_next_stretch(&|| store.move_thread(moved_out, inbox).expect("move works")),
        steps(&store, || {
            let delta = MailDelta {
                // The same message in both mirrors.
                message_ids: vec!["proton-message-1000".to_owned()],
                ..MailDelta::default()
            };
            store.apply_mail_delta(account_id, &delta).expect("delta");
        }),
    ];
    if !ALWAYS_REBUILD.with(std::cell::Cell::get) {
        assert_eq!(
            REBUILDS.with(std::cell::Cell::get),
            rebuilds,
            "nothing rebuilt the history"
        );
    }
    let mirror = Mirror::view(store, account_id);
    assert_eq!(mirror.history(), mirror.rebuilt_history());
    removed
}

/// The scaling guard of #629: a change that takes mail out of what the
/// address history counts must cost about the same in a mirror sixteen
/// times larger. Before, each of them rebuilt the history from the whole
/// mirror: the user's change marked it stale for the next sync's write to
/// rebuild, and a sync's write that removed mail rebuilt it itself, about
/// 7 s at a million messages, all of it holding the write lock a window
/// change waits for.
#[test]
fn taking_mail_away_costs_the_same_in_a_small_and_a_large_mirror() {
    const SMALL: usize = 2 * PROTON_STRETCH_MESSAGES;
    const LARGE: usize = 16 * SMALL;
    // Without the query planner's statistics, as every store was before
    // #650, then with them.
    for statistics in [false, true] {
        let small = removal_steps(SMALL, statistics);
        let large = removal_steps(LARGE, statistics);
        for (index, name) in [
            "a delete for good from the Trash, and the next stretch",
            "a move into Spam, and the next stretch",
            "a move out of Spam, and the next stretch",
            "a delta of one message deleted on the server",
        ]
        .into_iter()
        .enumerate()
        {
            let (small, large) = (small[index], large[index]);
            eprintln!(
                "{name}, statistics {statistics}: {small} steps in {SMALL} messages, \
                 {large} in {LARGE}"
            );
            assert!(
                large * 4 < small * 5,
                "{name}, statistics {statistics}, took {small} steps in a mirror of {SMALL} \
                 messages and {large} in one of {LARGE}"
            );
        }
    }

    // The measure sees what it guards against: rebuilding the history on
    // each of these changes, as before, costs far more in the larger
    // mirror.
    ALWAYS_REBUILD.with(|always| always.set(true));
    let (small, large) = (removal_steps(SMALL, false), removal_steps(LARGE, false));
    ALWAYS_REBUILD.with(|always| always.set(false));
    for index in 0..4 {
        eprintln!(
            "rebuilding: {} steps in {SMALL} messages, {} in {LARGE}",
            small[index], large[index]
        );
        assert!(large[index] > 2 * small[index]);
    }
}

/// A Proton-shaped mirror of `messages` messages, a send to Dana whose
/// Sent copy syncs while it is sending, and the steps the outbox's changes
/// take in it, each with the stretch written after it: the send stopping
/// without being sent, when the copy counts again, and its retry starting,
/// when it stops counting.
/// With `statistics`, the query planner's statistics are gathered once
/// the mirror is seeded, as the app does (#650).
fn failed_send_steps(messages: usize, statistics: bool) -> [u64; 2] {
    let store = LocalStore::open_ephemeral().expect("store should open");
    let account_id = store
        .create_demo_account(ProtocolKind::Proton)
        .expect("account should be created");
    let mut held = 0;
    while held < messages {
        let end = messages.min(held + 4 * PROTON_STRETCH_MESSAGES);
        store
            .merge_account_snapshot(account_id, &proton_mirror_stretch(OWN, held..end))
            .expect("the mirror should grow");
        held = end;
    }
    if statistics {
        store.optimize().expect("the statistics are gathered");
    }
    let identity_id = store.list_identities(account_id).expect("identities")[0].id;
    let draft_id = store
        .create_draft(&zmail_core::NewDraft {
            account_id,
            identity_id,
            to: vec!["Dana Scully <dana@example.gov>".to_owned()],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Files".to_owned(),
            body: String::new(),
            threading: Default::default(),
        })
        .expect("draft");
    let job_id = store.queue_draft(draft_id).expect("queue");
    let job = store
        .claim_due_outbox_job(Some(account_id))
        .expect("claim")
        .expect("the job is due");
    assert_eq!(job.job_id, job_id);
    let copy = ServerMessage {
        conversation: "sent-dana".to_owned(),
        sender: format!("Private Desk <{OWN}>"),
        recipients: "Dana Scully <dana@example.gov>".to_owned(),
        received_at: "2026-11-30T09:00:00+00:00".to_owned(),
        read: true,
        places: BTreeSet::from(["All Mail", "Sent"]),
        message_id: job.message.message_id.clone(),
    };
    let id = "sent-copy".to_owned();
    store
        .merge_account_snapshot(account_id, &snapshot(mailboxes_of([(&id, &copy)])))
        .expect("the copy syncs");

    let rebuilds = REBUILDS.with(std::cell::Cell::get);
    let mut with_the_next_stretch = |change: &dyn Fn()| {
        let stretch = proton_mirror_stretch(OWN, held..held + PROTON_STRETCH_MESSAGES);
        held += PROTON_STRETCH_MESSAGES;
        steps(&store, || {
            change();
            store
                .merge_account_snapshot(account_id, &stretch)
                .expect("the stretch is written");
        })
    };
    let changed = [
        with_the_next_stretch(&|| {
            store
                .record_outbox_failure(job_id, "refused")
                .expect("the failure is recorded");
        }),
        with_the_next_stretch(&|| {
            store.retry_outbox_job(job_id).expect("the retry works");
            store
                .claim_due_outbox_job(Some(account_id))
                .expect("claim")
                .expect("the job is due");
        }),
    ];
    if !ALWAYS_REBUILD.with(std::cell::Cell::get) {
        assert_eq!(
            REBUILDS.with(std::cell::Cell::get),
            rebuilds,
            "nothing rebuilt the history"
        );
    }
    let mirror = Mirror::view(store, account_id);
    assert_eq!(mirror.history(), mirror.rebuilt_history());
    changed
}

/// The scaling guard for a send that stops without being sent (#629): it
/// and its retry must cost about the same in a mirror sixteen times
/// larger. Before, the send stopping marked the history stale, and the
/// next sync write rebuilt it from the whole mirror, about 9.6 s at a
/// million messages, holding the write lock a window change waits for.
#[test]
fn a_send_that_stops_costs_the_same_in_a_small_and_a_large_mirror() {
    const SMALL: usize = 2 * PROTON_STRETCH_MESSAGES;
    const LARGE: usize = 16 * SMALL;
    // Without the query planner's statistics, as every store was before
    // #650, then with them.
    for statistics in [false, true] {
        let small = failed_send_steps(SMALL, statistics);
        let large = failed_send_steps(LARGE, statistics);
        for (index, name) in [
            "a send that stopped without being sent, and the next stretch",
            "its retry starting, and the next stretch",
        ]
        .into_iter()
        .enumerate()
        {
            let (small, large) = (small[index], large[index]);
            eprintln!(
                "{name}, statistics {statistics}: {small} steps in {SMALL} messages, \
                 {large} in {LARGE}"
            );
            assert!(
                large * 4 < small * 5,
                "{name}, statistics {statistics}, took {small} steps in a mirror of {SMALL} \
                 messages and {large} in one of {LARGE}"
            );
        }
    }

    // The measure sees what it guards against: rebuilding the history on
    // each of these changes, as before, costs far more in the larger
    // mirror.
    ALWAYS_REBUILD.with(|always| always.set(true));
    let (small, large) = (
        failed_send_steps(SMALL, false),
        failed_send_steps(LARGE, false),
    );
    ALWAYS_REBUILD.with(|always| always.set(false));
    for index in 0..2 {
        eprintln!(
            "rebuilding: {} steps in {SMALL} messages, {} in {LARGE}",
            small[index], large[index]
        );
        assert!(large[index] > 2 * small[index]);
    }
}
