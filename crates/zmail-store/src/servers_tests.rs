//! Changing an account's server settings (#469): what a port change keeps,
//! what a new server resets, and that a failure changes nothing.

use zmail_core::{
    AccountSyncSnapshot, AuthKind, CachePolicySummary, DraftParent, DraftThreading,
    MailboxSnapshot, MessageSnapshot, NewAccount, NewDraft, NewIdentity, OutgoingConfig,
    ProtocolKind, ReplyAction, SubmissionSecurity, SyncPhase, ThreadSnapshot,
    identity_sync::{IdentityValues, ServerIdentity},
};

use super::{ServerSettings, same_mailbox};
use crate::LocalStore;

const ENDPOINT: &str = "imaps://imap.example.test:993";
const USERNAME: &str = "jane@example.test";

fn outgoing(host: &str, port: u16) -> OutgoingConfig {
    let mut outgoing = OutgoingConfig::smtp_default(host);
    outgoing.port = Some(port);
    outgoing.security = Some(SubmissionSecurity::ImplicitTls);
    outgoing.username = Some(USERNAME.to_owned());
    outgoing
}

fn settings(endpoint: &str, username: &str) -> ServerSettings {
    ServerSettings {
        endpoint: endpoint.to_owned(),
        username: username.to_owned(),
        outgoing: outgoing("smtp.example.test", 465),
    }
}

fn imap_account(store: &LocalStore) -> i64 {
    store
        .insert_account(&NewAccount {
            display_name: "Jane".to_owned(),
            protocol: ProtocolKind::Imap,
            auth: AuthKind::Password,
            endpoint: ENDPOINT.to_owned(),
            username: USERNAME.to_owned(),
            cache_policy: CachePolicySummary::performance_first(),
            outgoing: Some(outgoing("smtp.example.test", 465)),
            identities: vec![NewIdentity {
                display_name: "Jane".to_owned(),
                email_address: USERNAME.to_owned(),
                signature: String::new(),
                is_primary: true,
            }],
        })
        .expect("the account is stored")
}

fn message(remote_id: &str, subject: &str) -> MessageSnapshot {
    MessageSnapshot {
        remote_id: remote_id.to_owned(),
        identity_email: USERNAME.to_owned(),
        sender: "kai@example.test".to_owned(),
        reply_to: None,
        recipients: USERNAME.to_owned(),
        subject: subject.to_owned(),
        body_preview: String::new(),
        body_text: Some(format!("{subject} body")),
        sanitized_html: None,
        raw_html: None,
        has_remote_content: false,
        is_read: false,
        is_flagged: false,
        received_at: "2026-11-01T09:00:00+00:00".to_owned(),
        attachments: Vec::new(),
        headers: zmail_core::MessageHeaders {
            captured: true,
            ..Default::default()
        },
    }
}

/// An INBOX with one conversation of one message, remote id `1`.
fn snapshot(subject: &str) -> AccountSyncSnapshot {
    let message = message("1", subject);
    AccountSyncSnapshot {
        checkpoint: "checkpoint".to_owned(),
        detail: "Synced".to_owned(),
        identities: None,
        mailboxes: vec![MailboxSnapshot {
            name: "INBOX".to_owned(),
            role: Some("inbox".to_owned()),
            threads: vec![ThreadSnapshot {
                remote_thread_id: "1".to_owned(),
                subject: subject.to_owned(),
                participants: message.sender.clone(),
                preview: String::new(),
                is_flagged: false,
                has_attachments: false,
                unread_count: 1,
                latest_message_at: message.received_at.clone(),
                messages: vec![message],
            }],
            ..MailboxSnapshot::default()
        }],
    }
}

/// What the tests look at: the account's id, server settings, synced
/// mail, sync checkpoint, queued changes and identity links.
#[derive(Debug, PartialEq, Eq)]
struct State {
    ids: Vec<i64>,
    endpoint: String,
    username: String,
    smtp_port: Option<u16>,
    subjects: Vec<String>,
    checkpoint: Option<String>,
    pending_ops: usize,
    linked_identities: usize,
    drafts: usize,
}

fn state(store: &LocalStore, account_id: i64) -> State {
    let servers = store
        .account_servers(account_id)
        .expect("read")
        .expect("the account is there");
    let subjects = store
        .list_mailboxes(account_id)
        .expect("mailboxes")
        .into_iter()
        .flat_map(|mailbox| store.list_threads(mailbox.id, 0..100).expect("threads"))
        .map(|thread| thread.subject)
        .collect();
    State {
        ids: store
            .list_accounts()
            .expect("accounts")
            .into_iter()
            .map(|account| account.id)
            .collect(),
        endpoint: servers.settings.endpoint,
        username: servers.settings.username,
        smtp_port: servers.settings.outgoing.port,
        subjects,
        checkpoint: store
            .sync_target(account_id)
            .expect("read")
            .expect("there")
            .checkpoint,
        pending_ops: store.pending_op_count(account_id).expect("count"),
        linked_identities: store
            .list_synced_identities(account_id)
            .expect("identities")
            .iter()
            .filter(|identity| identity.is_linked())
            .count(),
        drafts: store.list_drafts(Some(account_id)).expect("drafts").len(),
    }
}

