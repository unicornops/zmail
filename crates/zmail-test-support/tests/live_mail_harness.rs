//! Live IMAP and SMTP round-trip tests for the Docker mail harness.

use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use tokio::runtime::Builder;
use zmail_core::{
    AuthKind, CachePolicySummary, NewAccount, NewDraft, NewIdentity, OutboxJobState,
    OutgoingAttachment, OutgoingConfig, OutgoingMessage, ProtocolKind, SubmissionKind,
};
use zmail_imap::{WatchEvent, WatchPlan};
use zmail_security::{InMemorySecretStore, SecretStore};
use zmail_smtp::{
    SubmissionConfig, SubmissionSecurity, SubmittedMessage, submit_outgoing_message,
    submit_text_message,
};
use zmail_store::LocalStore;
use zmail_sync::{
    BackgroundRuntime, SyncService,
    power::{PowerConditions, PowerMonitor},
};
use zmail_test_support::{
    DockerMailHarness, MAIL_HARNESS_DOVECOT_ENDPOINT, MAIL_HARNESS_DOVECOT_LOGIN,
    MAIL_HARNESS_DOVECOT_PASSWORD, MAIL_HARNESS_DOVECOT_STARTTLS_ENDPOINT, MAIL_HARNESS_HOST,
    MAIL_HARNESS_IMAP_ENDPOINT, MAIL_HARNESS_PRELOADED_SUBJECT, MAIL_HARNESS_RECIPIENT,
    MAIL_HARNESS_RECIPIENT_LOGIN, MAIL_HARNESS_RECIPIENT_PASSWORD, MAIL_HARNESS_SENDER,
    MAIL_HARNESS_SENDER_LOGIN, MAIL_HARNESS_SENDER_PASSWORD, MAIL_HARNESS_SMTP_PORT,
    live_harness_lock,
};

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn syncs_preloaded_mail_and_round_trips_smtp_submission() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&imap_account())?;

    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_RECIPIENT_PASSWORD)?;

    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    sync_service.sync_account_and_wait(account_id)?;
    let inbox_mailbox_id = inbox_id(&store, account_id)?;
    let initial_threads = store.list_threads(inbox_mailbox_id, 0..20)?;
    assert!(
        initial_threads
            .iter()
            .any(|thread| thread.subject == MAIL_HARNESS_PRELOADED_SUBJECT),
        "initial sync should surface the preloaded IMAP message"
    );
    let initial_message_count = store.stats()?.message_count;

    let smtp_runtime = Builder::new_current_thread().enable_all().build()?;
    smtp_runtime.block_on(async {
        submit_text_message(
            &SubmissionConfig {
                host: MAIL_HARNESS_HOST.to_owned(),
                port: MAIL_HARNESS_SMTP_PORT,
                username: Some(MAIL_HARNESS_SENDER_LOGIN.to_owned()),
                secret: Some(MAIL_HARNESS_SENDER_PASSWORD.to_owned().into()),
                auth: AuthKind::Password,
                security: SubmissionSecurity::Plain,
                hello_name: "localhost".to_owned(),
            },
            &SubmittedMessage {
                envelope_from: MAIL_HARNESS_SENDER.to_owned(),
                from_name: Some("Harness Sender".to_owned()),
                recipients: vec![MAIL_HARNESS_RECIPIENT.to_owned()],
                subject: "Phase 2b SMTP roundtrip".to_owned(),
                text_body: "This message was submitted through the local SMTP harness.".to_owned(),
            },
        )
        .await
    })?;

    sync_service.sync_account_and_wait(account_id)?;

    let inbox_mailbox_id = inbox_id(&store, account_id)?;
    let threads = store.list_threads(inbox_mailbox_id, 0..50)?;
    let roundtrip_thread = threads
        .iter()
        .find(|thread| thread.subject == "Phase 2b SMTP roundtrip")
        .context("resynced inbox should contain the SMTP round-trip message")?;
    assert!(
        store.stats()?.message_count > initial_message_count,
        "message count should increase after SMTP submission"
    );
    // The header-only sync reads the headers a reply needs.
    let synced = store
        .thread_view(roundtrip_thread.id)?
        .context("the round-trip thread should load")?;
    let headers = &synced.messages[0].headers;
    assert!(headers.captured, "the sync reads the reply headers");
    assert!(
        headers.message_id.is_some(),
        "the round-trip message's Message-ID is stored: {headers:?}"
    );

    // Lazy sync stores headers only; the round-trip body arrives on demand.
    let hydrated = runtime
        .handle()
        .block_on(sync_service.hydrate_thread_body_and_wait(account_id, roundtrip_thread.id))?;
    assert_eq!(hydrated, 1, "the round-trip message body should hydrate");

    let preview = store
        .message_preview(roundtrip_thread.id)?
        .context("roundtrip thread should have a preview")?;
    assert!(preview.sender.contains("sender@localhost"));
    assert!(
        preview
            .body_preview
            .contains("submitted through the local SMTP harness")
    );

    // Local mailbox operations queue server write-back and the next sync
    // applies them to the IMAP server.
    let preloaded_thread = initial_threads
        .iter()
        .find(|thread| thread.subject == MAIL_HARNESS_PRELOADED_SUBJECT)
        .context("the preloaded thread should still exist")?;
    store.set_thread_read(preloaded_thread.id, true)?;
    store.set_thread_flagged(preloaded_thread.id, true)?;
    assert_eq!(
        store.list_pending_ops(account_id)?.len(),
        2,
        "read and flag should queue IMAP write-back operations"
    );

    sync_service.sync_account_and_wait(account_id)?;
    assert!(
        store.list_pending_ops(account_id)?.is_empty(),
        "the IMAP write-back operations should be applied and drained"
    );

    let threads = store.list_threads(inbox_mailbox_id, 0..50)?;
    let preloaded = threads
        .iter()
        .find(|thread| thread.subject == MAIL_HARNESS_PRELOADED_SUBJECT)
        .context("the preloaded thread should survive the write-back sync")?;
    assert_eq!(preloaded.unread_count, 0, "the thread should stay read");
    assert!(preloaded.is_flagged, "the thread should stay flagged");

    // A fresh local mirror of the same account proves the server state
    // itself changed, not just the local mirror.
    let fresh_store = Arc::new(LocalStore::open_ephemeral()?);
    let fresh_account_id = fresh_store.insert_account(&imap_account())?;
    let fresh_secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    fresh_secrets.set_account_secret(fresh_account_id, MAIL_HARNESS_RECIPIENT_PASSWORD)?;
    let fresh_sync = SyncService::new(runtime.handle().clone(), fresh_store.clone(), fresh_secrets);
    fresh_sync.sync_account_and_wait(fresh_account_id)?;
    let fresh_inbox = inbox_id(&fresh_store, fresh_account_id)?;
    let fresh_threads = fresh_store.list_threads(fresh_inbox, 0..50)?;
    let fresh_preloaded = fresh_threads
        .iter()
        .find(|thread| thread.subject == MAIL_HARNESS_PRELOADED_SUBJECT)
        .context("the fresh mirror should contain the preloaded thread")?;
    assert_eq!(
        fresh_preloaded.unread_count, 0,
        "the server should report the message as read"
    );
    assert!(
        fresh_preloaded.is_flagged,
        "the server should report the message as flagged"
    );

    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn syncs_attachments_and_saves_the_original_bytes() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&imap_account())?;

    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_RECIPIENT_PASSWORD)?;

    let attachment_bytes = b"received attachment payload".to_vec();
    let smtp_runtime = Builder::new_current_thread().enable_all().build()?;
    smtp_runtime.block_on(async {
        submit_outgoing_message(
            &SubmissionConfig {
                host: MAIL_HARNESS_HOST.to_owned(),
                port: MAIL_HARNESS_SMTP_PORT,
                username: Some(MAIL_HARNESS_SENDER_LOGIN.to_owned()),
                secret: Some(MAIL_HARNESS_SENDER_PASSWORD.to_owned().into()),
                auth: AuthKind::Password,
                security: SubmissionSecurity::Plain,
                hello_name: "localhost".to_owned(),
            },
            &OutgoingMessage {
                from_email: MAIL_HARNESS_SENDER.to_owned(),
                from_name: Some("Harness Sender".to_owned()),
                to: vec![MAIL_HARNESS_RECIPIENT.to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                reply_to: Vec::new(),
                subject: "Phase 2b attachment roundtrip".to_owned(),
                text_body: "This message carries an attachment.".to_owned(),
                attachments: vec![OutgoingAttachment {
                    filename: "notes.txt".to_owned(),
                    content_type: "text/plain".to_owned(),
                    bytes: attachment_bytes.clone(),
                }],
                message_id: None,
                in_reply_to: None,
                references: Vec::new(),
                reply_action: None,
            },
        )
        .await
    })?;

    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    sync_service.sync_account_and_wait(account_id)?;

    let inbox_mailbox_id = inbox_id(&store, account_id)?;
    let threads = store.list_threads(inbox_mailbox_id, 0..50)?;
    let thread = threads
        .iter()
        .find(|thread| thread.subject == "Phase 2b attachment roundtrip")
        .context("the attachment message should sync into the inbox")?;

    let hydrated = runtime
        .handle()
        .block_on(sync_service.hydrate_thread_body_and_wait(account_id, thread.id))?;
    assert_eq!(hydrated, 1, "the attachment message body should hydrate");

    let view = store
        .thread_view(thread.id)?
        .context("the attachment thread should load")?;
    assert_eq!(view.messages.len(), 1);
    assert_eq!(view.messages[0].attachments.len(), 1);
    let attachment = &view.messages[0].attachments[0];
    assert_eq!(attachment.filename, "notes.txt");
    assert_eq!(attachment.content_type, "text/plain");
    assert_eq!(attachment.size_bytes, attachment_bytes.len() as u64);

    let destination =
        std::env::temp_dir().join(format!("zmail-live-attachment-{}", std::process::id()));
    let saved = store.save_attachment(attachment.id, &destination)?;
    assert_eq!(saved, destination.join("notes.txt"));
    let written = std::fs::read(&saved)?;
    assert_eq!(
        written, attachment_bytes,
        "save-as restores the original bytes"
    );

    let _ = std::fs::remove_dir_all(&destination);
    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn hydrates_bodies_lazily_and_survives_offline_opens() -> Result<()> {
    use zmail_core::MessageRenderMode;

    let _harness_lock = live_harness_lock();
    let harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&imap_account())?;

    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_RECIPIENT_PASSWORD)?;

    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    sync_service.sync_account_and_wait(account_id)?;

    let inbox_mailbox_id = inbox_id(&store, account_id)?;
    let threads = store.list_threads(inbox_mailbox_id, 0..50)?;
    let preloaded = threads
        .iter()
        .find(|thread| thread.subject == MAIL_HARNESS_PRELOADED_SUBJECT)
        .context("the preloaded message should sync")?;

    // Headers-only sync: the body is absent and the reader falls back to
    // the preview.
    let view = store
        .thread_view(preloaded.id)?
        .context("the preloaded thread should load")?;
    assert_eq!(view.messages[0].render_mode, MessageRenderMode::PreviewOnly);

    // Opening hydrates the body and records its preview.
    let missing = store
        .messages_missing_bodies(preloaded.id)?
        .context("the thread should exist")?;
    assert_eq!(missing.len(), 1, "one message awaits hydration");
    let started = std::time::Instant::now();
    let hydrated = runtime
        .handle()
        .block_on(sync_service.hydrate_thread_body_and_wait(account_id, preloaded.id))?;
    assert_eq!(hydrated, 1);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "hydration should complete within a second on the harness"
    );
    let view = store
        .thread_view(preloaded.id)?
        .context("the preloaded thread should load")?;
    assert_ne!(view.messages[0].render_mode, MessageRenderMode::PreviewOnly);
    assert!(
        store
            .messages_missing_bodies(preloaded.id)?
            .expect("the thread should exist")
            .is_empty(),
        "hydration drains the missing list"
    );

    // A later sync must not wipe the hydrated body: the merge keeps local
    // bodies the header-only snapshot cannot re-supply.
    sync_service.sync_account_and_wait(account_id)?;
    let view = store
        .thread_view(preloaded.id)?
        .context("the preloaded thread should load")?;
    assert_ne!(
        view.messages[0].render_mode,
        MessageRenderMode::PreviewOnly,
        "syncs must preserve hydrated bodies"
    );

    // A second message arrives and stays un-hydrated after its sync.
    let smtp_runtime = Builder::new_current_thread().enable_all().build()?;
    smtp_runtime.block_on(async {
        submit_text_message(
            &SubmissionConfig {
                host: MAIL_HARNESS_HOST.to_owned(),
                port: MAIL_HARNESS_SMTP_PORT,
                username: Some(MAIL_HARNESS_SENDER_LOGIN.to_owned()),
                secret: Some(MAIL_HARNESS_SENDER_PASSWORD.to_owned().into()),
                auth: AuthKind::Password,
                security: SubmissionSecurity::Plain,
                hello_name: "localhost".to_owned(),
            },
            &SubmittedMessage {
                envelope_from: MAIL_HARNESS_SENDER.to_owned(),
                from_name: Some("Harness Sender".to_owned()),
                recipients: vec![MAIL_HARNESS_RECIPIENT.to_owned()],
                subject: "Phase 2b offline probe".to_owned(),
                text_body: "This body is never fetched while the server is down.".to_owned(),
            },
        )
        .await
    })?;
    sync_service.sync_account_and_wait(account_id)?;
    let threads = store.list_threads(inbox_mailbox_id, 0..50)?;
    let offline_thread = threads
        .iter()
        .find(|thread| thread.subject == "Phase 2b offline probe")
        .context("the offline probe message should sync")?;
    let view = store
        .thread_view(offline_thread.id)?
        .context("the offline probe thread should load")?;
    assert_eq!(
        view.messages[0].render_mode,
        MessageRenderMode::PreviewOnly,
        "the fresh message starts un-hydrated"
    );

    // Offline opens keep the preview instead of surfacing an error.
    harness.down()?;
    let hydrate_result = runtime
        .handle()
        .block_on(sync_service.hydrate_thread_body_and_wait(account_id, offline_thread.id));
    assert!(
        hydrate_result.is_err(),
        "hydration against a stopped server should fail"
    );
    let view = store
        .thread_view(offline_thread.id)?
        .context("the offline probe thread should load")?;
    assert_eq!(
        view.messages[0].render_mode,
        MessageRenderMode::PreviewOnly,
        "an offline open keeps the preview, not an error"
    );

    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn a_reply_from_zmail_threads_on_the_server() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&sending_imap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_RECIPIENT_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    // The sender's message, itself a reply in a conversation.
    let subject = "Threading: the plan";
    Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(submit_outgoing_message(
            &harness_submission(),
            &OutgoingMessage {
                from_email: MAIL_HARNESS_SENDER.to_owned(),
                from_name: Some("Harness Sender".to_owned()),
                to: vec![MAIL_HARNESS_RECIPIENT.to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                reply_to: Vec::new(),
                subject: subject.to_owned(),
                text_body: "Shall we ship on Friday?".to_owned(),
                attachments: Vec::new(),
                message_id: Some("plan-2@sender.test".to_owned()),
                in_reply_to: Some("plan-1@sender.test".to_owned()),
                references: vec!["plan-1@sender.test".to_owned()],
                reply_action: None,
            },
        ))?;

    sync_service.sync_account_and_wait(account_id)?;
    let thread = store
        .list_threads(inbox_id(&store, account_id)?, 0..50)?
        .into_iter()
        .find(|thread| thread.subject == subject)
        .context("the sender's message should sync")?;
    let view = store
        .thread_view(thread.id)?
        .context("the thread should load")?;
    let original = &view.messages[0];
    assert_eq!(
        original.headers.message_id.as_deref(),
        Some("plan-2@sender.test")
    );

    // Reply as both frontends do, from an identity with a reply-to, and
    // send through the outbox.
    let identities = store.list_identities(account_id)?;
    store.update_identity(
        identities[0].id,
        &zmail_core::identity_sync::IdentityValues {
            name: identities[0].display_name.clone(),
            reply_to: "Harness Desk <desk@example.test>, ops@example.test".to_owned(),
            signature: identities[0].signature.clone(),
        },
    )?;
    let start = zmail_actions::reply::reply(
        &view.subject,
        &view.mailbox_name,
        original,
        &identities,
        false,
        "today",
    )?;
    let draft_id = store.create_draft(&NewDraft {
        account_id,
        identity_id: identities[0].id,
        to: start.to,
        cc: start.cc,
        bcc: Vec::new(),
        subject: start.subject.clone(),
        body: format!("Friday works.{}", start.body),
        threading: start.threading,
    })?;
    sync_service.queue_draft_and_send(draft_id)?;
    wait_until_sent(&store, &sync_service, account_id)?;
    let sent_id = store
        .draft_detail(draft_id)?
        .context("the draft should still exist")?
        .message_id
        .context("the sent draft should keep its Message-ID")?;

    // The delivered message, read from the sender's mailbox on the server.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut sender = RawImap::connect(
        3143,
        MAIL_HARNESS_SENDER_LOGIN,
        MAIL_HARNESS_SENDER_PASSWORD,
    )?;
    // Every message's threading headers, read without SEARCH, so a miss
    // shows what the mailbox does hold.
    let wanted = format!("Subject: {}", start.subject);
    let mut seen = String::new();
    let headers = loop {
        sender.command("SELECT INBOX")?;
        if let Ok(transcript) = sender.command(
            "FETCH 1:* (BODY.PEEK[HEADER.FIELDS (SUBJECT MESSAGE-ID IN-REPLY-TO REFERENCES REPLY-TO)])",
        ) {
            let transcript = unfolded(&transcript);
            if let Some(found) = transcript
                .split("\r\n* ")
                .find(|block| block.contains(&wanted))
            {
                break found.to_owned();
            }
            seen = transcript;
        }
        if Instant::now() > deadline {
            bail!("the reply never reached the sender; the INBOX holds:\n{seen}");
        }
        thread::sleep(Duration::from_millis(500));
    };
    assert!(
        headers.contains("In-Reply-To: <plan-2@sender.test>"),
        "In-Reply-To names the message answered: {headers}"
    );
    assert!(
        headers.contains("References: <plan-1@sender.test> <plan-2@sender.test>"),
        "References extends the conversation: {headers}"
    );
    assert!(
        headers.contains(&format!("Message-ID: <{sent_id}>")),
        "the Message-ID is the one the draft keeps: {headers}"
    );
    assert!(
        headers.contains("Reply-To: \"Harness Desk\" <desk@example.test>, <ops@example.test>"),
        "Reply-To is the identity's, each address apart from its name: {headers}"
    );
    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn a_forward_from_zmail_arrives_with_the_attachment() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&sending_imap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_RECIPIENT_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    let subject = "Forwarding: the contract";
    let bytes = b"%PDF-1.4 the signed contract".to_vec();
    Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(submit_outgoing_message(
            &harness_submission(),
            &OutgoingMessage {
                from_email: MAIL_HARNESS_SENDER.to_owned(),
                from_name: Some("Harness Sender".to_owned()),
                to: vec![MAIL_HARNESS_RECIPIENT.to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                reply_to: Vec::new(),
                subject: subject.to_owned(),
                text_body: "Signed copy attached.".to_owned(),
                attachments: vec![OutgoingAttachment {
                    filename: "contract.pdf".to_owned(),
                    content_type: "application/pdf".to_owned(),
                    bytes: bytes.clone(),
                }],
                message_id: None,
                in_reply_to: None,
                references: Vec::new(),
                reply_action: None,
            },
        ))?;
    sync_service.sync_account_and_wait(account_id)?;
    let thread = store
        .list_threads(inbox_id(&store, account_id)?, 0..50)?
        .into_iter()
        .find(|thread| thread.subject == subject)
        .context("the message should sync")?;
    // Opening it fetches the body and the attachment, as the reader does.
    runtime
        .handle()
        .block_on(sync_service.hydrate_thread_body_and_wait(account_id, thread.id))?;
    let view = store
        .thread_view(thread.id)?
        .context("the thread should load")?;

    // Forward it back to the sender, as both frontends do.
    let mut start = zmail_actions::reply::forward(
        &view.subject,
        &view.mailbox_name,
        &view.messages[0],
        &store.list_identities(account_id)?,
        "today",
    );
    start.to = vec![MAIL_HARNESS_SENDER.to_owned()];
    let started = zmail_actions::MailActions::new(store.clone()).create_started_draft(
        account_id,
        &start,
        &mut |_| {},
    )?;
    assert!(started.missing_attachments.is_empty());
    sync_service.queue_draft_and_send(started.draft_id)?;
    wait_until_sent(&store, &sync_service, account_id)?;

    // The sender's own mirror of their mailbox gets it with the file.
    let sender_store = Arc::new(LocalStore::open_ephemeral()?);
    let sender_account = sender_store.insert_account(&NewAccount {
        username: MAIL_HARNESS_SENDER_LOGIN.to_owned(),
        identities: vec![NewIdentity {
            display_name: "Harness Sender".to_owned(),
            email_address: MAIL_HARNESS_SENDER.to_owned(),
            signature: String::new(),
            is_primary: true,
        }],
        ..imap_account()
    })?;
    let sender_secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    sender_secrets.set_account_secret(sender_account, MAIL_HARNESS_SENDER_PASSWORD)?;
    let sender_sync = SyncService::new(
        runtime.handle().clone(),
        sender_store.clone(),
        sender_secrets,
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let forwarded = loop {
        sender_sync.sync_account_and_wait(sender_account)?;
        if let Some(thread) = sender_store
            .list_threads(inbox_id(&sender_store, sender_account)?, 0..50)?
            .into_iter()
            .find(|thread| thread.subject == start.subject)
        {
            break thread;
        }
        if Instant::now() > deadline {
            bail!("the forward never reached the sender");
        }
        thread::sleep(Duration::from_millis(500));
    };
    runtime
        .handle()
        .block_on(sender_sync.hydrate_thread_body_and_wait(sender_account, forwarded.id))?;
    let forwarded = sender_store
        .thread_view(forwarded.id)?
        .context("the forward should load")?;
    let message = &forwarded.messages[0];
    assert!(
        message
            .body_text
            .as_deref()
            .is_some_and(|body| body.contains("Signed copy attached.")),
        "the forwarded text: {:?}",
        message.body_text
    );
    assert_eq!(message.attachments.len(), 1, "{:?}", message.attachments);
    assert_eq!(message.attachments[0].filename, "contract.pdf");
    assert_eq!(
        sender_store
            .attachment_blob(message.attachments[0].id)?
            .read()?,
        bytes,
        "the attachment arrives byte for byte"
    );
    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn an_interrupted_smtp_send_fails_asking_to_check_sent_and_a_retry_sends_it_once() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&sending_imap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_RECIPIENT_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    // The process that holds the sync lock, as the desktop app does.
    let sync_service = SyncService::for_command(runtime.handle().clone(), store.clone(), secrets)?;
    ensure!(sync_service.runs_sync());

    // A message claimed for sending by a process that then stopped.
    let subject = format!(
        "Interrupted over SMTP {}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    );
    let identity_id = store.list_identities(account_id)?[0].id;
    let draft_id = store.create_draft(&NewDraft {
        account_id,
        identity_id,
        to: vec![MAIL_HARNESS_SENDER.to_owned()],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: subject.clone(),
        body: "Sent once, after a look in Sent.".to_owned(),
        threading: Default::default(),
    })?;
    let job_id = store.queue_draft(draft_id)?;
    store
        .claim_due_outbox_job(Some(account_id))?
        .context("the job is due")?;

    // How many copies the recipient's mailbox holds.
    let mut recipient = RawImap::connect(
        3143,
        MAIL_HARNESS_SENDER_LOGIN,
        MAIL_HARNESS_SENDER_PASSWORD,
    )?;
    let mut delivered = || -> Result<usize> {
        recipient.command("SELECT INBOX")?;
        let transcript = recipient.command(&format!("UID SEARCH SUBJECT \"{subject}\""))?;
        Ok(transcript
            .lines()
            .filter(|line| line.starts_with("* SEARCH"))
            .flat_map(|line| line.split_whitespace().skip(2))
            .count())
    };

    // Zmail starts again: SMTP keeps nothing to ask, so the job fails with
    // the message, and nothing is sent unasked.
    sync_service.set_interrupted_send_after(Duration::ZERO);
    sync_service.process_outbox_and_wait(Some(account_id))?;
    let job = |store: &LocalStore| -> Result<zmail_core::OutboxJobSummary> {
        store
            .list_outbox_jobs(Some(account_id))?
            .into_iter()
            .find(|job| job.id == job_id)
            .context("the job is kept")
    };
    let failed = job(&store)?;
    ensure!(failed.state == OutboxJobState::Failed, "{failed:?}");
    ensure!(
        failed.last_error_message.as_deref() == Some(zmail_core::INTERRUPTED_SEND_MESSAGE),
        "{failed:?}"
    );
    thread::sleep(Duration::from_secs(3));
    ensure!(delivered()? == 0, "sent without being asked");

    // The user checked Sent and retries: it goes, once.
    store.retry_outbox_job(job_id)?;
    sync_service.process_outbox_and_wait(Some(account_id))?;
    let sent = job(&store)?;
    ensure!(
        sent.state == OutboxJobState::Sent && sent.attempt_count == 2,
        "{sent:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while delivered()? == 0 {
        ensure!(Instant::now() < deadline, "the retry never arrived");
        thread::sleep(Duration::from_millis(500));
    }
    thread::sleep(Duration::from_secs(3));
    ensure!(delivered()? == 1, "delivered more than once");
    Ok(())
}

/// Runs an outbox pass, which also waits for the send `queue_draft_and_send`
/// started, and requires everything in the account's outbox to be sent.
fn wait_until_sent(store: &LocalStore, sync_service: &SyncService, account_id: i64) -> Result<()> {
    sync_service.process_outbox_and_wait(Some(account_id))?;
    let jobs = store.list_outbox_jobs(Some(account_id))?;
    ensure!(
        !jobs.is_empty() && jobs.iter().all(|job| job.state == OutboxJobState::Sent),
        "not sent: {jobs:?}"
    );
    Ok(())
}

/// A header block with folded lines joined, as RFC 5322 reads it.
fn unfolded(headers: &str) -> String {
    headers
        .replace("\r\n ", " ")
        .replace("\r\n\t", " ")
        .replace("\n ", " ")
        .replace("\n\t", " ")
}

/// A minimal blocking IMAP client used for harness-side setup against the
/// Dovecot service: appending a message and storing flags as "another
/// client" would, without pulling a full client into the test crate.
struct RawImap {
    stream: TcpStream,
    tag: usize,
}

impl RawImap {
    fn connect(port: u16, login: &str, password: &str) -> Result<Self> {
        let mut client = Self {
            stream: TcpStream::connect((MAIL_HARNESS_HOST, port))?,
            tag: 0,
        };
        client
            .stream
            .set_read_timeout(Some(Duration::from_secs(10)))?;
        let greeting = client.read_line()?;
        if !greeting.contains("OK") {
            bail!("unexpected IMAP greeting: {greeting}");
        }
        client.command(&format!("LOGIN {login} {password}"))?;
        Ok(client)
    }

    fn read_line(&mut self) -> Result<String> {
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            let read = self.stream.read(&mut byte)?;
            if read == 0 {
                bail!("the IMAP connection closed mid-response");
            }
            line.push(byte[0]);
            if line.ends_with(b"\r\n") {
                break;
            }
        }
        Ok(String::from_utf8_lossy(&line).into_owned())
    }

    fn command(&mut self, command: &str) -> Result<String> {
        self.tag += 1;
        let tag = format!("T{}", self.tag);
        let request = format!("{tag} {command}\r\n");
        self.stream.write_all(request.as_bytes())?;

        // APPEND servers acknowledge the literal with a `+` continuation.
        let first = self.read_line()?;
        if first.starts_with('+') {
            return Ok(first);
        }

        // Keep the untagged lines too: SEARCH results and friends arrive
        // as `* ...` responses before the tagged completion.
        let mut response = first;
        let mut transcript = String::new();
        while !response.starts_with(&tag) {
            transcript.push_str(&response);
            response = self.read_line()?;
        }
        transcript.push_str(&response);
        if !response.contains("OK") {
            bail!("IMAP command failed: {command} -> {response}");
        }
        Ok(transcript)
    }

    /// Whether the logged-in session advertises `capability`.
    fn has_capability(&mut self, capability: &str) -> Result<bool> {
        let transcript = self.command("CAPABILITY")?;
        Ok(transcript
            .lines()
            .filter(|line| line.starts_with("* CAPABILITY"))
            .flat_map(str::split_whitespace)
            .any(|token| token.eq_ignore_ascii_case(capability)))
    }

    /// The UID of the selected mailbox's message with this exact subject.
    fn uid_for_subject(&mut self, subject: &str) -> Result<u32> {
        let transcript = self.command(&format!("UID SEARCH SUBJECT \"{subject}\""))?;
        transcript
            .lines()
            .find(|line| line.starts_with("* SEARCH"))
            .and_then(|line| {
                line.split_whitespace()
                    .find_map(|token| token.parse::<u32>().ok())
            })
            .with_context(|| format!("no message with subject {subject:?}"))
    }

    fn append(&mut self, message: &str) -> Result<()> {
        self.append_to("INBOX", message)
    }

    fn append_to(&mut self, mailbox: &str, message: &str) -> Result<()> {
        self.command(&format!("APPEND {mailbox} {{{}}}", message.len()))?;
        self.stream.write_all(format!("{message}\r\n").as_bytes())?;
        let tag = format!("T{}", self.tag);
        let mut response = self.read_line()?;
        while !response.starts_with(&tag) {
            response = self.read_line()?;
        }
        if !response.contains("OK") {
            bail!("IMAP APPEND failed: {response}");
        }
        Ok(())
    }
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn syncs_flags_incrementally_through_condstore() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);

    // Another client appends a message before Zmail ever connects.
    let mut other_client = RawImap::connect(
        3243,
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
    )?;
    other_client.append(concat!(
        "From: peer@example.test\r\n",
        "Subject: CONDSTORE probe\r\n",
        "To: mailuser@example.test\r\n",
        "Message-ID: <condstore-probe@example.test>\r\n",
        "\r\n",
        "Peer flag change target.\r\n",
    ))?;
    // Dovecot also offers QRESYNC, which takes precedence over the plain
    // CONDSTORE skip; the unchanged-sync detail names whichever ran.
    let skip_detail = if other_client.has_capability("QRESYNC")? {
        "via QRESYNC"
    } else {
        "via CONDSTORE"
    };
    other_client.command("LOGOUT")?;

    let account_id = store.insert_account(&dovecot_account())?;

    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_DOVECOT_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    // First sync: a full refresh that records the highest mod-sequence.
    sync_service.sync_account_and_wait(account_id)?;
    let checkpoint = store
        .sync_target(account_id)?
        .context("the sync target should load")?
        .checkpoint
        .context("the checkpoint should be recorded")?;
    assert!(
        checkpoint.contains("highest_modseq"),
        "the CONDSTORE checkpoint should record the highest mod-sequence: {checkpoint}"
    );

    let mailbox_id = store
        .list_mailboxes(account_id)?
        .into_iter()
        .find(|mailbox| mailbox.name.eq_ignore_ascii_case("INBOX"))
        .map(|mailbox| mailbox.id)
        .context("the Dovecot account should have an INBOX")?;
    let thread_id = store
        .list_threads(mailbox_id, 0..10)?
        .iter()
        .find(|thread| thread.subject == "CONDSTORE probe")
        .map(|thread| thread.id)
        .context("the appended message should sync")?;
    let view = store
        .thread_view(thread_id)?
        .context("the probe thread should load")?;
    assert!(!view.messages[0].is_flagged, "the probe starts unflagged");

    // Second sync: nothing changed, so the CONDSTORE path fetches no flags.
    sync_service.sync_account_and_wait(account_id)?;
    let detail = store
        .list_accounts()?
        .into_iter()
        .find(|account| account.id == account_id)
        .map(|account| account.sync_status.detail)
        .context("the account should load")?;
    assert!(
        detail.contains(skip_detail),
        "an unchanged sync should report the mod-sequence skip: {detail}"
    );

    // Another client flags the message; the next sync must see it.
    let mut other_client = RawImap::connect(
        3243,
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
    )?;
    other_client.command("SELECT INBOX")?;
    let search = other_client.command("SEARCH ALL")?;
    let sequence = search
        .split_whitespace()
        .find_map(|token| token.parse::<u32>().ok())
        .context("the search should find the appended message")?;
    other_client.command(&format!("STORE {sequence} +FLAGS (\\Flagged)"))?;
    other_client.command("LOGOUT")?;

    sync_service.sync_account_and_wait(account_id)?;
    let view = store
        .thread_view(thread_id)?
        .context("the probe thread should load")?;
    assert!(
        view.messages[0].is_flagged,
        "a flag change by another client should arrive through CHANGEDSINCE or QRESYNC"
    );

    // Steady state again: the merged flag map keeps the skip path working.
    sync_service.sync_account_and_wait(account_id)?;
    let detail = store
        .list_accounts()?
        .into_iter()
        .find(|account| account.id == account_id)
        .map(|account| account.sync_status.detail)
        .context("the account should load")?;
    assert!(
        detail.contains(skip_detail),
        "the flag change should be absorbed into the checkpoint: {detail}"
    );

    harness.down()?;
    Ok(())
}

/// IMAP over STARTTLS (#225): Dovecot on port 143 offers STARTTLS in
/// clear text, with a certificate from the test CA, and Zmail upgrades
/// before signing in, then syncs over the encrypted connection. The same
/// port in clear text (`imap://`, the other Dovecot tests) keeps working.
#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn signs_in_and_syncs_over_starttls() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = DockerMailHarness::start()?;
    zmail_security::tls::test_ca::trust();

    // Before signing in, in clear text, Dovecot lists STARTTLS.
    let mut clear = TcpStream::connect((MAIL_HARNESS_HOST, 3243))?;
    clear.set_read_timeout(Some(Duration::from_secs(10)))?;
    clear.write_all(b"T1 CAPABILITY\r\nT2 LOGOUT\r\n")?;
    let mut transcript = String::new();
    clear.read_to_string(&mut transcript)?;
    ensure!(
        transcript
            .lines()
            .filter(|line| line.contains("CAPABILITY"))
            .any(|line| line.split_whitespace().any(|token| token == "STARTTLS")),
        "Dovecot should offer STARTTLS on port 143: {transcript}"
    );

    let mut other_client = RawImap::connect(
        3243,
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
    )?;
    other_client.append(concat!(
        "From: peer@example.test\r\n",
        "Subject: STARTTLS probe\r\n",
        "To: mailuser@example.test\r\n",
        "Message-ID: <starttls-probe@example.test>\r\n",
        "\r\n",
        "Delivered before Zmail upgraded the connection.\r\n",
    ))?;
    other_client.command("LOGOUT")?;

    let runtime = Builder::new_current_thread().enable_all().build()?;
    runtime
        .block_on(zmail_imap::check_sign_in(
            MAIL_HARNESS_DOVECOT_STARTTLS_ENDPOINT,
            MAIL_HARNESS_DOVECOT_LOGIN,
            MAIL_HARNESS_DOVECOT_PASSWORD,
            AuthKind::Password,
        ))
        .with_context(|| harness.logs("dovecot", 40))
        .context("the connection test should sign in over STARTTLS")?;

    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&NewAccount {
        endpoint: MAIL_HARNESS_DOVECOT_STARTTLS_ENDPOINT.to_owned(),
        ..dovecot_account()
    })?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_DOVECOT_PASSWORD)?;
    let background = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(background.handle().clone(), store.clone(), secrets);
    sync_service
        .sync_account_and_wait(account_id)
        .with_context(|| harness.logs("dovecot", 40))?;
    let inbox = inbox_id(&store, account_id)?;
    ensure!(
        store
            .list_threads(inbox, 0..20)?
            .iter()
            .any(|thread| thread.subject == "STARTTLS probe"),
        "the STARTTLS sync should bring in the appended message"
    );
    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn resyncs_expunges_and_flags_through_qresync() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);

    let mut other_client = RawImap::connect(
        3243,
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
    )?;
    if !other_client.has_capability("QRESYNC")? {
        // Gate on the advertised capability instead of faking it; the
        // CONDSTORE test still covers servers without QRESYNC.
        println!("skipping: the Dovecot harness does not advertise QRESYNC");
        harness.down()?;
        return Ok(());
    }
    for subject in ["QRESYNC expunged", "QRESYNC flagged", "QRESYNC untouched"] {
        other_client.append(&format!(
            "From: peer@example.test\r\nSubject: {subject}\r\nTo: mailuser@example.test\r\n\r\n{subject} body.\r\n"
        ))?;
    }
    other_client.command("LOGOUT")?;

    let account_id = store.insert_account(&dovecot_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_DOVECOT_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    sync_service.sync_account_and_wait(account_id)?;
    sync_service.sync_account_and_wait(account_id)?;
    assert!(
        sync_detail(&store, account_id)?.contains("via QRESYNC"),
        "an unchanged mailbox should resync through QRESYNC"
    );

    // Another client expunges one message and flags another. Without
    // QRESYNC the expunge would force a full flag scan.
    let mut other_client = RawImap::connect(
        3243,
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
    )?;
    other_client.command("SELECT INBOX")?;
    let expunged = other_client.uid_for_subject("QRESYNC expunged")?;
    let flagged = other_client.uid_for_subject("QRESYNC flagged")?;
    other_client.command(&format!("UID STORE {expunged} +FLAGS (\\Deleted)"))?;
    other_client.command("EXPUNGE")?;
    other_client.command(&format!("UID STORE {flagged} +FLAGS (\\Seen \\Flagged)"))?;
    other_client.command("LOGOUT")?;

    sync_service.sync_account_and_wait(account_id)?;
    let detail = sync_detail(&store, account_id)?;
    assert!(
        detail.contains("opened with QRESYNC"),
        "the changes should arrive through the QRESYNC open: {detail}"
    );
    let threads = store.list_threads(inbox_id(&store, account_id)?, 0..20)?;
    assert!(
        !threads
            .iter()
            .any(|thread| thread.subject == "QRESYNC expunged"),
        "VANISHED (EARLIER) should drop the expunged message"
    );
    let flagged_thread = threads
        .iter()
        .find(|thread| thread.subject == "QRESYNC flagged")
        .context("the flagged message should remain")?;
    assert!(flagged_thread.is_flagged);
    assert_eq!(flagged_thread.unread_count, 0);
    assert!(
        threads
            .iter()
            .any(|thread| thread.subject == "QRESYNC untouched")
    );

    // The patched flag map is the new baseline.
    sync_service.sync_account_and_wait(account_id)?;
    assert!(sync_detail(&store, account_id)?.contains("via QRESYNC"));

    harness.down()?;
    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn idle_and_status_watchers_report_changes_beyond_the_inbox() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&imap_account())?;
    let target = store
        .sync_target(account_id)?
        .context("the GreenMail target should load")?;
    let runtime = BackgroundRuntime::start(2)?;

    let mut other_client = RawImap::connect(
        3143,
        MAIL_HARNESS_RECIPIENT_LOGIN,
        MAIL_HARNESS_RECIPIENT_PASSWORD,
    )?;
    let idle_supported = other_client.has_capability("IDLE")?;
    other_client.command("CREATE Projects")?;

    // GreenMail has no NOTIFY, so the pool plan applies: Inbox gets IDLE
    // (when offered) and the new folder is polled.
    let plan = runtime.handle().block_on(zmail_imap::plan_watch(
        &target,
        MAIL_HARNESS_RECIPIENT_PASSWORD,
        zmail_imap::MAX_WATCH_CONNECTIONS,
        true,
    ))?;
    let WatchPlan::Pool { idle, polled } = plan else {
        bail!("GreenMail should not get a NOTIFY plan");
    };
    assert!(polled.iter().any(|name| name == "Projects"), "{polled:?}");
    assert!(idle.len() + usize::from(!polled.is_empty()) <= zmail_imap::MAX_WATCH_CONNECTIONS);

    let (events_tx, events) = mpsc::channel();
    let mut watchers = Vec::new();
    if idle_supported {
        assert_eq!(idle.first().map(String::as_str), Some("INBOX"));
        let target = target.clone();
        let events_tx = events_tx.clone();
        watchers.push(runtime.handle().spawn(async move {
            let _ = zmail_imap::watch_idle(
                &target,
                MAIL_HARNESS_RECIPIENT_PASSWORD,
                "INBOX",
                move |event| {
                    let _ = events_tx.send(event);
                },
            )
            .await;
        }));
    } else {
        println!("GreenMail does not advertise IDLE; only the STATUS poller is exercised");
    }
    {
        let target = target.clone();
        watchers.push(runtime.handle().spawn(async move {
            let _ = zmail_imap::poll_status(
                &target,
                MAIL_HARNESS_RECIPIENT_PASSWORD,
                &["Projects".to_owned()],
                Duration::from_secs(2),
                move |event| {
                    let _ = events_tx.send(event);
                },
            )
            .await;
        }));
    }
    let expected_connects = watchers.len();
    for _ in 0..expected_connects {
        let event = events.recv_timeout(Duration::from_secs(20))?;
        assert_eq!(event, WatchEvent::Connected);
    }
    // Let the poller record its baseline.
    thread::sleep(Duration::from_secs(3));
    while events.try_recv().is_ok() {}

    if idle_supported {
        other_client.append("From: peer@example.test\r\nSubject: IDLE probe\r\n\r\nInbox.\r\n")?;
        wait_for_change(&events, "INBOX", Duration::from_secs(15))?;
    }
    other_client.append_to(
        "Projects",
        "From: peer@example.test\r\nSubject: STATUS probe\r\n\r\nProjects.\r\n",
    )?;
    wait_for_change(&events, "Projects", Duration::from_secs(15))?;
    other_client.command("LOGOUT")?;

    for watcher in watchers {
        watcher.abort();
    }
    harness.down()?;
    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn notify_reports_changes_in_any_mailbox() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&dovecot_account())?;
    let target = store
        .sync_target(account_id)?
        .context("the Dovecot target should load")?;

    let mut other_client = RawImap::connect(
        3243,
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
    )?;
    if !other_client.has_capability("NOTIFY")? {
        // Gate on the advertised capability instead of faking it.
        println!("skipping: the Dovecot harness does not advertise NOTIFY");
        harness.down()?;
        return Ok(());
    }
    other_client.command("CREATE Projects")?;

    let runtime = BackgroundRuntime::start(2)?;
    let plan = runtime.handle().block_on(zmail_imap::plan_watch(
        &target,
        MAIL_HARNESS_DOVECOT_PASSWORD,
        zmail_imap::MAX_WATCH_CONNECTIONS,
        true,
    ))?;
    assert_eq!(plan, WatchPlan::Notify);

    let (events_tx, events) = mpsc::channel();
    let watcher_target = target.clone();
    let watcher = runtime.handle().spawn(async move {
        zmail_imap::watch_notify(
            &watcher_target,
            MAIL_HARNESS_DOVECOT_PASSWORD,
            move |event| {
                let _ = events_tx.send(event);
            },
        )
        .await
    });
    assert_eq!(
        events.recv_timeout(Duration::from_secs(20))?,
        WatchEvent::Connected,
        "the server should accept NOTIFY SET"
    );

    other_client.append_to(
        "Projects",
        "From: peer@example.test\r\nSubject: NOTIFY probe\r\n\r\nProjects.\r\n",
    )?;
    wait_for_change(&events, "Projects", Duration::from_secs(15))?;
    other_client.command("LOGOUT")?;

    watcher.abort();
    harness.down()?;
    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn mail_watcher_syncs_mail_delivered_to_any_folder() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);

    let mut other_client = RawImap::connect(
        3243,
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
    )?;
    other_client.command("CREATE Projects")?;

    let account_id = store.insert_account(&dovecot_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_DOVECOT_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    sync_service.sync_account_and_wait(account_id)?;

    // The poll interval is far beyond the test, so only the live watchers
    // (NOTIFY on Dovecot, or the IDLE pool and STATUS poller) can bring
    // the message in; nothing below syncs directly.
    sync_service.start_mail_watcher_with_interval(Duration::from_secs(3600))?;
    thread::sleep(Duration::from_secs(3));
    // A wake (sleep or network change) drops and rebuilds every watcher
    // connection; the message must still arrive through the new ones.
    sync_service.signal_wake();
    thread::sleep(Duration::from_secs(3));
    other_client.append_to(
        "Projects",
        "From: peer@example.test\r\nSubject: Live folder probe\r\n\r\nNot the inbox.\r\n",
    )?;
    other_client.command("LOGOUT")?;

    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let projects = store
            .list_mailboxes(account_id)?
            .into_iter()
            .find(|mailbox| mailbox.name == "Projects")
            .map(|mailbox| mailbox.id);
        if let Some(projects) = projects
            && store
                .list_threads(projects, 0..20)?
                .iter()
                .any(|thread| thread.subject == "Live folder probe")
        {
            break;
        }
        if Instant::now() > deadline {
            bail!("mail delivered to Projects was not synced by the watcher within 60s");
        }
        thread::sleep(Duration::from_millis(250));
    }

    harness.down()?;
    Ok(())
}