/// An account with synced mail, a checkpoint, a queued flag change, an
/// identity linked to a server identity and a reply draft whose answered
/// message's headers are still to be read.
fn seeded() -> (LocalStore, i64, i64) {
    let store = LocalStore::open_ephemeral().expect("store");
    let account_id = imap_account(&store);
    store
        .replace_account_snapshot(account_id, &snapshot("From the old server"))
        .expect("synced");
    store
        .record_sync_success(account_id, "Synced", r#"{"mailboxes":{}}"#)
        .expect("recorded");
    let inbox = store
        .mailbox_id_by_role(account_id, "inbox")
        .expect("read")
        .expect("an inbox");
    let thread = store.list_threads(inbox, 0..1).expect("threads")[0].id;
    store.set_thread_flagged(thread, true).expect("flagged");
    store
        .merge_server_identities(
            account_id,
            &[ServerIdentity {
                id: "server-1".to_owned(),
                email: USERNAME.to_owned(),
                values: IdentityValues {
                    name: "Jane".to_owned(),
                    ..IdentityValues::default()
                },
                may_delete: true,
            }],
        )
        .expect("linked");
    let identity = store.list_identities(account_id).expect("identities")[0].id;
    let draft = store
        .create_draft(&NewDraft {
            account_id,
            identity_id: identity,
            to: vec!["kai@example.test".to_owned()],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Re: From the old server".to_owned(),
            body: "Thanks".to_owned(),
            threading: DraftThreading {
                action: Some(ReplyAction::Reply),
                in_reply_to: None,
                references: Vec::new(),
                parent: Some(DraftParent {
                    mailbox: "INBOX".to_owned(),
                    remote_id: "1".to_owned(),
                }),
                pending: true,
            },
        })
        .expect("a draft");
    (store, account_id, draft)
}

#[test]
fn reading_the_settings_gives_the_incoming_and_outgoing_servers() {
    let store = LocalStore::open_ephemeral().expect("store");
    let account_id = imap_account(&store);
    let servers = store
        .account_servers(account_id)
        .expect("read")
        .expect("there");
    assert_eq!(servers.protocol, ProtocolKind::Imap);
    assert_eq!(servers.auth, AuthKind::Password);
    assert_eq!(servers.settings, settings(ENDPOINT, USERNAME));
    assert!(
        store
            .account_servers(account_id + 1)
            .expect("read")
            .is_none()
    );
}

#[test]
fn a_new_port_keeps_the_account_its_mail_and_its_sync_state() {
    let (store, account_id, draft) = seeded();
    let before = state(&store, account_id);
    assert_eq!(before.subjects, ["From the old server"]);
    assert_eq!(before.pending_ops, 1);
    assert_eq!(before.linked_identities, 1);

    let mut new = settings("imaps://IMAP.example.test:1993", USERNAME);
    new.outgoing = outgoing("smtp.example.test", 2525);
    let updated = store
        .update_account_servers(account_id, &new)
        .expect("saved");
    assert!(!updated.mail_reset, "the same server and login");

    let after = state(&store, account_id);
    assert_eq!(after.endpoint, "imaps://IMAP.example.test:1993");
    assert_eq!(after.smtp_port, Some(2525));
    assert_eq!(after.ids, before.ids, "the account keeps its id");
    assert_eq!(after.subjects, before.subjects, "and its mail");
    assert_eq!(after.checkpoint, before.checkpoint);
    assert_eq!(after.pending_ops, 1);
    assert_eq!(after.linked_identities, 1);
    assert!(
        store
            .pending_threading_parent(draft)
            .expect("read")
            .is_some(),
        "the draft still answers its message"
    );
}

#[test]
fn a_new_server_downloads_the_mail_again_and_never_mixes_the_two() {
    let (store, account_id, draft) = seeded();
    let before = state(&store, account_id);

    let updated = store
        .update_account_servers(
            account_id,
            &settings("imaps://imap.elsewhere.test:993", USERNAME),
        )
        .expect("saved");
    assert!(updated.mail_reset);

    let after = state(&store, account_id);
    assert_eq!(after.ids, before.ids, "the account keeps its id");
    assert_eq!(after.endpoint, "imaps://imap.elsewhere.test:993");
    assert!(after.subjects.is_empty(), "the old server's mail is gone");
    assert_eq!(after.checkpoint, None, "the next sync starts afresh");
    assert_eq!(
        after.pending_ops, 0,
        "changes for the old server are dropped"
    );
    assert_eq!(
        after.linked_identities, 0,
        "the old server's identity ids go"
    );
    assert_eq!(after.drafts, 1, "drafts stay");
    let account = &store.list_accounts().expect("accounts")[0];
    assert_eq!(account.sync_status.phase, SyncPhase::Idle);
    assert!(account.sync_status.last_success_at.is_none());
    assert_eq!(account.identity_count, 1, "the identity itself stays");

    // The new server numbers another message 1: the draft doesn't take
    // it for the one it answers.
    store
        .replace_account_snapshot(account_id, &snapshot("From the new server"))
        .expect("synced again");
    assert_eq!(state(&store, account_id).subjects, ["From the new server"]);
    assert!(
        store
            .pending_threading_parent(draft)
            .expect("read")
            .is_none()
    );
}

#[test]
fn a_new_server_forgets_the_old_servers_automatic_reply_and_a_new_port_keeps_it() {
    let (store, account_id, _) = seeded();
    let reply = zmail_core::auto_reply::AutoReply {
        enabled: true,
        text_body: Some("Away.".to_owned()),
        ..zmail_core::auto_reply::AutoReply::default()
    };
    let limits = zmail_core::auto_reply::AutoReplyLimits {
        no_days: true,
        own_filters: false,
    };
    store
        .record_auto_reply_with_limits(account_id, Some(&reply), limits)
        .expect("kept");
    store
        .update_account_servers(
            account_id,
            &settings("imaps://imap.example.test:1993", USERNAME),
        )
        .expect("saved");
    assert_eq!(store.auto_reply(account_id).expect("reads"), Some(reply));
    assert_eq!(store.auto_reply_limits(account_id).expect("reads"), limits);

    store
        .update_account_servers(
            account_id,
            &settings("imaps://imap.elsewhere.test:993", USERNAME),
        )
        .expect("saved");
    assert_eq!(
        store.auto_reply(account_id).expect("reads"),
        None,
        "the new server is asked afresh"
    );
}

#[test]
fn a_new_user_name_is_another_mailbox_too() {
    let (store, account_id, _) = seeded();
    let updated = store
        .update_account_servers(account_id, &settings(ENDPOINT, "jane.doe@example.test"))
        .expect("saved");
    assert!(updated.mail_reset);
    let after = state(&store, account_id);
    assert_eq!(after.username, "jane.doe@example.test");
    assert!(after.subjects.is_empty());
}

#[test]
fn a_failure_part_way_leaves_the_account_unchanged() {
    let (store, account_id, draft) = seeded();
    let before = state(&store, account_id);
    // Planted: removing the old server's folders fails, after the new
    // settings were written in the same transaction.
    store
        .connection()
        .expect("a connection")
        .execute_batch(
            "CREATE TRIGGER planted BEFORE DELETE ON mailboxes \
             BEGIN SELECT RAISE(ABORT, 'planted failure'); END;",
        )
        .expect("planted");

    let error = store
        .update_account_servers(
            account_id,
            &settings("imaps://imap.elsewhere.test:993", USERNAME),
        )
        .expect_err("the change fails");
    assert!(
        format!("{error:#}").contains("planted failure"),
        "{error:#}"
    );
    assert_eq!(state(&store, account_id), before, "nothing changed");
    assert!(
        store
            .pending_threading_parent(draft)
            .expect("read")
            .is_some()
    );
}

#[test]
fn proton_accounts_and_sends_in_progress_are_refused() {
    let store = LocalStore::open_ephemeral().expect("store");
    let proton = store
        .create_demo_account(ProtocolKind::Proton)
        .expect("a Proton account");
    let before = store.account_servers(proton).expect("read");
    assert!(
        store
            .update_account_servers(proton, &settings(ENDPOINT, USERNAME))
            .is_err()
    );
    assert_eq!(store.account_servers(proton).expect("read"), before);

    let (store, account_id, draft) = seeded();
    let before = state(&store, account_id);
    store.queue_draft(draft).expect("queued");
    store
        .claim_due_outbox_job(Some(account_id))
        .expect("claimed")
        .expect("a job is due");
    let error = store
        .update_account_servers(account_id, &settings(ENDPOINT, "someone@example.test"))
        .expect_err("refused while sending");
    assert!(error.to_string().contains("being sent"), "{error}");
    let after = state(&store, account_id);
    assert_eq!(after.username, before.username);
    assert_eq!(after.subjects, before.subjects);
}

#[test]
fn a_sync_that_read_the_old_server_cannot_write_after_the_change() {
    let (store, account_id, _) = seeded();
    store
        .update_account_servers(
            account_id,
            &settings("imaps://imap.elsewhere.test:993", USERNAME),
        )
        .expect("saved");
    // A sync that began before the change finishes now.
    let error = store
        .replace_account_snapshot_from(account_id, ENDPOINT, USERNAME, &snapshot("Late"))
        .expect_err("refused");
    assert!(
        error.to_string().contains("server settings changed"),
        "{error}"
    );
    assert!(state(&store, account_id).subjects.is_empty());
    // One that read the new server writes as usual, and so does one that
    // read only another port of it.
    store
        .replace_account_snapshot_from(
            account_id,
            "imaps://imap.elsewhere.test:1993",
            USERNAME,
            &snapshot("New"),
        )
        .expect("written");
    assert_eq!(state(&store, account_id).subjects, ["New"]);
}

#[test]
fn the_same_mailbox_is_the_same_host_path_and_user_name() {
    let imap = |endpoint: &str, username: &str| settings(endpoint, username);
    let base = imap(ENDPOINT, USERNAME);
    let same = |protocol, other: &ServerSettings| same_mailbox(protocol, &base, other);
    // The port, the security and the case of the host don't count.
    assert!(same(
        ProtocolKind::Imap,
        &imap("imap://Imap.Example.Test.:143", USERNAME)
    ));
    assert!(same(
        ProtocolKind::Imap,
        &imap("imap.example.test:993", USERNAME)
    ));
    let mut smtp = base.clone();
    smtp.outgoing = outgoing("smtp.elsewhere.test", 587);
    assert!(
        same(ProtocolKind::Imap, &smtp),
        "nor does the outgoing server"
    );
    // The host and the user name do.
    assert!(!same(
        ProtocolKind::Imap,
        &imap("imaps://mail.example.test:993", USERNAME)
    ));
    assert!(!same(
        ProtocolKind::Imap,
        &imap(ENDPOINT, "Jane@example.test")
    ));

    let jmap = |endpoint: &str| settings(endpoint, USERNAME);
    let session = jmap("https://jmap.example.test/.well-known/jmap");
    assert!(same_mailbox(
        ProtocolKind::Jmap,
        &session,
        &jmap("http://JMAP.example.test:8080/.well-known/jmap")
    ));
    assert!(!same_mailbox(
        ProtocolKind::Jmap,
        &session,
        &jmap("https://jmap.example.test/tenant-2/.well-known/jmap")
    ));
    // An endpoint that can't be read is compared whole.
    assert!(!same(ProtocolKind::Imap, &imap("not a server", USERNAME)));
}

/// Queues the draft and leaves its send unconfirmed: an attempt that
/// may have sent it, waiting to be retried (and settled first).
fn leave_a_send_unconfirmed(store: &LocalStore, account_id: i64, draft: i64) -> i64 {
    let job_id = store.queue_draft(draft).expect("queued");
    store
        .claim_due_outbox_job(Some(account_id))
        .expect("claimed")
        .expect("a job is due");
    store.mark_outbox_send_unconfirmed(job_id).expect("marked");
    store
        .record_outbox_retry(job_id, "timed out", std::time::Duration::from_secs(60))
        .expect("retrying");
    job_id
}

#[test]
fn a_reset_waits_for_an_unconfirmed_send_and_a_new_port_does_not() {
    let (store, account_id, draft) = seeded();
    let job_id = leave_a_send_unconfirmed(&store, account_id, draft);
    assert!(store.has_unsettled_send(account_id).expect("read"));
    let before = state(&store, account_id);

    // A new server would settle the send against a mailbox that never
    // saw it, and send it again.
    let error = store
        .update_account_servers(
            account_id,
            &settings("imaps://imap.elsewhere.test:993", USERNAME),
        )
        .expect_err("refused while a send is unconfirmed");
    assert_eq!(error.to_string(), super::UNSETTLED_SEND);
    assert_eq!(state(&store, account_id), before, "nothing changed");
    assert!(
        store
            .update_account_servers(account_id, &settings(ENDPOINT, "jane.doe"))
            .is_err(),
        "a new user name too"
    );

    // The same server on another port settles it the same way.
    let updated = store
        .update_account_servers(
            account_id,
            &settings("imaps://imap.example.test:1993", USERNAME),
        )
        .expect("a new port is fine");
    assert!(!updated.mail_reset);

    // Once the Outbox has settled it, the server can change.
    store.record_outbox_sent(job_id).expect("settled as sent");
    assert!(!store.has_unsettled_send(account_id).expect("read"));
    assert!(
        store
            .update_account_servers(
                account_id,
                &settings("imaps://imap.elsewhere.test:993", USERNAME),
            )
            .expect("saved")
            .mail_reset
    );
}