/// Waits for a change report naming `mailbox`, skipping other reports.
fn wait_for_change(
    events: &mpsc::Receiver<WatchEvent>,
    mailbox: &str,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match events.recv_timeout(remaining) {
            Ok(WatchEvent::Changed {
                mailbox: Some(changed),
            }) if changed == mailbox => return Ok(()),
            Ok(_) => {}
            Err(_) => bail!("no change was reported for {mailbox} within {timeout:?}"),
        }
    }
}

fn sync_detail(store: &LocalStore, account_id: i64) -> Result<String> {
    store
        .list_accounts()?
        .into_iter()
        .find(|account| account.id == account_id)
        .map(|account| account.sync_status.detail)
        .context("the account should load")
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn hydrates_html_only_mail_through_the_sanitizer() -> Result<()> {
    use zmail_core::MessageRenderMode;

    let _harness_lock = live_harness_lock();
    let harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);

    // An HTML-only newsletter with a remote tracking image (issue #112).
    let mut other_client = RawImap::connect(
        3243,
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
    )?;
    other_client.append(concat!(
        "From: news@example.test\r\n",
        "Subject: HTML-only probe\r\n",
        "To: mailuser@example.test\r\n",
        "Message-ID: <html-only-probe@example.test>\r\n",
        "MIME-Version: 1.0\r\n",
        "Content-Type: text/html; charset=utf-8\r\n",
        "\r\n",
        "<html><body><h1>Your new dashboard</h1><p>Faster exports</p>",
        "<img src=\"https://tracker.example.test/open.gif\">",
        "<table><tr><td>Plan</td><td>Price</td></tr>",
        "<tr><td>Starter</td><td>EUR 9</td></tr></table></body></html>\r\n",
    ))?;
    other_client.command("LOGOUT")?;

    let account_id = store.insert_account(&dovecot_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_DOVECOT_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    sync_service.sync_account_and_wait(account_id)?;

    let thread_id = store
        .list_threads(inbox_id(&store, account_id)?, 0..10)?
        .iter()
        .find(|thread| thread.subject == "HTML-only probe")
        .map(|thread| thread.id)
        .context("the HTML-only message should sync")?;
    let hydrated = runtime
        .handle()
        .block_on(sync_service.hydrate_thread_body_and_wait(account_id, thread_id))?;
    assert_eq!(hydrated, 1, "the HTML-only body should hydrate");

    let view = store
        .thread_view(thread_id)?
        .context("the HTML-only thread should load")?;
    let message = &view.messages[0];
    assert_eq!(message.render_mode, MessageRenderMode::SanitizedHtml);
    assert!(message.body_text.is_none());
    let sanitized_html = message
        .sanitized_html
        .as_deref()
        .context("the sanitized HTML should be stored")?;
    assert!(sanitized_html.contains("<img src=\"zmail-blocked:0\">"));
    assert!(!sanitized_html.contains("tracker.example.test"));
    assert!(
        message.has_remote_content,
        "the remote image must be reported"
    );
    assert!(
        message
            .rendered_body
            .contains("Your new dashboard\n\nFaster exports\n\nPlan  Price\nStarter  EUR 9"),
        "block elements and table cells keep their separators: {:?}",
        message.rendered_body
    );

    harness.down()?;
    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn background_indexing_makes_unopened_bodies_searchable() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&imap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_RECIPIENT_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    // Runners report no battery, but pin the conditions so the test never
    // depends on the host.
    sync_service.set_power_monitor(Arc::new(PluggedIn));

    // Three messages whose bodies carry words found nowhere in the headers.
    let words = ["cormorant", "kittiwake", "guillemot"];
    let smtp_runtime = Builder::new_current_thread().enable_all().build()?;
    for word in words {
        smtp_runtime.block_on(submit_text_message(
            &harness_submission(),
            &SubmittedMessage {
                envelope_from: MAIL_HARNESS_SENDER.to_owned(),
                from_name: Some("Harness Sender".to_owned()),
                recipients: vec![MAIL_HARNESS_RECIPIENT.to_owned()],
                subject: format!("Indexing check {word}"),
                text_body: format!("The body mentions the seabird {word}x only here."),
            },
        ))?;
    }
    sync_service.sync_account_and_wait(account_id)?;

    for word in words {
        assert!(
            store
                .search_threads(account_id, &format!("{word}x"), 10)?
                .is_empty(),
            "header-only sync cannot find body text yet"
        );
    }
    let before = store.index_progress(account_id)?;
    assert!(before.pending() >= words.len(), "{before:?}");

    let report = sync_service.index_account_and_wait(account_id)?;
    assert_eq!(report.paused, None);
    assert!(report.indexed >= words.len(), "{report:?}");
    let after = store.index_progress(account_id)?;
    assert_eq!(after.pending(), 0, "{after:?}");
    for word in words {
        let hits = store.search_threads(account_id, &format!("{word}x"), 10)?;
        assert_eq!(hits.len(), 1, "{word} should be searchable after indexing");
        assert_eq!(hits[0].subject, format!("Indexing check {word}"));
    }
    // Indexing peeks: nothing it fetched was marked read on the server.
    sync_service.sync_account_and_wait(account_id)?;
    let unread = store.search_threads(account_id, "is:unread subject:indexing", 10)?;
    assert_eq!(unread.len(), words.len());

    // A second pass has nothing left to do.
    assert_eq!(sync_service.index_account_and_wait(account_id)?.indexed, 0);
    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn server_search_finds_unindexed_and_unsynced_imap_mail() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&imap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_RECIPIENT_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    let smtp_runtime = Builder::new_current_thread().enable_all().build()?;
    let send = |subject: &str, body: &str| {
        smtp_runtime.block_on(submit_text_message(
            &harness_submission(),
            &SubmittedMessage {
                envelope_from: MAIL_HARNESS_SENDER.to_owned(),
                from_name: Some("Harness Sender".to_owned()),
                recipients: vec![MAIL_HARNESS_RECIPIENT.to_owned()],
                subject: subject.to_owned(),
                text_body: body.to_owned(),
            },
        ))
    };
    let server_search = |query: &str| {
        runtime
            .handle()
            .block_on(sync_service.search_server_and_wait(account_id, query))
    };

    send(
        "Server search indexed",
        "Only the body names the shearwaterx.",
    )?;
    sync_service.sync_account_and_wait(account_id)?;
    // Headers only: the local index cannot see the body word.
    assert!(
        store
            .search_threads(account_id, "shearwaterx", 10)?
            .is_empty()
    );
    assert!(store.search_needs_server(account_id, "shearwaterx")?);

    let report = server_search("shearwaterx")?;
    assert_eq!((report.hits, report.fetched_by_sync), (1, 0), "{report:?}");
    let hits = store.search_threads(account_id, "shearwaterx", 10)?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].subject, "Server search indexed");
    assert!(hits[0].from_server);

    // State operators reach the server as SEARCH keys, and `in:` limits the
    // mailboxes searched.
    assert_eq!(server_search("shearwaterx is:read")?.hits, 0);
    assert_eq!(server_search("shearwaterx -is:read")?.hits, 1);
    assert_eq!(server_search("shearwaterx in:archive")?.hits, 0);
    assert!(
        store
            .search_threads(account_id, "shearwaterx in:archive", 10)?
            .is_empty()
    );
    // Header operators are matched locally too and need no server.
    assert!(!store.search_needs_server(account_id, "from:sender subject:indexed")?);

    // Mail delivered after the last sync: found on the server and brought
    // in by exactly one sync, still marked as a server hit (IMAP syncs
    // headers only).
    send("Server search late", "A late skuax arrives.")?;
    let report = server_search("skuax")?;
    assert_eq!((report.hits, report.fetched_by_sync), (1, 1), "{report:?}");
    let hits = store.search_threads(account_id, "skuax", 10)?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].subject, "Server search late");
    assert!(hits[0].from_server);

    // Once indexed, the same query is answered locally and needs no server.
    sync_service.index_account_and_wait(account_id)?;
    let hits = store.search_threads(account_id, "skuax", 10)?;
    assert!(!hits[0].from_server);
    assert!(!store.search_needs_server(account_id, "skuax")?);
    Ok(())
}

/// Non-ASCII search text goes to the server as a `CHARSET UTF-8`
/// non-synchronizing literal, which needs `LITERAL+` (or `LITERAL-`):
/// Dovecot advertises it, so the literal path runs against a real server
/// here (#170).
#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn server_search_finds_non_ascii_text_on_dovecot() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);

    let mut other_client = RawImap::connect(
        3243,
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
    )?;
    ensure!(
        other_client.has_capability("LITERAL+")?,
        "Dovecot should advertise LITERAL+, or this test checks nothing"
    );
    // UTF-8 in the body as 8-bit text, and in the subject as an RFC 2047
    // encoded word (`Crème brûlée recipe`).
    other_client.append(concat!(
        "From: news@example.test\r\n",
        "Subject: =?UTF-8?Q?Cr=C3=A8me_br=C3=BBl=C3=A9e_recipe?=\r\n",
        "To: mailuser@example.test\r\n",
        "Message-ID: <utf8-search-probe@example.test>\r\n",
        "MIME-Version: 1.0\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n",
        "Content-Transfer-Encoding: 8bit\r\n",
        "\r\n",
        "Bring the smørrebrødx to the picnic.\r\n",
    ))?;
    other_client.command("LOGOUT")?;

    let account_id = store.insert_account(&dovecot_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_DOVECOT_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    sync_service.sync_account_and_wait(account_id)?;
    let server_search = |query: &str| {
        runtime
            .handle()
            .block_on(sync_service.search_server_and_wait(account_id, query))
    };

    // Headers only: the local index cannot see the body word.
    assert!(
        store
            .search_threads(account_id, "smørrebrødx", 10)?
            .is_empty()
    );
    let report = server_search("smørrebrødx")?;
    assert!(report.searched, "{report:?}");
    assert_eq!((report.hits, report.fetched_by_sync), (1, 0), "{report:?}");
    let hits = store.search_threads(account_id, "smørrebrødx", 10)?;
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].subject, "Crème brûlée recipe");
    assert!(hits[0].from_server);

    // The server matched the text rather than everything: a second
    // non-ASCII word it does not hold leaves no hit.
    assert_eq!(server_search("smørrebrødx blåbærx")?.hits, 0);

    // A header key with non-ASCII text, through the adapter itself.
    let target = store
        .sync_target(account_id)?
        .context("the sync target should load")?;
    let hits = runtime.handle().block_on(zmail_imap::search_messages(
        &target,
        MAIL_HARNESS_DOVECOT_PASSWORD,
        &zmail_core::search::SearchQuery::parse("subject:brûlée"),
        &["INBOX".to_owned()],
        10,
    ))?;
    assert_eq!(hits.len(), 1, "{hits:?}");

    harness.down()?;
    Ok(())
}

/// A power monitor for machines on mains power with an unmetered link.
struct PluggedIn;

impl PowerMonitor for PluggedIn {
    fn conditions(&self) -> PowerConditions {
        PowerConditions {
            on_battery: Some(false),
            metered: Some(false),
        }
    }
}

fn harness_submission() -> SubmissionConfig {
    SubmissionConfig {
        host: MAIL_HARNESS_HOST.to_owned(),
        port: MAIL_HARNESS_SMTP_PORT,
        username: Some(MAIL_HARNESS_SENDER_LOGIN.to_owned()),
        secret: Some(MAIL_HARNESS_SENDER_PASSWORD.to_owned().into()),
        auth: AuthKind::Password,
        security: SubmissionSecurity::Plain,
        hello_name: "localhost".to_owned(),
    }
}

fn dovecot_account() -> NewAccount {
    NewAccount {
        display_name: "Dovecot Harness".to_owned(),
        protocol: ProtocolKind::Imap,
        auth: AuthKind::Password,
        endpoint: MAIL_HARNESS_DOVECOT_ENDPOINT.to_owned(),
        username: MAIL_HARNESS_DOVECOT_LOGIN.to_owned(),
        cache_policy: CachePolicySummary::performance_first(),
        outgoing: None,
        identities: vec![NewIdentity {
            display_name: "Dovecot Recipient".to_owned(),
            email_address: "mailuser@example.test".to_owned(),
            signature: String::new(),
            is_primary: true,
        }],
    }
}

fn imap_account() -> NewAccount {
    NewAccount {
        display_name: "Phase 2b Harness".to_owned(),
        protocol: ProtocolKind::Imap,
        auth: AuthKind::Password,
        endpoint: MAIL_HARNESS_IMAP_ENDPOINT.to_owned(),
        username: MAIL_HARNESS_RECIPIENT_LOGIN.to_owned(),
        cache_policy: CachePolicySummary::performance_first(),
        outgoing: Some(OutgoingConfig::smtp_default(MAIL_HARNESS_HOST)),
        identities: vec![NewIdentity {
            display_name: "Phase 2b Recipient".to_owned(),
            email_address: MAIL_HARNESS_RECIPIENT.to_owned(),
            signature: "Regards,\nPhase 2b Recipient".to_owned(),
            is_primary: true,
        }],
    }
}

/// The recipient's account, sending through the harness's SMTP server.
fn sending_imap_account() -> NewAccount {
    NewAccount {
        outgoing: Some(OutgoingConfig {
            kind: SubmissionKind::Smtp,
            host: Some(MAIL_HARNESS_HOST.to_owned()),
            port: Some(MAIL_HARNESS_SMTP_PORT),
            username: Some(MAIL_HARNESS_RECIPIENT_LOGIN.to_owned()),
            security: Some(SubmissionSecurity::Plain),
            hello_name: "localhost".to_owned(),
        }),
        ..imap_account()
    }
}

fn inbox_id(store: &LocalStore, account_id: i64) -> Result<i64> {
    store
        .list_mailboxes(account_id)?
        .into_iter()
        .find(|mailbox| mailbox.name.eq_ignore_ascii_case("INBOX"))
        .map(|mailbox| mailbox.id)
        .context("synced account should contain an INBOX mailbox")
}

/// Snooze on Dovecot (#138, ADR 0011): Zmail makes the Snoozed folder,
/// the snooze moves the message there on the server, and waking it moves
/// it back to INBOX without `\Seen`. The message is on the server in one
/// folder or the other throughout.
#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn snoozes_into_a_folder_it_makes_and_wakes_back_to_the_inbox_unread() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let subject = format!(
        "Snooze probe {}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis()
    );

    let mut other_client = RawImap::connect(
        3243,
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
    )?;
    other_client.append(&format!(
        "From: peer@example.test\r\nSubject: {subject}\r\nTo: mailuser@example.test\r\n\
         Message-ID: <{}@example.test>\r\n\r\nWake me later.\r\n",
        subject.replace(' ', "-")
    ))?;
    other_client.command("SELECT INBOX")?;
    let uid = other_client.uid_for_subject(&subject)?;
    other_client.command(&format!("UID STORE {uid} +FLAGS (\\Seen)"))?;
    other_client.command("LOGOUT")?;

    let account_id = store.insert_account(&dovecot_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_DOVECOT_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    sync_service.sync_account_and_wait(account_id)?;

    let waiter = Builder::new_current_thread().enable_all().build()?;
    let snoozed_id = waiter.block_on(sync_service.ensure_snoozed_mailbox_and_wait(account_id))?;
    assert_eq!(
        waiter.block_on(sync_service.ensure_snoozed_mailbox_and_wait(account_id))?,
        snoozed_id,
        "a second snooze finds the folder"
    );
    let thread_id = store
        .list_threads(inbox_id(&store, account_id)?, 0..100)?
        .into_iter()
        .find(|thread| thread.subject == subject)
        .map(|thread| thread.id)
        .context("the probe should sync")?;

    store.thread_batch(|batch| batch.snooze_thread(thread_id, "2099-01-01T08:00:00Z"))??;
    sync_service.sync_account_and_wait(account_id)?;

    let snoozed_name = store
        .list_mailboxes(account_id)?
        .into_iter()
        .find(|mailbox| mailbox.id == snoozed_id)
        .map(|mailbox| mailbox.name)
        .context("the Snoozed folder stays after a sync")?;
    let mut other_client = RawImap::connect(
        3243,
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
    )?;
    let listed = other_client.command("LIST \"\" \"*\"")?;
    assert!(
        listed.contains(&snoozed_name),
        "the folder is on the server: {listed}"
    );
    other_client.command("SELECT INBOX")?;
    assert!(
        other_client.uid_for_subject(&subject).is_err(),
        "the message left the inbox"
    );
    other_client.command(&format!("SELECT \"{snoozed_name}\""))?;
    other_client.uid_for_subject(&subject)?;
    other_client.command("LOGOUT")?;
    assert_eq!(
        store
            .snooze_wake_times(&[thread_id])?
            .get(&thread_id)
            .map(String::as_str),
        Some("2099-01-01T08:00:00Z"),
        "the snooze survives the sync that moved it"
    );

    // Its time comes.
    let woken = store.wake_due_snoozes("2099-01-01T08:00:00Z", Some(account_id))?;
    assert_eq!(woken.len(), 1);
    sync_service.sync_account_and_wait(account_id)?;

    let mut other_client = RawImap::connect(
        3243,
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
    )?;
    other_client.command(&format!("SELECT \"{snoozed_name}\""))?;
    assert!(
        other_client.uid_for_subject(&subject).is_err(),
        "the message left the Snoozed folder"
    );
    other_client.command("SELECT INBOX")?;
    let uid = other_client.uid_for_subject(&subject)?;
    let flags = other_client.command(&format!("UID FETCH {uid} (FLAGS)"))?;
    assert!(!flags.contains("\\Seen"), "it came back unread: {flags}");
    other_client.command("LOGOUT")?;
    let back = store
        .list_threads(inbox_id(&store, account_id)?, 0..100)?
        .into_iter()
        .find(|thread| thread.subject == subject)
        .context("the message is back in the inbox after the sync")?;
    assert_eq!(back.unread_count, 1);

    harness.down()?;
    Ok(())
}

/// Automatic replies on an IMAP account through Dovecot's ManageSieve
/// (Pigeonhole, port 4190, STARTTLS with the test CA's certificate,
/// #138): a sync finds the server offers them; switching them on from
/// Zmail uploads and activates its own `zmail-vacation` script, which
/// reads back as it was saved, subject and message escaped whatever they
/// hold; switching them off deactivates it and keeps it; and with the
/// user's own script active, Zmail refuses and leaves it as it was.
#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn automatic_replies_go_through_managesieve_on_dovecot() -> Result<()> {
    use zmail_core::auto_reply::{
        AutoReplyChange, AutoReplyLimits, AutoReplyPhase, OWN_FILTERS_REFUSAL,
    };
    use zmail_imap::sieve::{
        SCRIPT_NAME, SieveAutoReply, managesieve::ManageSieve, managesieve::SieveServer,
        read_auto_reply, script::MARKER,
    };

    let _harness_lock = live_harness_lock();
    let harness = DockerMailHarness::start()?;
    zmail_security::tls::test_ca::trust();
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let server = SieveServer::for_imap_endpoint(MAIL_HARNESS_DOVECOT_ENDPOINT)?;
    ensure!(server.port == 4190, "ManageSieve's own port");

    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&dovecot_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_DOVECOT_PASSWORD)?;
    let background = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(background.handle().clone(), store.clone(), secrets);

    // The sync finds ManageSieve with vacation, date and relational.
    sync_service
        .sync_account_and_wait(account_id)
        .with_context(|| harness.logs("dovecot", 60))?;
    ensure!(
        store.auto_reply(account_id)? == Some(zmail_core::auto_reply::AutoReply::default()),
        "off, and offered: {:?}\n{}",
        store.auto_reply(account_id)?,
        harness.logs("dovecot", 60)
    );
    ensure!(store.auto_reply_limits(account_id)? == AutoReplyLimits::default());

    // On, from Zmail, with text that has to be escaped.
    let subject = "Away \"for now\" \\ back soon";
    let message = ".\n..\n.hidden\nkeep;\n}\n# not a comment\n${hex:41}\nGrüße, Rob";
    let saved = runtime
        .block_on(sync_service.set_auto_reply_and_wait(
            account_id,
            AutoReplyChange {
                enabled: Some(true),
                from_date: Some(Some("2020-01-01T00:00:00Z".to_owned())),
                to_date: Some(Some("2099-01-01T00:00:00Z".to_owned())),
                subject: Some(Some(subject.to_owned())),
                text_body: Some(Some(message.to_owned())),
                html_body: None,
            },
        ))
        .with_context(|| harness.logs("dovecot", 60))?;
    ensure!(saved.enabled, "{saved:?}");
    ensure!(saved.subject.as_deref() == Some(subject), "{saved:?}");
    ensure!(saved.text_body.as_deref() == Some(message), "{saved:?}");
    ensure!(saved.from_date.as_deref() == Some("2020-01-01T00:00:00Z"));
    ensure!(saved.to_date.as_deref() == Some("2099-01-01T00:00:00Z"));
    ensure!(saved.phase_at(zmail_core::time::Stamp::now()) == AutoReplyPhase::On);
    ensure!(store.auto_reply(account_id)? == Some(saved.clone()));

    // Read back on its own: the script is Zmail's, and active.
    let read = runtime.block_on(read_auto_reply(
        &server,
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
        AuthKind::Password,
    ))?;
    ensure!(
        read == SieveAutoReply::Read {
            reply: saved.clone(),
            limits: AutoReplyLimits::default(),
        },
        "{read:?}"
    );
    let mut session = runtime.block_on(ManageSieve::connect(&server))?;
    runtime.block_on(session.authenticate(
        MAIL_HARNESS_DOVECOT_LOGIN,
        MAIL_HARNESS_DOVECOT_PASSWORD,
        AuthKind::Password,
    ))?;
    let scripts = runtime.block_on(session.list_scripts())?;
    ensure!(
        scripts.len() == 1 && scripts[0].name == SCRIPT_NAME && scripts[0].active,
        "{scripts:?}"
    );
    let script = runtime.block_on(session.get_script(SCRIPT_NAME))?;
    ensure!(script.starts_with(MARKER), "{script}");

    // Off: deactivated, kept.
    let off = runtime.block_on(sync_service.set_auto_reply_and_wait(
        account_id,
        AutoReplyChange {
            enabled: Some(false),
            ..AutoReplyChange::default()
        },
    ))?;
    ensure!(
        !off.enabled && off.text_body.as_deref() == Some(message),
        "{off:?}"
    );
    let scripts = runtime.block_on(session.list_scripts())?;
    ensure!(
        scripts.len() == 1 && !scripts[0].active,
        "kept, inactive: {scripts:?}"
    );

    // The user's own filters, active: Zmail refuses and changes nothing.
    let filters = "require \"fileinto\";\r\nif header :contains \"subject\" \"[list]\" {\r\n  fileinto \"INBOX\";\r\n}\r\n";
    runtime.block_on(session.put_script("my-filters", filters))?;
    runtime.block_on(session.set_active("my-filters"))?;
    let error = runtime
        .block_on(sync_service.set_auto_reply_and_wait(
            account_id,
            AutoReplyChange {
                enabled: Some(true),
                ..AutoReplyChange::default()
            },
        ))
        .err()
        .context("Zmail should refuse beside the user's own filters")?;
    ensure!(error.to_string() == OWN_FILTERS_REFUSAL, "{error:#}");
    ensure!(
        store.auto_reply_limits(account_id)?.own_filters,
        "the store knows why"
    );
    let scripts = runtime.block_on(session.list_scripts())?;
    ensure!(
        scripts
            .iter()
            .any(|script| script.name == "my-filters" && script.active),
        "{scripts:?}"
    );
    ensure!(runtime.block_on(session.get_script("my-filters"))? == filters);
    ensure!(
        runtime
            .block_on(session.get_script(SCRIPT_NAME))?
            .starts_with(MARKER),
        "Zmail's own script is still there"
    );
    runtime.block_on(session.set_active(""))?;
    runtime.block_on(session.delete_script("my-filters"))?;
    runtime.block_on(session.logout());

    harness.down()?;
    Ok(())
}
