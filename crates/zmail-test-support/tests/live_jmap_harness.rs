//! Live JMAP sync test for the Docker mail harness.

use std::{
    io::{BufRead, BufReader, Write},
    net::TcpStream,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use tokio::runtime::Builder;
use zmail_core::{
    AuthKind, CachePolicySummary, NewAccount, NewDraft, NewIdentity, OutboxJobState,
    OutgoingAttachment, OutgoingConfig, OutgoingMessage, PendingOp, PendingOpKind, ProtocolKind,
};
use zmail_jmap::{PUSH_PING_INTERVAL, PushEvent, PushPreference, PushTransport};
use zmail_security::{InMemorySecretStore, SecretStore};
use zmail_smtp::{
    SubmissionConfig, SubmissionSecurity, SubmittedMessage, submit_outgoing_message,
    submit_text_message,
};
use zmail_store::LocalStore;
use zmail_sync::{BackgroundRuntime, SyncService};
use zmail_test_support::{
    DockerMailHarness, MAIL_HARNESS_HOST, MAIL_HARNESS_JMAP_ACCOUNT,
    MAIL_HARNESS_JMAP_ADMIN_ENDPOINT, MAIL_HARNESS_JMAP_ENDPOINT, MAIL_HARNESS_JMAP_PASSWORD,
    MAIL_HARNESS_JMAP_SMTP_PORT, MAIL_HARNESS_SENDER, MAIL_HARNESS_SENDER_PASSWORD,
    live_harness_lock,
};

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn syncs_mail_from_a_live_jmap_server() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;

    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;

    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    submit_harness_message(
        "Phase 2b JMAP initial sync",
        "This message primes the live JMAP sync test.",
    )?;

    sync_until_subject(
        &sync_service,
        &store,
        account_id,
        "Phase 2b JMAP initial sync",
    )?;
    let inbox_mailbox_id = inbox_id(&store, account_id)?;
    let initial_message_count = store.stats()?.message_count;
    let initial_threads = store.list_threads(inbox_mailbox_id, 0..20)?;
    assert!(
        initial_threads
            .iter()
            .any(|thread| thread.subject == "Phase 2b JMAP initial sync"),
        "initial JMAP sync should surface the injected SMTP message"
    );

    submit_harness_message(
        "Phase 2b JMAP incremental sync",
        "This message validates the next incremental JMAP sync.",
    )?;

    let roundtrip_thread_id = sync_until_subject(
        &sync_service,
        &store,
        account_id,
        "Phase 2b JMAP incremental sync",
    )?;
    assert!(
        store.stats()?.message_count > initial_message_count,
        "message count should increase after the second SMTP injection"
    );

    let preview = store
        .message_preview(roundtrip_thread_id)?
        .context("JMAP roundtrip thread should have a preview")?;
    assert!(preview.body_preview.contains("incremental JMAP sync"));

    // The sync reads the headers a reply needs, and the header-only fetch
    // for mail stored before Zmail kept them reads the same ones.
    let synced = store
        .thread_view(roundtrip_thread_id)?
        .context("the JMAP round-trip thread should load")?;
    let message = &synced.messages[0];
    assert!(message.headers.captured, "the sync reads the reply headers");
    assert!(
        message.headers.message_id.is_some(),
        "the JMAP message's Message-ID is stored: {:?}",
        message.headers
    );
    let target = store
        .sync_target(account_id)?
        .context("the JMAP account should have a sync target")?;
    let fetched = runtime
        .handle()
        .block_on(zmail_jmap::fetch_message_headers(
            &target,
            MAIL_HARNESS_JMAP_PASSWORD,
            std::slice::from_ref(&message.remote_id),
        ))?;
    assert_eq!(
        fetched,
        [(message.remote_id.clone(), message.headers.clone())]
    );

    // Local mailbox operations queue server write-back and the next sync
    // applies them through JMAP Email/set.
    store.set_thread_read(roundtrip_thread_id, true)?;
    store.set_thread_flagged(roundtrip_thread_id, true)?;
    assert_eq!(
        store.list_pending_ops(account_id)?.len(),
        2,
        "read and flag should queue JMAP write-back operations"
    );
    sync_service.sync_account_and_wait(account_id)?;
    assert!(
        store.list_pending_ops(account_id)?.is_empty(),
        "the JMAP write-back operations should be applied and drained"
    );

    // Move the thread into another mailbox the server already exposes.
    let mailboxes = store.list_mailboxes(account_id)?;
    let target = mailboxes
        .iter()
        .find(|mailbox| !mailbox.name.eq_ignore_ascii_case("Inbox"))
        .context("the JMAP server should expose a second mailbox")?;
    let target_id = target.id;
    let target_name = target.name.clone();
    store.move_thread(roundtrip_thread_id, target_id)?;
    sync_service.sync_account_and_wait(account_id)?;
    assert!(
        store.list_pending_ops(account_id)?.is_empty(),
        "the JMAP move should be applied and drained"
    );
    let moved_threads = store.list_threads(target_id, 0..50)?;
    assert!(
        moved_threads
            .iter()
            .any(|thread| thread.subject == "Phase 2b JMAP incremental sync"),
        "the moved thread should appear in the {target_name} mailbox"
    );

    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn downloads_jmap_attachment_blobs_into_the_store() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;

    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;

    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    // Prime the account once so the attachment sync is incremental.
    sync_service.sync_account_and_wait(account_id)?;

    let blob = b"JMAP attachment round trip payload.\n".to_vec();
    submit_harness_attachment_message(
        "Phase 2b JMAP attachment",
        "This message carries an attachment blob.",
        "notes.txt",
        blob.clone(),
    )?;

    let thread_id = sync_until_subject(
        &sync_service,
        &store,
        account_id,
        "Phase 2b JMAP attachment",
    )?;
    let view = store
        .thread_view(thread_id)?
        .context("the attachment thread should load")?;
    assert!(
        view.has_attachments,
        "the JMAP thread should carry the attachment flag"
    );
    let message = view
        .messages
        .iter()
        .find(|message| !message.attachments.is_empty())
        .context("the JMAP message should list its downloaded attachment")?;
    let attachment = &message.attachments[0];
    assert_eq!(attachment.filename, "notes.txt");
    assert_eq!(attachment.size_bytes, blob.len() as u64);

    let destination =
        std::env::temp_dir().join(format!("zmail-jmap-attachment-save-{}", std::process::id()));
    let saved = store.save_attachment(attachment.id, &destination)?;
    let written = std::fs::read(&saved).context("the saved blob should read back")?;
    assert_eq!(written, blob, "save-as writes the original bytes");
    let _ = std::fs::remove_dir_all(&destination);

    Ok(())
}

fn submit_harness_attachment_message(
    subject: &str,
    body: &str,
    filename: &str,
    bytes: Vec<u8>,
) -> Result<()> {
    let smtp_runtime = Builder::new_current_thread().enable_all().build()?;
    smtp_runtime.block_on(async {
        zmail_smtp::submit_outgoing_message(
            &SubmissionConfig {
                host: MAIL_HARNESS_HOST.to_owned(),
                port: MAIL_HARNESS_JMAP_SMTP_PORT,
                username: None,
                secret: None,
                auth: AuthKind::Password,
                security: SubmissionSecurity::Plain,
                hello_name: "localhost".to_owned(),
            },
            &OutgoingMessage {
                from_email: "external-sender@phase2b.test".to_owned(),
                from_name: Some("External Sender".to_owned()),
                to: vec![MAIL_HARNESS_JMAP_ACCOUNT.to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                reply_to: Vec::new(),
                subject: subject.to_owned(),
                text_body: body.to_owned(),
                attachments: vec![OutgoingAttachment {
                    filename: filename.to_owned(),
                    content_type: "text/plain".to_owned(),
                    bytes,
                }],
                message_id: None,
                in_reply_to: None,
                references: Vec::new(),
                reply_action: None,
            },
        )
        .await
    })
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn event_source_pushes_new_mail() -> Result<()> {
    assert_push_reports_new_mail(PushPreference::EventSource, PushTransport::EventSource)
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn websocket_pushes_new_mail() -> Result<()> {
    assert_push_reports_new_mail(PushPreference::WebSocket, PushTransport::WebSocket)
}

/// Opens a push session over one transport, delivers a message, and
/// asserts the session reports the change long before the keepalive
/// interval could have woken it.
fn assert_push_reports_new_mail(
    preference: PushPreference,
    transport: PushTransport,
) -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;

    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;

    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets.clone());
    sync_service.sync_account_and_wait(account_id)?;

    let target = store
        .sync_target(account_id)?
        .with_context(|| "the JMAP target should load")?;
    let secret = secrets.get_account_secret(account_id)?;
    let (events_tx, events) = mpsc::channel();
    let watch = runtime.handle().spawn(async move {
        zmail_jmap::watch_mail_changes(&target, &secret, preference, move |event| {
            let _ = events_tx.send(event);
        })
        .await
    });

    let first = events
        .recv_timeout(Duration::from_secs(20))
        .context("the push session should connect")?;
    assert_eq!(first, PushEvent::Connected(transport));
    // Drop anything the server sends straight after connecting, so only a
    // push caused by the delivery below can pass.
    while events.recv_timeout(Duration::from_secs(2)).is_ok() {}

    submit_harness_message(
        "Phase 2b JMAP push",
        "This message should wake the push session.",
    )?;
    let started = Instant::now();
    let pushed = events.recv_timeout(Duration::from_secs(20));
    match pushed {
        Ok(PushEvent::MailChanged) => watch.abort(),
        Ok(other) => bail!("unexpected push event {other:?}"),
        Err(_) => {
            // A late push (for example one released by the 30 s heartbeat)
            // points at buffering between the server and the client.
            let late = events
                .recv_timeout(Duration::from_secs(25))
                .map(|event| format!("{event:?} after {:?}", started.elapsed()));
            println!("late push: {late:?}");
            println!("james logs:\n{}", harness.logs("james", 80));
            println!("nginx logs:\n{}", harness.logs("jmap-proxy", 40));
            // Tell a push session that ended apart from a delivery that
            // never happened, so a failure says which side broke.
            let session = if watch.is_finished() {
                format!("ended with {:?}", runtime.handle().block_on(watch))
            } else {
                watch.abort();
                "was still open".to_owned()
            };
            let delivered =
                sync_until_subject(&sync_service, &store, account_id, "Phase 2b JMAP push").is_ok();
            bail!(
                "no {transport:?} push arrived within 20s of delivery; the session {session}, \
                 and the message was {}delivered",
                if delivered { "" } else { "not " }
            );
        }
    }
    assert!(
        started.elapsed() < PUSH_PING_INTERVAL,
        "the push is a real state change, not a keepalive"
    );
    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn mail_watcher_applies_pushed_changes_incrementally() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;

    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;

    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets.clone());
    submit_harness_message("Phase 2b JMAP before push", "Synced by the full sync.")?;
    sync_until_subject(
        &sync_service,
        &store,
        account_id,
        "Phase 2b JMAP before push",
    )?;

    // The poll interval is far beyond the test, so only push can bring the
    // next message in; nothing below calls sync directly.
    sync_service.start_mail_watcher_with_interval(Duration::from_secs(3600))?;
    // Let the connect-time resync settle before delivering.
    thread::sleep(Duration::from_secs(3));
    submit_harness_message(
        "Phase 2b JMAP pushed",
        "Delivered while the watcher listens.",
    )?;
    James::for_account(&store, account_id)?.wait_for_email("the pushed message", |email| {
        email["subject"] == "Phase 2b JMAP pushed"
    })?;
    let thread_id = wait_for_subject(&store, account_id, "Phase 2b JMAP pushed", 30)?;
    // A full sync records the query state; Email/changes clears it. A
    // fallback to the full sync after the push would show up here.
    let checkpoint = sync_checkpoint(&store, account_id)?;
    assert!(
        checkpoint["email_state"].is_string() && checkpoint["email_query_state"].is_null(),
        "pushed mail should arrive through Email/changes, checkpoint {checkpoint}"
    );
    let preview = store
        .message_preview(thread_id)?
        .context("the pushed thread should have a preview")?;
    assert!(
        preview
            .body_preview
            .contains("Delivered while the watcher listens")
    );

    // A wake (sleep or network change) drops the push connection; the
    // watcher must reconnect at once for the next change to arrive.
    sync_service.signal_wake();
    thread::sleep(Duration::from_secs(3));

    // Another client marks the message read; the keyword change arrives as
    // an `updated` id and keeps the stored body.
    let remote_id = store
        .account_mailbox_snapshots(account_id)?
        .into_iter()
        .flat_map(|mailbox| mailbox.threads)
        .flat_map(|thread| thread.messages)
        .find(|message| message.subject == "Phase 2b JMAP pushed")
        .map(|message| message.remote_id)
        .context("the pushed message should be stored")?;
    let target = store
        .sync_target(account_id)?
        .context("the JMAP target should load")?;
    let secret = secrets.get_account_secret(account_id)?;
    let report = runtime.handle().block_on(zmail_jmap::apply_pending_ops(
        &target,
        &secret,
        &[PendingOp {
            id: 1,
            account_id,
            kind: PendingOpKind::MarkRead,
            source_mailbox: "INBOX".to_owned(),
            remote_id,
            target_mailbox: None,
            attempts: 0,
            last_error: None,
        }],
    ))?;
    assert_eq!(report.applied, vec![1], "the other client marks it read");

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let thread = store
            .thread_view(thread_id)?
            .context("the pushed thread should still exist")?;
        if thread.messages.iter().all(|message| message.is_read) {
            assert!(
                thread.messages[0].body_text.is_some()
                    || thread.messages[0].sanitized_html.is_some(),
                "a keyword change keeps the stored body"
            );
            break;
        }
        if Instant::now() > deadline {
            bail!("the remote read state was not pushed within 30s");
        }
        thread::sleep(Duration::from_millis(250));
    }

    Ok(())
}

/// Polls the store, without syncing, until the subject appears in INBOX.
fn wait_for_subject(
    store: &LocalStore,
    account_id: i64,
    subject: &str,
    timeout_secs: u64,
) -> Result<i64> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    while Instant::now() < deadline {
        if let Ok(inbox_mailbox_id) = inbox_id(store, account_id) {
            let threads = store.list_threads(inbox_mailbox_id, 0..50)?;
            if let Some(thread) = threads.iter().find(|thread| thread.subject == subject) {
                return Ok(thread.id);
            }
        }
        thread::sleep(Duration::from_millis(250));
    }
    bail!("subject {subject:?} was not pushed into the store within {timeout_secs}s")
}

fn sync_checkpoint(store: &LocalStore, account_id: i64) -> Result<serde_json::Value> {
    let checkpoint = store
        .list_accounts()?
        .into_iter()
        .find(|account| account.id == account_id)
        .and_then(|account| account.sync_status.checkpoint)
        .context("the JMAP account should have a checkpoint")?;
    serde_json::from_str(&checkpoint).context("the JMAP checkpoint should be JSON")
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn syncs_html_only_mail_through_the_sanitizer() -> Result<()> {
    use zmail_core::MessageRenderMode;

    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;

    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;

    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    // An HTML-only newsletter with a remote tracking image (issue #130).
    // RFC 8621 lists its text/html part in textBody, so the adapter must
    // decide by part type rather than by list.
    submit_raw_harness_message(concat!(
        "From: News <news@phase2b.test>\r\n",
        "To: jmap@localhost\r\n",
        "Subject: Phase 2b JMAP HTML-only\r\n",
        "Message-ID: <jmap-html-only-probe@phase2b.test>\r\n",
        "MIME-Version: 1.0\r\n",
        "Content-Type: text/html; charset=utf-8\r\n",
        "\r\n",
        "<html><body><h1>Your new dashboard</h1><p>Faster exports</p>",
        "<img src=\"https://tracker.example.test/open.gif\">",
        "<table><tr><td>Plan</td><td>Price</td></tr>",
        "<tr><td>Starter</td><td>EUR 9</td></tr></table></body></html>\r\n",
    ))?;

    let thread_id =
        sync_until_subject(&sync_service, &store, account_id, "Phase 2b JMAP HTML-only")?;
    let view = store
        .thread_view(thread_id)?
        .context("the HTML-only thread should load")?;
    let message = &view.messages[0];
    assert_eq!(message.render_mode, MessageRenderMode::SanitizedHtml);
    assert!(
        message.body_text.is_none(),
        "HTML must never be stored as plain text and shown raw"
    );
    let sanitized_html = message
        .sanitized_html
        .as_deref()
        .context("the sanitized HTML should be stored")?;
    assert!(sanitized_html.contains("<img src=\"zmail-blocked:0\">"));
    assert!(!sanitized_html.contains("tracker.example.test"));
    assert!(!sanitized_html.contains("https://"));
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
    assert!(
        !message.rendered_body.contains('<'),
        "no markup reaches the reader: {:?}",
        message.rendered_body
    );

    Ok(())
}

/// Opening a JMAP message whose body the disk budget evicted downloads
/// the body from James again (#641), rather than showing the preview
/// until the background indexer reaches it.
#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn opening_a_jmap_message_whose_body_was_evicted_downloads_it_again() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    // Past the stored preview excerpt, so only the body holds it.
    let body = format!(
        "{} The last line names the shearwaterx.",
        "Filler sentence that keeps the preview busy. ".repeat(20)
    );
    submit_harness_message("Evicted JMAP body", &body)?;
    let thread_id = sync_until_subject(&sync_service, &store, account_id, "Evicted JMAP body")?;
    store.evict_account_blobs(account_id, 0)?;
    let evicted = store
        .thread_view(thread_id)?
        .context("the thread should load")?;
    ensure!(
        evicted.messages[0].body_text.is_none() && evicted.messages[0].sanitized_html.is_none(),
        "the body was evicted"
    );

    runtime
        .handle()
        .block_on(sync_service.hydrate_thread_body_and_wait(account_id, thread_id))?;
    let view = store
        .thread_view(thread_id)?
        .context("the thread should load")?;
    let message = &view.messages[0];
    assert!(
        message
            .body_text
            .as_deref()
            .is_some_and(|text| text.contains("shearwaterx")),
        "the body is back: {:?}",
        message.body_text
    );
    assert!(
        message.rendered_body.contains("shearwaterx"),
        "the reader shows it: {:?}",
        message.rendered_body
    );
    assert!(
        store
            .messages_missing_bodies(thread_id)?
            .context("the thread exists")?
            .is_empty(),
        "nothing is left to download"
    );
    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn server_search_finds_jmap_mail_the_local_index_lacks() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    // The word sits past the stored preview excerpt, so once the body is
    // gone only the server can still find it.
    let body = format!(
        "{} Only the end of the body names the storm petrelx.",
        "Filler sentence that keeps the preview busy. ".repeat(20)
    );
    submit_harness_message("Server search JMAP indexed", &body)?;
    sync_until_subject(
        &sync_service,
        &store,
        account_id,
        "Server search JMAP indexed",
    )?;
    // JMAP syncs bodies, so drop them the way a full disk budget does.
    store.evict_account_blobs(account_id, 0)?;
    assert!(store.search_threads(account_id, "petrelx", 10)?.is_empty());
    assert!(store.search_needs_server(account_id, "petrelx")?);

    // Email/query finds the body text; the hit is marked as a server hit.
    let hits = server_search_until_found(&runtime, &sync_service, &store, account_id, "petrelx")?;
    assert_eq!(hits[0].subject, "Server search JMAP indexed");
    assert!(hits[0].from_server);
    // Non-text clauses are honoured: the message is unread, not read.
    let read = runtime
        .handle()
        .block_on(sync_service.search_server_and_wait(account_id, "petrelx is:read"))?;
    assert_eq!(read.hits, 0);
    assert!(
        store
            .search_threads(account_id, "petrelx is:read", 10)?
            .is_empty()
    );

    // Mail delivered after the last sync: the server finds it and one sync
    // brings it into the store.
    submit_harness_message("Server search JMAP late", "A late fulmarx arrives.")?;
    let hits = server_search_until_found(&runtime, &sync_service, &store, account_id, "fulmarx")?;
    assert_eq!(hits[0].subject, "Server search JMAP late");
    Ok(())
}

/// A search in one folder asks James for that folder's mail only (one
/// filter condition with `inMailbox`), so the newest hits elsewhere in
/// the account cannot use up the hits it takes (#187).
#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn a_folder_scoped_server_search_asks_jmap_for_the_folders_mail() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    // The word sits past the stored preview excerpt, so once the bodies
    // are gone only the server can find it.
    let body = format!(
        "{} Only the end of the body names the sandpiperx.",
        "Filler sentence that keeps the preview busy. ".repeat(20)
    );
    submit_harness_message("Folder search JMAP kept", &body)?;
    submit_harness_message("Folder search JMAP archived", &body)?;
    sync_until_subject(&sync_service, &store, account_id, "Folder search JMAP kept")?;
    let archived = sync_until_subject(
        &sync_service,
        &store,
        account_id,
        "Folder search JMAP archived",
    )?;
    let mailbox = |name: &str| -> Result<i64> {
        store
            .list_mailboxes(account_id)?
            .into_iter()
            .find(|mailbox| mailbox.name.eq_ignore_ascii_case(name))
            .map(|mailbox| mailbox.id)
            .with_context(|| format!("the JMAP account has a mailbox named {name}"))
    };
    let (inbox, archive) = (mailbox("INBOX")?, mailbox("Archive")?);
    store.move_thread(archived, archive)?;
    sync_service.sync_account_and_wait(account_id)?;
    ensure!(
        store.list_pending_ops(account_id)?.is_empty(),
        "the move was written back"
    );
    store.evict_account_blobs(account_id, 0)?;

    let in_folder = |mailbox_id: i64| zmail_core::MailboxSelection::Mailbox {
        account_id,
        mailbox_id,
    };
    // James indexes new and moved mail asynchronously: search until the
    // folder's one message is the server's one hit.
    let deadline = Instant::now() + Duration::from_secs(30);
    for (mailbox_id, subject) in [
        (archive, "Folder search JMAP archived"),
        (inbox, "Folder search JMAP kept"),
    ] {
        let folder = in_folder(mailbox_id);
        loop {
            let report = runtime
                .handle()
                .block_on(sync_service.search_server_in_and_wait(
                    account_id,
                    Some(folder),
                    "sandpiperx",
                ))?;
            assert!(report.searched, "{subject}: {report:?}");
            let hits = store.search_threads_in(
                &zmail_core::SearchScope::Folder(folder),
                "sandpiperx",
                10,
            )?;
            if report.hits == 1 && hits.len() == 1 {
                assert_eq!(hits[0].subject, subject);
                assert!(hits[0].from_server);
                break;
            }
            // The other folder's message is never among the server's hits.
            assert!(report.hits <= 1, "{subject}: {report:?}");
            ensure!(
                Instant::now() < deadline,
                "the folder search did not find {subject:?} alone within 30s: {report:?}, {hits:?}"
            );
            thread::sleep(Duration::from_secs(1));
        }
    }
    // The whole account has both.
    let report = runtime
        .handle()
        .block_on(sync_service.search_server_and_wait(account_id, "sandpiperx"))?;
    assert_eq!(report.hits, 2, "{report:?}");
    // A query one filter condition cannot hold searches the account, and
    // James is never sent `inMailbox` inside an operator, which it refuses.
    let report = runtime
        .handle()
        .block_on(sync_service.search_server_in_and_wait(
            account_id,
            Some(in_folder(archive)),
            "sandpiperx -is:flagged",
        ))?;
    assert!(report.searched, "{report:?}");
    assert_eq!(report.hits, 2, "{report:?}");
    Ok(())
}

/// An `in:` server search asks James for the mail of the mailbox it
/// names, with `inMailbox` in one filter condition: James refuses
/// `inMailbox` inside an operator (`unsupportedFilter`), which `in:` used
/// to send (#594). A query one condition cannot hold searches the
/// account without `inMailbox`, and the store keeps the mailbox's hits.
#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn an_in_server_search_asks_jmap_for_the_mailboxs_mail() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    // The word sits past the stored preview excerpt, so once the bodies
    // are gone only the server can find it.
    let body = format!(
        "{} Only the end of the body names the kittiwakex.",
        "Filler sentence that keeps the preview busy. ".repeat(20)
    );
    submit_harness_message("In search JMAP kept", &body)?;
    submit_harness_message("In search JMAP archived", &body)?;
    sync_until_subject(&sync_service, &store, account_id, "In search JMAP kept")?;
    let archived =
        sync_until_subject(&sync_service, &store, account_id, "In search JMAP archived")?;
    let archive = store
        .list_mailboxes(account_id)?
        .into_iter()
        .find(|mailbox| mailbox.name.eq_ignore_ascii_case("Archive"))
        .map(|mailbox| mailbox.id)
        .context("the JMAP account has an Archive")?;
    store.move_thread(archived, archive)?;
    sync_service.sync_account_and_wait(account_id)?;
    ensure!(
        store.list_pending_ops(account_id)?.is_empty(),
        "the move was written back"
    );
    store.evict_account_blobs(account_id, 0)?;

    // James indexes new and moved mail asynchronously: search until the
    // mailbox's one message is the server's one hit.
    let deadline = Instant::now() + Duration::from_secs(30);
    for (query, subject) in [
        ("kittiwakex in:archive", "In search JMAP archived"),
        ("kittiwakex in:inbox", "In search JMAP kept"),
        ("kittiwakex in:inbox -in:archive", "In search JMAP kept"),
    ] {
        loop {
            let report = runtime
                .handle()
                .block_on(sync_service.search_server_and_wait(account_id, query))?;
            assert!(report.searched, "{query}: {report:?}");
            let hits = store.search_threads(account_id, query, 10)?;
            if report.hits == 1 && hits.len() == 1 {
                assert_eq!(hits[0].subject, subject, "{query}");
                assert!(hits[0].from_server, "{query}");
                break;
            }
            // The other mailbox's message is never among the server's hits.
            assert!(report.hits <= 1, "{query}: {report:?}");
            ensure!(
                Instant::now() < deadline,
                "the search {query:?} did not find {subject:?} alone within 30s: {report:?}, {hits:?}"
            );
            thread::sleep(Duration::from_secs(1));
        }
    }
    // Queries one filter condition cannot hold, or with only a negated
    // `in:`, search the account without an error; the store keeps the
    // mailbox's hits.
    for (query, subject) in [
        (
            "kittiwakex -is:flagged in:archive",
            "In search JMAP archived",
        ),
        ("kittiwakex -in:archive", "In search JMAP kept"),
    ] {
        let report = runtime
            .handle()
            .block_on(sync_service.search_server_and_wait(account_id, query))?;
        assert!(report.searched, "{query}: {report:?}");
        assert_eq!(report.hits, 2, "{query}: {report:?}");
        let hits = store.search_threads(account_id, query, 10)?;
        assert_eq!(hits.len(), 1, "{query}: {hits:?}");
        assert_eq!(hits[0].subject, subject, "{query}");
    }
    Ok(())
}

/// Runs the server search until the store lists a hit (James indexes new
/// mail asynchronously) and returns the hits.
fn server_search_until_found(
    runtime: &BackgroundRuntime,
    sync_service: &SyncService,
    store: &LocalStore,
    account_id: i64,
    query: &str,
) -> Result<Vec<zmail_core::SearchHit>> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let report = runtime
            .handle()
            .block_on(sync_service.search_server_and_wait(account_id, query))?;
        assert!(report.searched, "{query}: {report:?}");
        let hits = store.search_threads(account_id, query, 10)?;
        if !hits.is_empty() {
            return Ok(hits);
        }
        thread::sleep(Duration::from_secs(1));
    }
    bail!("the server search did not find {query:?} within 30s")
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn a_reply_from_zmail_threads_over_jmap() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    // A message to the account and the harness sender, itself a reply.
    let subject = "Threading over JMAP";
    Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(submit_outgoing_message(
            &SubmissionConfig {
                host: MAIL_HARNESS_HOST.to_owned(),
                port: MAIL_HARNESS_JMAP_SMTP_PORT,
                username: None,
                secret: None,
                auth: AuthKind::Password,
                security: SubmissionSecurity::Plain,
                hello_name: "localhost".to_owned(),
            },
            &OutgoingMessage {
                from_email: "external-sender@phase2b.test".to_owned(),
                from_name: Some("External Sender".to_owned()),
                to: vec![
                    MAIL_HARNESS_JMAP_ACCOUNT.to_owned(),
                    MAIL_HARNESS_SENDER.to_owned(),
                ],
                cc: Vec::new(),
                bcc: Vec::new(),
                reply_to: Vec::new(),
                subject: subject.to_owned(),
                text_body: "Launch on Monday?".to_owned(),
                attachments: Vec::new(),
                message_id: Some("launch-2@phase2b.test".to_owned()),
                in_reply_to: Some("launch-1@phase2b.test".to_owned()),
                references: vec!["launch-1@phase2b.test".to_owned()],
                reply_action: None,
            },
        ))?;
    let thread_id = sync_until_subject(&sync_service, &store, account_id, subject)?;
    let view = store
        .thread_view(thread_id)?
        .context("the thread should load")?;
    let original = &view.messages[0];
    assert_eq!(
        original.headers.message_id.as_deref(),
        Some("launch-2@phase2b.test")
    );

    // Reply to all, as both frontends start it: the harness sender, a
    // local James user, gets a copy. The identity has a reply-to.
    let identities = store.list_identities(account_id)?;
    store.update_identity(
        identities[0].id,
        &zmail_core::identity_sync::IdentityValues {
            name: identities[0].display_name.clone(),
            reply_to: "\"Desk, Phase 2b\" <desk@phase2b.test>, ops@phase2b.test".to_owned(),
            signature: identities[0].signature.clone(),
        },
    )?;
    let start = zmail_actions::reply::reply(
        &view.subject,
        &view.mailbox_name,
        original,
        &identities,
        true,
        "today",
    )?;
    assert!(
        start
            .to
            .iter()
            .chain(&start.cc)
            .any(|address| address.contains(MAIL_HARNESS_SENDER)),
        "the harness sender is on the reply: {start:?}"
    );
    let draft_id = store.create_draft(&NewDraft {
        account_id,
        identity_id: identities[0].id,
        to: start.to,
        cc: start.cc,
        bcc: Vec::new(),
        subject: start.subject.clone(),
        body: format!("Monday it is.{}", start.body),
        threading: start.threading,
    })?;
    sync_service.queue_draft_and_send(draft_id)?;
    wait_until_sent(&store, &sync_service, account_id)?;
    let sent_id = store
        .draft_detail(draft_id)?
        .context("the draft should still exist")?
        .message_id
        .context("the sent draft should keep its Message-ID")?;

    // James delivers the submission through its mail queue, after
    // EmailSubmission/set has answered: wait for the copy to reach the
    // harness sender's mailbox before Zmail syncs it.
    let james = James::connect(MAIL_HARNESS_SENDER, MAIL_HARNESS_SENDER_PASSWORD)?;
    let delivered_after = Instant::now();
    let reply_on_server = james.wait_for_email(&format!("the reply <{sent_id}>"), |email| {
        has_message_id(email, &sent_id)
    })?;
    let original_on_server = james
        .wait_for_email("the original <launch-2@phase2b.test>", |email| {
            has_message_id(email, "launch-2@phase2b.test")
        })?;
    eprintln!(
        "James delivered the reply {:?} after it was sent; the reply {reply_on_server}, \
         the original {original_on_server}",
        delivered_after.elapsed()
    );

    // The delivered copy, read from the harness sender's account over JMAP.
    let (sender_store, sender_account, sender_sync) = harness_sender_account(&runtime)?;
    let delivered = sync_until(
        &sender_sync,
        &sender_store,
        sender_account,
        &format!("the reply <{sent_id}>"),
        |store| {
            for thread in store.list_threads(inbox_id(store, sender_account)?, 0..50)? {
                let view = store.thread_view(thread.id)?;
                if let Some(view) = view.filter(|view| {
                    view.messages.iter().any(|message| {
                        message.headers.message_id.as_deref() == Some(sent_id.as_str())
                    })
                }) {
                    return Ok(Some(view));
                }
            }
            Ok(None)
        },
    )?;
    let reply = delivered
        .messages
        .iter()
        .find(|message| message.headers.message_id.as_deref() == Some(sent_id.as_str()))
        .context("the reply is in the thread")?;
    assert_eq!(reply.subject, start.subject);
    // James parsed the imported message's Reply-To into its addresses.
    assert_eq!(
        reply.reply_to.as_deref(),
        Some("Desk, Phase 2b <desk@phase2b.test>, ops@phase2b.test"),
        "Reply-To is the identity's"
    );
    let headers = &reply.headers;
    assert_eq!(
        headers.in_reply_to,
        ["launch-2@phase2b.test"],
        "In-Reply-To names the message answered: {headers:?}"
    );
    assert_eq!(
        headers.references,
        ["launch-1@phase2b.test", "launch-2@phase2b.test"],
        "References extends the conversation: {headers:?}"
    );
    assert_eq!(headers.message_id.as_deref(), Some(sent_id.as_str()));
    // One conversation on James and in Zmail, named after its newest
    // message, the reply, even when both arrived in the same second.
    assert_eq!(
        reply_on_server["threadId"], original_on_server["threadId"],
        "James threads the reply with the original"
    );
    let in_thread = delivered
        .messages
        .iter()
        .map(|message| {
            (
                message.subject.as_str(),
                message.headers.message_id.as_deref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        in_thread,
        [
            ("Threading over JMAP", Some("launch-2@phase2b.test")),
            (start.subject.as_str(), Some(sent_id.as_str())),
        ],
        "the reply follows the original in one thread"
    );
    assert_eq!(
        delivered.subject, start.subject,
        "the reply names the thread"
    );
    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn a_forward_over_jmap_arrives_with_the_attachment() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    let subject = "Forwarding over JMAP";
    // No line break: a text part's line breaks travel as CRLF (RFC 2046),
    // which is not what this checks.
    let bytes = b"minutes of the meeting".to_vec();
    submit_harness_attachment_message(subject, "Minutes attached.", "minutes.txt", bytes.clone())?;
    let thread_id = sync_until_subject(&sync_service, &store, account_id, subject)?;
    let view = store
        .thread_view(thread_id)?
        .context("the thread should load")?;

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

    let (sender_store, sender_account, sender_sync) = harness_sender_account(&runtime)?;
    let delivered =
        sync_until_subject(&sender_sync, &sender_store, sender_account, &start.subject)?;
    let delivered = sender_store
        .thread_view(delivered)?
        .context("the forward should load")?;
    let message = delivered
        .messages
        .iter()
        .find(|message| message.subject == start.subject)
        .context("the forward is in the thread")?;
    assert_eq!(message.attachments.len(), 1, "{:?}", message.attachments);
    assert_eq!(message.attachments[0].filename, "minutes.txt");
    assert_eq!(
        sender_store
            .attachment_blob(message.attachments[0].id)?
            .read()?,
        bytes,
        "the attachment arrives byte for byte"
    );
    Ok(())
}

/// Apache James returns at most five emails with their bodies per
/// `Email/get` (its `email.get.full.max.size`) and does not advertise it,
/// so a sync asking for more is refused with `requestTooLarge` (#389).
/// More than that many emails arrive through the full sync, and through
/// `Email/changes` after it.
#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn syncs_more_emails_than_james_returns_in_one_get() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    let james = James::connect(MAIL_HARNESS_JMAP_ACCOUNT, MAIL_HARNESS_JMAP_PASSWORD)?;

    let full_sync = deliver_numbered(&james, "Get limit full sync", 12)?;
    // James's side: one Email/get of every email with its body is too large.
    let ids = james
        .emails()?
        .iter()
        .map(|email| email["id"].clone())
        .collect::<Vec<_>>();
    let refused = james
        .call(
            "Email/get",
            serde_json::json!({
                "ids": ids,
                "properties": ["id", "bodyValues", "textBody", "htmlBody"],
                "fetchAllBodyValues": true,
            }),
        )
        .expect_err("James should refuse a full Email/get of 12 emails");
    println!("James's answer to a full Email/get of 12 emails: {refused:#}");
    assert!(
        refused.to_string().contains("requestTooLarge"),
        "James refuses it as too large: {refused:#}"
    );

    sync_until(
        &sync_service,
        &store,
        account_id,
        "every email of the full sync",
        |store| inbox_holds(store, account_id, &full_sync),
    )?;
    assert!(
        !sync_checkpoint(&store, account_id)?["email_query_state"].is_null(),
        "the first sync of the account is a full sync"
    );

    let changes = deliver_numbered(&james, "Get limit email changes", 7)?;
    sync_until(
        &sync_service,
        &store,
        account_id,
        "every email of Email/changes",
        |store| inbox_holds(store, account_id, &changes),
    )?;
    assert!(
        sync_checkpoint(&store, account_id)?["email_query_state"].is_null(),
        "the second sync applies Email/changes"
    );
    assert!(
        inbox_holds(&store, account_id, &full_sync)?.is_some(),
        "the full sync's emails stay"
    );
    Ok(())
}

/// Sends `count` messages with numbered subjects starting with `prefix`
/// and waits until James has delivered each; returns the subjects.
fn deliver_numbered(james: &James, prefix: &str, count: usize) -> Result<Vec<String>> {
    let subjects = (1..=count)
        .map(|number| format!("{prefix} {number:02}"))
        .collect::<Vec<_>>();
    for subject in &subjects {
        submit_harness_message(subject, "One of more emails than one Email/get returns.")?;
    }
    for subject in &subjects {
        james.wait_for_email(&format!("a message with subject {subject:?}"), |email| {
            email["subject"] == subject.as_str()
        })?;
    }
    Ok(subjects)
}

/// `Some` once the store's INBOX has a thread for every subject.
fn inbox_holds(store: &LocalStore, account_id: i64, subjects: &[String]) -> Result<Option<()>> {
    let Ok(inbox) = inbox_id(store, account_id) else {
        return Ok(None);
    };
    let threads = store.list_threads(inbox, 0..100)?;
    Ok(subjects
        .iter()
        .all(|subject| threads.iter().any(|thread| &thread.subject == subject))
        .then_some(()))
}

/// The harness sender's JMAP account, in a store of its own.
fn harness_sender_account(
    runtime: &BackgroundRuntime,
) -> Result<(Arc<LocalStore>, i64, SyncService)> {
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&NewAccount {
        username: MAIL_HARNESS_SENDER.to_owned(),
        identities: vec![NewIdentity {
            display_name: "Harness Sender".to_owned(),
            email_address: MAIL_HARNESS_SENDER.to_owned(),
            signature: String::new(),
            is_primary: true,
        }],
        ..jmap_account()
    })?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_SENDER_PASSWORD)?;
    let sync = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    Ok((store, account_id, sync))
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

fn submit_harness_message(subject: &str, body: &str) -> Result<()> {
    let smtp_runtime = Builder::new_current_thread().enable_all().build()?;
    smtp_runtime.block_on(async {
        submit_text_message(
            &SubmissionConfig {
                host: MAIL_HARNESS_HOST.to_owned(),
                port: MAIL_HARNESS_JMAP_SMTP_PORT,
                username: None,
                secret: None,
                auth: AuthKind::Password,
                security: SubmissionSecurity::Plain,
                hello_name: "localhost".to_owned(),
            },
            &SubmittedMessage {
                envelope_from: "external-sender@phase2b.test".to_owned(),
                from_name: Some("External Sender".to_owned()),
                recipients: vec![MAIL_HARNESS_JMAP_ACCOUNT.to_owned()],
                subject: subject.to_owned(),
                text_body: body.to_owned(),
            },
        )
        .await
    })
}

/// Submits a prebuilt RFC 5322 message over plain SMTP.
///
/// `zmail-smtp` only renders text/plain mail, so HTML-only fixtures are
/// sent through a minimal SMTP dialogue instead. Lines in `message` must
/// already end in CRLF and must not start with a dot.
fn submit_raw_harness_message(message: &str) -> Result<()> {
    let stream = TcpStream::connect((MAIL_HARNESS_HOST, MAIL_HARNESS_JMAP_SMTP_PORT))
        .context("the JMAP harness SMTP port should accept connections")?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    expect_smtp_reply(&mut reader, "220")?;
    for (command, code) in [
        ("EHLO localhost".to_owned(), "250"),
        ("MAIL FROM:<news@phase2b.test>".to_owned(), "250"),
        (format!("RCPT TO:<{MAIL_HARNESS_JMAP_ACCOUNT}>"), "250"),
        ("DATA".to_owned(), "354"),
    ] {
        write!(writer, "{command}\r\n")?;
        expect_smtp_reply(&mut reader, code)?;
    }
    writer.write_all(message.as_bytes())?;
    writer.write_all(b".\r\n")?;
    expect_smtp_reply(&mut reader, "250")?;
    writer.write_all(b"QUIT\r\n")?;
    Ok(())
}

/// Reads one (possibly multi-line) SMTP reply and checks its status code.
fn expect_smtp_reply(reader: &mut impl BufRead, code: &str) -> Result<()> {
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            bail!("the SMTP server closed the connection while {code} was expected");
        }
        if !line.starts_with(code) {
            bail!("expected SMTP {code}, got {:?}", line.trim_end());
        }
        // "250-" continues a multi-line reply; "250 " ends it.
        if line.as_bytes().get(3) != Some(&b'-') {
            return Ok(());
        }
    }
}

/// How long James may take to deliver a message into a mailbox. Delivery
/// goes through its mail queue, after the SMTP or `EmailSubmission` call
/// that hands the message over has returned.
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(60);
/// How long Zmail's syncs may take to show a message James has delivered.
const ZMAIL_SYNC_TIMEOUT: Duration = Duration::from_secs(30);

/// Waits until James has delivered a message with `subject` to the
/// account, then syncs until the subject names a thread in the INBOX.
fn sync_until_subject(
    sync_service: &SyncService,
    store: &LocalStore,
    account_id: i64,
    subject: &str,
) -> Result<i64> {
    James::for_account(store, account_id)?
        .wait_for_email(&format!("a message with subject {subject:?}"), |email| {
            email["subject"] == subject
        })?;
    sync_until(
        sync_service,
        store,
        account_id,
        &format!("a thread with subject {subject:?}"),
        |store| {
            let threads = store.list_threads(inbox_id(store, account_id)?, 0..50)?;
            Ok(threads
                .iter()
                .find(|thread| thread.subject == subject)
                .map(|thread| thread.id))
        },
    )
}

/// Syncs the account until `find` finds `what` in the store. Callers wait
/// for James to deliver first, so a timeout here is Zmail's: it names what
/// the store holds instead.
fn sync_until<T>(
    sync_service: &SyncService,
    store: &LocalStore,
    account_id: i64,
    what: &str,
    mut find: impl FnMut(&LocalStore) -> Result<Option<T>>,
) -> Result<T> {
    let started = Instant::now();
    let mut syncs = 0;
    loop {
        sync_service.sync_account_and_wait(account_id)?;
        syncs += 1;
        if let Some(found) = find(store)? {
            return Ok(found);
        }
        if started.elapsed() > ZMAIL_SYNC_TIMEOUT {
            bail!(
                "James had delivered it, but Zmail did not show {what} after {syncs} syncs \
                 over {:?}; the store's INBOX holds {}; its checkpoint is {:?}",
                started.elapsed(),
                stored_inbox(store, account_id),
                sync_checkpoint(store, account_id).ok()
            );
        }
        thread::sleep(Duration::from_millis(500));
    }
}

/// The INBOX threads in the store and their messages, for a failure.
fn stored_inbox(store: &LocalStore, account_id: i64) -> String {
    let describe = || -> Result<Vec<String>> {
        let mut threads = Vec::new();
        for thread in store.list_threads(inbox_id(store, account_id)?, 0..50)? {
            let messages = store
                .thread_view(thread.id)?
                .map(|view| {
                    view.messages
                        .iter()
                        .map(|message| {
                            format!("{:?} {:?}", message.subject, message.headers.message_id)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            threads.push(format!("{:?}: {messages:?}", thread.subject));
        }
        Ok(threads)
    };
    match describe() {
        Ok(threads) => format!("{threads:?}"),
        Err(error) => format!("nothing readable ({error:#})"),
    }
}

/// One user's account on the harness's James, read over plain JMAP rather
/// than through Zmail, so a test can wait for the server's side of an
/// event and a failure can say which side did not happen.
struct James {
    client: reqwest::blocking::Client,
    user: &'static str,
    password: &'static str,
    api_url: String,
    upload_url: String,
    account_id: String,
}

impl James {
    fn connect(user: &'static str, password: &'static str) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()?;
        let session: serde_json::Value = client
            .get(format!("{MAIL_HARNESS_JMAP_ENDPOINT}/.well-known/jmap"))
            .basic_auth(user, Some(password))
            .send()?
            .error_for_status()?
            .json()?;
        let api_url = session["apiUrl"]
            .as_str()
            .context("the session names its API URL")?
            .to_owned();
        let account_id = session["primaryAccounts"]["urn:ietf:params:jmap:mail"]
            .as_str()
            .context("the session names the mail account")?
            .to_owned();
        let upload_url = session["uploadUrl"]
            .as_str()
            .context("the session names its upload URL")?
            .replace("{accountId}", &account_id);
        Ok(Self {
            client,
            user,
            password,
            api_url,
            upload_url,
            account_id,
        })
    }

    /// The James account a harness account in the store signs in to.
    fn for_account(store: &LocalStore, account_id: i64) -> Result<Self> {
        let target = store
            .sync_target(account_id)?
            .context("the JMAP account should have a sync target")?;
        match target.username.as_str() {
            MAIL_HARNESS_JMAP_ACCOUNT => {
                Self::connect(MAIL_HARNESS_JMAP_ACCOUNT, MAIL_HARNESS_JMAP_PASSWORD)
            }
            MAIL_HARNESS_SENDER => Self::connect(MAIL_HARNESS_SENDER, MAIL_HARNESS_SENDER_PASSWORD),
            other => bail!("{other} is not a harness JMAP account"),
        }
    }

    /// One method call, with the account filled in; returns its answer
    /// (`[name, arguments, call id]`), failing on a method error.
    fn call(&self, method: &str, mut arguments: serde_json::Value) -> Result<serde_json::Value> {
        arguments["accountId"] = serde_json::json!(self.account_id);
        let answer: serde_json::Value = self
            .client
            .post(&self.api_url)
            .basic_auth(self.user, Some(self.password))
            .json(&serde_json::json!({
                // James offers all of these; a call outside its
                // capability's `using` is refused as an unknown method.
                "using": [
                    "urn:ietf:params:jmap:core",
                    "urn:ietf:params:jmap:mail",
                    "urn:ietf:params:jmap:submission",
                    "urn:ietf:params:jmap:vacationresponse",
                ],
                "methodCalls": [[method, arguments, "c1"]],
            }))
            .send()?
            .error_for_status()?
            .json()?;
        let response = answer["methodResponses"][0].clone();
        if response[0] == "error" {
            bail!("James answered {method} with {response}");
        }
        Ok(response)
    }

    /// Every email in the account, oldest first, with the properties the
    /// waits match on and a failure prints.
    fn emails(&self) -> Result<Vec<serde_json::Value>> {
        let query = self.call(
            "Email/query",
            serde_json::json!({"sort": [{"property": "receivedAt"}]}),
        )?;
        let got = self.call(
            "Email/get",
            serde_json::json!({
                "ids": query[1]["ids"],
                "properties": ["id", "threadId", "mailboxIds", "subject", "messageId", "receivedAt",
                               "keywords"],
            }),
        )?;
        got[1]["list"]
            .as_array()
            .cloned()
            .with_context(|| format!("James lists the emails: {got}"))
    }

    /// Imports `raw` into the account's Sent mailbox with `keywords`, as
    /// Zmail's JMAP send does first, and returns the email's id.
    fn import_into_sent(&self, raw: Vec<u8>, keywords: serde_json::Value) -> Result<String> {
        let uploaded: serde_json::Value = self
            .client
            .post(&self.upload_url)
            .basic_auth(self.user, Some(self.password))
            .header("Content-Type", "message/rfc822")
            .body(raw)
            .send()?
            .error_for_status()?
            .json()?;
        let mailboxes = self.call("Mailbox/get", serde_json::json!({"ids": null}))?;
        let sent = mailboxes[1]["list"]
            .as_array()
            .and_then(|list| list.iter().find(|mailbox| mailbox["role"] == "sent"))
            .and_then(|mailbox| mailbox["id"].as_str())
            .with_context(|| format!("James has a Sent mailbox: {mailboxes}"))?
            .to_owned();
        let imported = self.call(
            "Email/import",
            serde_json::json!({"emails": {"copy": {
                "blobId": uploaded["blobId"],
                "mailboxIds": {sent: true},
                "keywords": keywords,
            }}}),
        )?;
        imported[1]["created"]["copy"]["id"]
            .as_str()
            .map(str::to_owned)
            .with_context(|| format!("James imported the copy: {imported}"))
    }

    /// The account's emails with `message_id`, once James has had time to
    /// deliver any second copy: it delivers through its mail queue, after
    /// the submission has answered.
    fn settled_copies(&self, message_id: &str) -> Result<Vec<serde_json::Value>> {
        thread::sleep(Duration::from_secs(5));
        Ok(self
            .emails()?
            .into_iter()
            .filter(|email| has_message_id(email, message_id))
            .collect())
    }

    /// Waits until James lists an email `matches` accepts in the account,
    /// and returns it.
    fn wait_for_email(
        &self,
        what: &str,
        matches: impl Fn(&serde_json::Value) -> bool,
    ) -> Result<serde_json::Value> {
        let started = Instant::now();
        loop {
            let emails = self.emails()?;
            if let Some(email) = emails.iter().find(|email| matches(email)) {
                return Ok(email.clone());
            }
            if started.elapsed() > DELIVERY_TIMEOUT {
                bail!(
                    "James had not delivered {what} to {} within {:?}; the account holds {}",
                    self.user,
                    started.elapsed(),
                    serde_json::Value::Array(emails)
                );
            }
            thread::sleep(Duration::from_millis(250));
        }
    }
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn interrupted_jmap_sends_are_settled_from_the_copys_keywords() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    // The process that holds the sync lock, as the desktop app does.
    let sync_service =
        SyncService::for_command(runtime.handle().clone(), store.clone(), secrets.clone())?;
    ensure!(sync_service.runs_sync());
    // Nothing counts as interrupted while each case is set up.
    sync_service.set_interrupted_send_after(Duration::from_secs(3600));
    let identity_id = store.list_identities(account_id)?[0].id;
    let account_side = James::connect(MAIL_HARNESS_JMAP_ACCOUNT, MAIL_HARNESS_JMAP_PASSWORD)?;
    let recipient = James::connect(MAIL_HARNESS_SENDER, MAIL_HARNESS_SENDER_PASSWORD)?;

    // A message to a James user, claimed for sending as a pass claims it;
    // the process then stops without recording anything.
    let claim = |subject: &str| -> Result<(zmail_core::PendingOutboxJob, String)> {
        let draft_id = store.create_draft(&NewDraft {
            account_id,
            identity_id,
            to: vec![MAIL_HARNESS_SENDER.to_owned()],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: subject.to_owned(),
            body: format!("{subject}, delivered once."),
            threading: Default::default(),
        })?;
        store.queue_draft(draft_id)?;
        let job = store
            .claim_due_outbox_job(Some(account_id))?
            .context("the job is due")?;
        let message_id = job.message.message_id.clone().context("a Message-ID")?;
        Ok((job, message_id))
    };
    // Zmail starts again: the holder settles what was interrupted.
    let settle = |job_id: i64| -> Result<zmail_core::OutboxJobSummary> {
        sync_service.set_interrupted_send_after(Duration::ZERO);
        sync_service.process_outbox_and_wait(Some(account_id))?;
        sync_service.set_interrupted_send_after(Duration::from_secs(3600));
        store
            .list_outbox_jobs(Some(account_id))?
            .into_iter()
            .find(|job| job.id == job_id)
            .context("the job is kept")
    };
    // The account's copies of the message in Sent: how many, and whether
    // each says it was submitted.
    let sent_copies = |message_id: &str| -> Result<Vec<bool>> {
        Ok(account_side
            .settled_copies(message_id)?
            .iter()
            .map(|email| {
                email["keywords"].as_object().is_some_and(|keywords| {
                    keywords
                        .keys()
                        .any(|keyword| keyword.eq_ignore_ascii_case("$submitted"))
                })
            })
            .collect())
    };

    // 1. It had submitted the message when it stopped: the job is Sent,
    // and the recipient has one copy.
    let (job, message_id) = claim("JMAP stopped after submitting")?;
    Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(zmail_jmap::submit_outgoing_message(
            MAIL_HARNESS_JMAP_ENDPOINT,
            MAIL_HARNESS_JMAP_ACCOUNT,
            MAIL_HARNESS_JMAP_PASSWORD,
            AuthKind::Password,
            MAIL_HARNESS_JMAP_ACCOUNT,
            &job.message,
        ))?;
    recipient.wait_for_email("the first submission", |email| {
        has_message_id(email, &message_id)
    })?;
    let after = settle(job.job_id)?;
    ensure!(
        after.state == OutboxJobState::Sent && after.attempt_count == 1,
        "{after:?}"
    );
    let delivered = recipient.settled_copies(&message_id)?;
    ensure!(delivered.len() == 1, "delivered {delivered:?}");
    ensure!(sent_copies(&message_id)? == [true]);

    // 2. It had imported the copy and stopped before submitting it: that
    // copy is submitted, once.
    let (job, message_id) = claim("JMAP stopped before submitting")?;
    account_side.import_into_sent(
        zmail_smtp::render_rfc822_message(&job.message)?,
        serde_json::json!({"$submitpending": true}),
    )?;
    let after = settle(job.job_id)?;
    ensure!(after.state == OutboxJobState::Sent, "{after:?}");
    recipient.wait_for_email("the resumed submission", |email| {
        has_message_id(email, &message_id)
    })?;
    let delivered = recipient.settled_copies(&message_id)?;
    ensure!(delivered.len() == 1, "delivered {delivered:?}");
    ensure!(
        sent_copies(&message_id)? == [true],
        "one copy in Sent, now marked submitted"
    );

    // 3. It stopped before importing: no trace, so it goes back in the
    // queue and is sent once.
    let (job, message_id) = claim("JMAP stopped before importing")?;
    let after = settle(job.job_id)?;
    ensure!(
        after.state == OutboxJobState::Sent && after.attempt_count == 2,
        "{after:?}"
    );
    recipient.wait_for_email("the requeued send", |email| {
        has_message_id(email, &message_id)
    })?;
    let delivered = recipient.settled_copies(&message_id)?;
    ensure!(delivered.len() == 1, "delivered {delivered:?}");
    ensure!(sent_copies(&message_id)? == [true]);

    // 4. A copy without Zmail's marks (an older Zmail imported it) cannot
    // say whether it went: the job fails asking the user to check Sent,
    // and nothing is sent.
    let (job, message_id) = claim("JMAP copy without marks")?;
    account_side.import_into_sent(
        zmail_smtp::render_rfc822_message(&job.message)?,
        serde_json::json!({}),
    )?;
    let after = settle(job.job_id)?;
    ensure!(after.state == OutboxJobState::Failed, "{after:?}");
    ensure!(
        after.last_error_message.as_deref() == Some(zmail_core::INTERRUPTED_SEND_MESSAGE),
        "{after:?}"
    );
    let delivered = recipient.settled_copies(&message_id)?;
    ensure!(delivered.is_empty(), "delivered {delivered:?}");
    Ok(())
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn a_refused_jmap_send_leaves_nothing_in_sent_and_its_retry_sends_once() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service =
        SyncService::for_command(runtime.handle().clone(), store.clone(), secrets.clone())?;
    ensure!(sync_service.runs_sync());
    sync_service.sync_account_and_wait(account_id)?;
    let identity_id = store.list_identities(account_id)?[0].id;
    let account_side = James::connect(MAIL_HARNESS_JMAP_ACCOUNT, MAIL_HARNESS_JMAP_PASSWORD)?;
    let recipient = James::connect(MAIL_HARNESS_SENDER, MAIL_HARNESS_SENDER_PASSWORD)?;
    let subject = format!(
        "JMAP refused send {}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis()
    );
    // The account's emails and the recipient's with the subject, once
    // James has had time to deliver anything the submission queued.
    let copies = |james: &James| -> Result<Vec<serde_json::Value>> {
        thread::sleep(Duration::from_secs(5));
        Ok(james
            .emails()?
            .into_iter()
            .filter(|email| email["subject"] == subject.as_str())
            .collect())
    };
    // The threads with the subject in the store's Sent mailbox.
    let stored_sent = || -> Result<usize> {
        let sent = store
            .list_mailboxes(account_id)?
            .into_iter()
            .find(|mailbox| mailbox.role == Some(zmail_core::MailboxRole::Sent))
            .context("the store has the account's Sent mailbox")?;
        Ok(store
            .list_threads(sent.id, 0..200)?
            .iter()
            .filter(|thread| thread.subject == subject)
            .count())
    };
    let body = "Sent once, after the typo is fixed.";

    // James refuses an envelope recipient it cannot parse: its local part
    // ends with a dot. The other recipient is real, so a submission that
    // went through would reach them.
    let draft_id = store.create_draft(&NewDraft {
        account_id,
        identity_id,
        to: vec![
            MAIL_HARNESS_SENDER.to_owned(),
            "nobody.@localhost".to_owned(),
        ],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: subject.clone(),
        body: body.to_owned(),
        threading: Default::default(),
    })?;
    let job_id = store.queue_draft(draft_id)?;
    sync_service.process_outbox_and_wait(Some(account_id))?;
    let job = store
        .list_outbox_jobs(Some(account_id))?
        .into_iter()
        .find(|job| job.id == job_id)
        .context("the job is kept")?;
    println!("refused send: {job:?}");
    ensure!(
        job.state == OutboxJobState::Failed && job.attempt_count == 1,
        "a refusal fails the job at once: {job:?}"
    );
    let reason = job.last_error_message.clone().unwrap_or_default();
    ensure!(
        reason.starts_with("the JMAP server refused the submission: ")
            && reason.contains("nobody.@localhost"),
        "the job says why, in James's words: {reason:?}"
    );
    let left = copies(&account_side)?;
    ensure!(left.is_empty(), "Sent keeps no unsent copy: {left:?}");
    let delivered = copies(&recipient)?;
    ensure!(delivered.is_empty(), "nothing was delivered: {delivered:?}");
    ensure!(
        store.list_pending_ops(account_id)?.is_empty(),
        "the copy went with the refusal, so nothing is left to remove"
    );
    sync_service.sync_account_and_wait(account_id)?;
    ensure!(stored_sent()? == 0, "Zmail's Sent shows nothing either");

    // The user fixes the recipient and retries: one delivery, one copy.
    store.update_draft(
        draft_id,
        &zmail_core::DraftUpdate {
            identity_id,
            to: vec![MAIL_HARNESS_SENDER.to_owned()],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: subject.clone(),
            body: body.to_owned(),
        },
    )?;
    store.retry_outbox_job(job_id)?;
    sync_service.process_outbox_and_wait(Some(account_id))?;
    let job = store
        .list_outbox_jobs(Some(account_id))?
        .into_iter()
        .find(|job| job.id == job_id)
        .context("the job is kept")?;
    ensure!(
        job.state == OutboxJobState::Sent && job.attempt_count == 2,
        "{job:?}"
    );
    recipient.wait_for_email("the retried send", |email| {
        email["subject"] == subject.as_str()
    })?;
    let delivered = copies(&recipient)?;
    ensure!(delivered.len() == 1, "delivered once: {delivered:?}");
    let sent = copies(&account_side)?;
    ensure!(
        sent.len() == 1
            && sent[0]["keywords"]
                .as_object()
                .is_some_and(|keywords| keywords.contains_key("$submitted")),
        "one copy in Sent, marked submitted: {sent:?}"
    );
    sync_until(
        &sync_service,
        &store,
        account_id,
        "the sent copy in Sent",
        |_| Ok((stored_sent()? == 1).then_some(())),
    )?;
    Ok(())
}

/// Whether a James email (see [`James::emails`]) has `message_id`.
fn has_message_id(email: &serde_json::Value, message_id: &str) -> bool {
    email["messageId"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == message_id))
}

/// One JMAP method call against the harness's James as the JMAP account;
/// returns the method's answer (`[name, arguments, call id]`).
fn jmap_call(method: &str, arguments: serde_json::Value) -> Result<serde_json::Value> {
    James::connect(MAIL_HARNESS_JMAP_ACCOUNT, MAIL_HARNESS_JMAP_PASSWORD)?.call(method, arguments)
}

/// The identity with `email` in the store, and how it stands.
fn synced_identity(
    store: &LocalStore,
    account_id: i64,
    email: &str,
) -> Result<zmail_core::identity_sync::SyncedIdentity> {
    store
        .list_synced_identities(account_id)?
        .into_iter()
        .find(|identity| identity.identity.email_address == email)
        .with_context(|| format!("the store has no identity for {email}"))
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn jmap_identities_import_keep_local_edits_and_push_back() -> Result<()> {
    use zmail_core::identity_sync::{IdentitySyncStatus, IdentityValues};

    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    // An alias the account may send from, and a server identity for it,
    // made on the server as another client would.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis();
    let alias = format!("identity-{stamp}@localhost");
    add_james_alias(&alias)?;
    let created = jmap_call(
        "Identity/set",
        serde_json::json!({"create": {"n1": {
            "email": alias, "name": "Help desk", "textSignature": "-- Help desk"
        }}}),
    )?;
    let server_id = created[1]["created"]["n1"]["id"]
        .as_str()
        .with_context(|| format!("James creates the identity: {created}"))?
        .to_owned();

    // The sync imports it.
    sync_service.sync_account_and_wait(account_id)?;
    let imported = synced_identity(&store, account_id, &alias)?;
    assert_eq!(imported.local.name, "Help desk");
    assert_eq!(imported.local.signature, "-- Help desk");
    assert_eq!(imported.status, IdentitySyncStatus::InSync);
    eprintln!(
        "the server-set identity of {MAIL_HARNESS_JMAP_ACCOUNT}: {:?}",
        synced_identity(&store, account_id, MAIL_HARNESS_JMAP_ACCOUNT)?.status
    );

    // A local edit survives the next sync, marked as differing.
    let edited = IdentityValues {
        name: "Support".to_owned(),
        reply_to: "Tickets <tickets@localhost>".to_owned(),
        signature: "-- Support, from Zmail".to_owned(),
    };
    store.update_identity(imported.identity.id, &edited)?;
    sync_service.sync_account_and_wait(account_id)?;
    let kept = synced_identity(&store, account_id, &alias)?;
    assert_eq!(kept.local, edited, "the sync keeps the local edit");
    assert_eq!(kept.status, IdentitySyncStatus::ChangedHere);

    // "Update the server", then read it back from James and sync again.
    runtime
        .handle()
        .block_on(sync_service.push_identity_and_wait(imported.identity.id))?;
    assert_eq!(
        synced_identity(&store, account_id, &alias)?.status,
        IdentitySyncStatus::InSync
    );
    let listed = jmap_call("Identity/get", serde_json::json!({"ids": [server_id]}))?;
    let on_server = &listed[1]["list"][0];
    assert_eq!(on_server["name"], "Support", "{listed}");
    assert_eq!(
        on_server["textSignature"], "-- Support, from Zmail",
        "{listed}"
    );
    assert_eq!(
        on_server["replyTo"][0]["email"], "tickets@localhost",
        "{listed}"
    );
    sync_service.sync_account_and_wait(account_id)?;
    let after = synced_identity(&store, account_id, &alias)?;
    assert_eq!(after.local, edited);
    assert_eq!(after.status, IdentitySyncStatus::InSync);

    // Deleted on the server. James then lists the identity it derives
    // from the alias (another id, no name): Zmail relinks to it by address
    // and keeps the local values, differing. A server with nothing else
    // for the address leaves it marked as gone, to create again.
    let destroyed = jmap_call("Identity/set", serde_json::json!({"destroy": [server_id]}))?;
    ensure_destroyed(&destroyed, &server_id)?;
    sync_service.sync_account_and_wait(account_id)?;
    let after_destroy = synced_identity(&store, account_id, &alias)?;
    let link = store
        .identity_link(imported.identity.id)?
        .context("the identity is kept")?;
    assert_eq!(after_destroy.local, edited, "the local values survive");
    if after_destroy.status == IdentitySyncStatus::NotOnServer {
        eprintln!("the server lists nothing else for {alias}: creating it again");
        runtime
            .handle()
            .block_on(sync_service.recreate_identity_and_wait(imported.identity.id))?;
        sync_service.sync_account_and_wait(account_id)?;
        let recreated = synced_identity(&store, account_id, &alias)?;
        assert_eq!(recreated.status, IdentitySyncStatus::InSync);
        assert_eq!(recreated.local, edited);
    } else {
        let listed = jmap_call("Identity/get", serde_json::json!({}))?;
        eprintln!(
            "relinked {alias} to {:?} ({:?}); the server lists {listed}",
            link.server_id, after_destroy.status
        );
        assert_ne!(link.server_id.as_deref(), Some(server_id.as_str()));
        assert!(
            listed[1]["list"]
                .as_array()
                .is_some_and(|list| list.iter().any(|identity| identity["id"].as_str()
                    == link.server_id.as_deref()
                    && identity["email"] == alias.as_str())),
            "relinked to a server identity for {alias}: {listed}"
        );
    }
    Ok(())
}

/// Switches James's automatic reply off again when a test ends, however it
/// ends, so it never answers mail another test sends.
struct AutoReplyOff;

impl Drop for AutoReplyOff {
    fn drop(&mut self) {
        let _ = jmap_call(
            "VacationResponse/set",
            serde_json::json!({"update": {"singleton": {"isEnabled": false}}}),
        );
    }
}

/// The same instant, however the server writes it.
fn same_instant(server: &serde_json::Value, sent: &str) -> bool {
    let parse = zmail_core::time::parse_timestamp;
    server
        .as_str()
        .and_then(parse)
        .is_some_and(|instant| Some(instant) == parse(sent))
}

#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn automatic_replies_are_read_and_set_on_james() -> Result<()> {
    use zmail_core::auto_reply::{AutoReply, AutoReplyChange, AutoReplyPhase};

    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let _off = AutoReplyOff;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

    // James offers VacationResponse; a sync reads it, off to begin with.
    jmap_call(
        "VacationResponse/set",
        serde_json::json!({"update": {"singleton": {"isEnabled": false}}}),
    )?;
    sync_service.sync_account_and_wait(account_id)?;
    let synced = store
        .auto_reply(account_id)?
        .context("the sync stores the automatic reply")?;
    assert!(!synced.enabled, "{synced:?}");

    // Switched on from Zmail, from yesterday until the day after tomorrow.
    let now = zmail_core::time::Stamp::now().seconds();
    let day = |offset: i64| {
        zmail_core::time::Stamp::from_seconds(now + offset * 86_400)
            .map(|stamp| stamp.format_utc())
            .context("a date")
    };
    let (from, to) = (day(-1)?, day(2)?);
    let change = AutoReplyChange {
        enabled: Some(true),
        from_date: Some(Some(from.clone())),
        to_date: Some(Some(to.clone())),
        subject: Some(Some("Away from the harness".to_owned())),
        text_body: Some(Some("Back soon.\nThe harness".to_owned())),
        html_body: Some(None),
    };
    let saved: AutoReply = runtime
        .handle()
        .block_on(sync_service.set_auto_reply_and_wait(account_id, change))?;
    assert!(saved.enabled, "{saved:?}");
    assert_eq!(
        saved.phase_at(zmail_core::time::Stamp::now()),
        AutoReplyPhase::On
    );
    assert_eq!(store.auto_reply(account_id)?, Some(saved.clone()));

    // James holds what was sent.
    let listed = jmap_call(
        "VacationResponse/get",
        serde_json::json!({"ids": ["singleton"]}),
    )?;
    let on_server = &listed[1]["list"][0];
    assert_eq!(on_server["isEnabled"], true, "{listed}");
    assert!(same_instant(&on_server["fromDate"], &from), "{listed}");
    assert!(same_instant(&on_server["toDate"], &to), "{listed}");
    assert_eq!(on_server["subject"], "Away from the harness", "{listed}");
    assert_eq!(on_server["textBody"], "Back soon.\nThe harness", "{listed}");

    // Changed on the server, as another client would: the next sync
    // takes it.
    jmap_call(
        "VacationResponse/set",
        serde_json::json!({"update": {"singleton": {"subject": "Changed in webmail"}}}),
    )?;
    sync_service.sync_account_and_wait(account_id)?;
    let resynced = store.auto_reply(account_id)?.context("still stored")?;
    assert_eq!(resynced.subject.as_deref(), Some("Changed in webmail"));
    assert!(resynced.enabled);

    // Switched off from Zmail: only the switch is sent, the rest stays.
    let off = runtime
        .handle()
        .block_on(sync_service.set_auto_reply_and_wait(
            account_id,
            AutoReplyChange {
                enabled: Some(false),
                ..AutoReplyChange::default()
            },
        ))?;
    assert!(!off.enabled);
    assert_eq!(off.subject.as_deref(), Some("Changed in webmail"));
    assert_eq!(off.text_body.as_deref(), Some("Back soon.\nThe harness"));
    Ok(())
}

/// Lets the JMAP account send from `alias` (James's admin API).
fn add_james_alias(alias: &str) -> Result<()> {
    reqwest::blocking::Client::new()
        .put(format!(
            "{MAIL_HARNESS_JMAP_ADMIN_ENDPOINT}/address/aliases/{MAIL_HARNESS_JMAP_ACCOUNT}/sources/{alias}"
        ))
        .send()?
        .error_for_status()
        .context("James adds the alias")?;
    Ok(())
}

/// The server identities James lists for the JMAP account.
fn james_identities() -> Result<Vec<serde_json::Value>> {
    let listed = jmap_call("Identity/get", serde_json::json!({}))?;
    listed[1]["list"]
        .as_array()
        .cloned()
        .with_context(|| format!("James lists the identities: {listed}"))
}

fn tui_key(app: &mut zmail_tui::App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_event(Event::Key(KeyEvent::new(code, modifiers)));
}

fn tui_type(app: &mut zmail_tui::App, text: &str) {
    for ch in text.chars() {
        tui_key(app, KeyCode::Char(ch), KeyModifiers::NONE);
    }
}

/// Ticks the terminal UI until `done`, so its background requests report
/// back, or fails after `seconds`.
fn tick_until(
    app: &mut zmail_tui::App,
    what: &str,
    seconds: u64,
    mut done: impl FnMut() -> Result<bool>,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while !done()? {
        if Instant::now() > deadline {
            bail!("timed out waiting for {what}");
        }
        thread::sleep(Duration::from_millis(100));
        app.tick();
    }
    Ok(())
}

/// Lets the terminal UI take in what its background request reported
/// (the store changes before the report arrives), so the next request
/// isn't refused as still busy.
fn settle(app: &mut zmail_tui::App) {
    for _ in 0..10 {
        thread::sleep(Duration::from_millis(100));
        app.tick();
    }
}

/// The identity editor of #366, driven through the terminal UI against
/// James: an edit to a server identity, sent up with "Update the server
/// too?", read back from James; that identity removed from Zmail only,
/// still gone after a sync, then brought back; an identity added and
/// created on the server; and that identity removed from Zmail and the
/// server.
#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn the_identity_editor_edits_adds_and_removes_identities_on_james() -> Result<()> {
    use zmail_core::identity_sync::IdentitySyncStatus;
    use zmail_tui::{App, AppOptions, Environment};

    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets.clone());

    // A server identity for an alias, made as another client would, and
    // imported by a sync.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis();
    let alias = format!("editor-{stamp}@localhost");
    add_james_alias(&alias)?;
    let created = jmap_call(
        "Identity/set",
        serde_json::json!({"create": {"n1": {
            "email": alias, "name": "Help desk", "textSignature": "-- Help desk"
        }}}),
    )?;
    let server_id = created[1]["created"]["n1"]["id"]
        .as_str()
        .with_context(|| format!("James creates the identity: {created}"))?
        .to_owned();
    sync_service.sync_account_and_wait(account_id)?;
    let identities = store.list_synced_identities(account_id)?;
    let index = identities
        .iter()
        .position(|identity| identity.identity.email_address == alias)
        .context("the sync imports the alias's identity")?;
    let identity_id = identities[index].identity.id;

    let mut app = App::new(AppOptions {
        store: store.clone(),
        sync: Some(sync_service.clone()),
        runtime: Some(runtime.handle().clone()),
        env: Environment {
            color: false,
            unicode: true,
            over_ssh: false,
            macos: false,
        },
        clock: Arc::new(zmail_core::time::now_at_fixed_offset),
        hour_cycle: zmail_core::time::HourCycle::H24,
        version: "0.0.0-test".to_owned(),
        arrivals: None,
        secrets: Some(secrets.clone()),
        network: None,
    });

    // Setup → Accounts → Change, down past the sign-in, the cache budget,
    // the server settings and the automatic replies to the alias's
    // identity, and edit it.
    tui_type(&mut app, "sa");
    tui_type(&mut app, "c");
    for _ in 0..zmail_tui::CHANGE_FIXED_ROWS + index {
        tui_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    tui_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    tui_key(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    tui_type(&mut app, "Support");
    // The address is the server's: Tab goes from Name to Reply-To.
    tui_key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    tui_type(&mut app, "Tickets <tickets@localhost>");
    tui_key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    tui_key(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    tui_type(&mut app, "-- Support, from the terminal");
    tui_key(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL);
    let saved = synced_identity(&store, account_id, &alias)?;
    assert_eq!(saved.local.name, "Support");
    assert_eq!(saved.status, IdentitySyncStatus::ChangedHere);
    // "Update the server too?" Yes.
    tui_type(&mut app, "y");
    tick_until(&mut app, "the update on James", 60, || {
        Ok(synced_identity(&store, account_id, &alias)?.status == IdentitySyncStatus::InSync)
    })?;
    settle(&mut app);
    let listed = jmap_call("Identity/get", serde_json::json!({"ids": [server_id]}))?;
    let on_server = &listed[1]["list"][0];
    assert_eq!(on_server["name"], "Support", "{listed}");
    assert_eq!(
        on_server["textSignature"], "-- Support, from the terminal",
        "{listed}"
    );
    assert_eq!(
        on_server["replyTo"][0]["email"], "tickets@localhost",
        "{listed}"
    );
    // The next sync agrees.
    sync_service.sync_account_and_wait(account_id)?;
    assert_eq!(
        synced_identity(&store, account_id, &alias)?.status,
        IdentitySyncStatus::InSync
    );
    assert_eq!(
        store
            .identity_link(identity_id)?
            .context("kept")?
            .server_id
            .as_deref(),
        Some(server_id.as_str())
    );

    // Remove it from Zmail only (the cursor is still on it): James keeps
    // it, and Zmail hides it, so a sync doesn't bring it back.
    tui_type(&mut app, "d");
    tui_type(&mut app, "y");
    assert!(synced_identity(&store, account_id, &alias).is_err());
    let hidden = store.list_hidden_identities(account_id)?;
    assert_eq!(hidden.len(), 1, "{hidden:?}");
    assert_eq!(hidden[0].server_id, server_id);
    sync_service.sync_account_and_wait(account_id)?;
    assert!(
        synced_identity(&store, account_id, &alias).is_err(),
        "a sync leaves the hidden identity out"
    );
    assert_eq!(store.list_hidden_identities(account_id)?.len(), 1);
    assert!(
        james_identities()?
            .iter()
            .any(|identity| identity["id"].as_str() == Some(server_id.as_str())),
        "James still has it"
    );
    // Bring back: the hidden list is the last rows of Change.
    for _ in 0..20 {
        tui_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    tui_type(&mut app, "b");
    assert!(store.list_hidden_identities(account_id)?.is_empty());
    // Bring back starts a sync of its own; wait for a sync of ours to run
    // after it.
    tick_until(
        &mut app,
        "a sync after Bring back",
        60,
        || match sync_service.sync_account_and_wait(account_id) {
            Ok(()) => Ok(true),
            Err(error) if error.to_string().contains("already running") => Ok(false),
            Err(error) => Err(error),
        },
    )?;
    let back = synced_identity(&store, account_id, &alias)?;
    assert_eq!(back.status, IdentitySyncStatus::InSync);
    assert_eq!(back.local.name, "Support");
    assert_eq!(
        store
            .identity_link(back.identity.id)?
            .context("linked")?
            .server_id
            .as_deref(),
        Some(server_id.as_str())
    );
    settle(&mut app);

    // Add an identity for a second alias, and create it on James.
    let added = format!("added-{stamp}@localhost");
    add_james_alias(&added)?;
    tui_type(&mut app, "a");
    tui_type(&mut app, "Added in Zmail");
    tui_key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    tui_type(&mut app, &added);
    tui_key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    tui_key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    tui_type(&mut app, "-- Added");
    tui_key(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL);
    synced_identity(&store, account_id, &added).context("added in Zmail")?;
    // "Create it on the server too?" Yes.
    tui_type(&mut app, "y");
    tick_until(&mut app, "the identity created on James", 60, || {
        Ok(synced_identity(&store, account_id, &added)?.status == IdentitySyncStatus::InSync)
    })?;
    settle(&mut app);
    let added_server_id = store
        .identity_link(synced_identity(&store, account_id, &added)?.identity.id)?
        .and_then(|link| link.server_id)
        .context("linked to the created identity")?;
    let made = james_identities()?
        .into_iter()
        .find(|identity| identity["id"].as_str() == Some(added_server_id.as_str()))
        .context("James lists the created identity")?;
    assert_eq!(made["email"], added.as_str());
    assert_eq!(made["name"], "Added in Zmail");
    assert_eq!(made["textSignature"], "-- Added");

    // Remove it from Zmail and the server: the cursor is still on it.
    tui_type(&mut app, "d");
    tui_type(&mut app, "s");
    tick_until(&mut app, "the identity removed from James", 60, || {
        Ok(synced_identity(&store, account_id, &added).is_err())
    })?;
    assert!(
        james_identities()?
            .iter()
            .all(|identity| identity["id"].as_str() != Some(added_server_id.as_str())),
        "James no longer lists {added_server_id}"
    );
    Ok(())
}

fn ensure_destroyed(answer: &serde_json::Value, server_id: &str) -> Result<()> {
    let destroyed = answer[1]["destroyed"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == server_id));
    if !destroyed {
        bail!("James did not destroy the identity: {answer}");
    }
    Ok(())
}

fn jmap_account() -> NewAccount {
    NewAccount {
        display_name: "Phase 2b JMAP Harness".to_owned(),
        protocol: ProtocolKind::Jmap,
        auth: AuthKind::Password,
        endpoint: MAIL_HARNESS_JMAP_ENDPOINT.to_owned(),
        username: MAIL_HARNESS_JMAP_ACCOUNT.to_owned(),
        cache_policy: CachePolicySummary::performance_first(),
        outgoing: Some(OutgoingConfig::jmap_default()),
        identities: vec![NewIdentity {
            display_name: "Phase 2b JMAP Recipient".to_owned(),
            email_address: MAIL_HARNESS_JMAP_ACCOUNT.to_owned(),
            signature: "Regards,\nPhase 2b JMAP Recipient".to_owned(),
            is_primary: true,
        }],
    }
}

fn inbox_id(store: &LocalStore, account_id: i64) -> Result<i64> {
    store
        .list_mailboxes(account_id)?
        .into_iter()
        .find(|mailbox| mailbox.name.eq_ignore_ascii_case("INBOX"))
        .map(|mailbox| mailbox.id)
        .context("synced JMAP account should contain an INBOX mailbox")
}

/// A message with every part kind the JMAP read path meets: a
/// `multipart/alternative` body whose HTML has an inline `cid:` image, a
/// named attachment, a group address, an encoded-word subject, threading
/// headers and a list header.
const JMAP_WIRE_PROBE_MIXED: &str = concat!(
    "From: \"Probe Sender\" <probe@phase2b.test>\r\n",
    "Sender: Probe Robot <robot@phase2b.test>\r\n",
    "To: jmap@localhost, Friends: ada@phase2b.test, \"Bo Example\" <bo@phase2b.test>;\r\n",
    "Cc: Cy <cy@phase2b.test>\r\n",
    "Reply-To: Replies <replies@phase2b.test>\r\n",
    "Subject: =?UTF-8?Q?jmap-wire_probe_caf=C3=A9?= mixed\r\n",
    "Date: Tue, 03 Nov 2026 16:15:05 +0100\r\n",
    "Message-ID: <jmap-wire-probe-mixed@phase2b.test>\r\n",
    "In-Reply-To: <jmap-wire-probe-root@phase2b.test>\r\n",
    "References: <jmap-wire-probe-root@phase2b.test> <jmap-wire-probe-mid@phase2b.test>\r\n",
    "List-Unsubscribe: <mailto:leave@phase2b.test>, <https://lists.phase2b.test/leave>\r\n",
    "List-Post: <mailto:list@phase2b.test>\r\n",
    "Comments: first comment\r\n",
    "Comments: second comment\r\n",
    "X-Probe: one\r\n",
    "X-Probe: two\r\n",
    "MIME-Version: 1.0\r\n",
    "Content-Type: multipart/mixed; boundary=\"mixed-b\"\r\n",
    "\r\n",
    "--mixed-b\r\n",
    "Content-Type: multipart/alternative; boundary=\"alt-b\"\r\n",
    "\r\n",
    "--alt-b\r\n",
    "Content-Type: text/plain; charset=utf-8\r\n",
    "\r\n",
    "Plain alternative of the probe.\r\n",
    "--alt-b\r\n",
    "Content-Type: multipart/related; boundary=\"rel-b\"\r\n",
    "\r\n",
    "--rel-b\r\n",
    "Content-Type: text/html; charset=utf-8\r\n",
    "\r\n",
    "<html><body><p>HTML alternative of the probe.</p>",
    "<img src=\"cid:probe-logo@phase2b.test\">",
    "<img src=\"https://tracker.example.test/probe.gif\"></body></html>\r\n",
    "--rel-b\r\n",
    "Content-Type: image/png\r\n",
    "Content-ID: <probe-logo@phase2b.test>\r\n",
    "Content-Disposition: inline\r\n",
    "Content-Transfer-Encoding: base64\r\n",
    "\r\n",
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==\r\n",
    "--rel-b--\r\n",
    "--alt-b--\r\n",
    "--mixed-b\r\n",
    "Content-Type: text/csv; charset=utf-8; name=\"report.csv\"\r\n",
    "Content-Disposition: attachment; filename=\"report.csv\"\r\n",
    "Content-Language: en, fr\r\n",
    "Content-Location: https://files.phase2b.test/report.csv\r\n",
    "\r\n",
    "plan,price\r\n",
    "starter,9\r\n",
    "--mixed-b--\r\n",
);

/// Prints what Apache James answers to the read calls of JMAP Mail, for
/// the response fixtures of `crates/jmap-wire/tests/fixtures/james-3.9`
/// (see the README there): each answer is one log line,
/// `JMAP-WIRE-FIXTURE <name> <JSON>`. Everything in them is the
/// harness's synthetic mail.
#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn james_answers_the_read_calls_for_the_jmap_wire_fixtures() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let james = James::connect(MAIL_HARNESS_JMAP_ACCOUNT, MAIL_HARNESS_JMAP_PASSWORD)?;

    submit_raw_harness_message(JMAP_WIRE_PROBE_MIXED)?;
    submit_raw_harness_message(concat!(
        "From: News <news@phase2b.test>\r\n",
        "To: jmap@localhost\r\n",
        "Subject: jmap-wire probe html only\r\n",
        "Message-ID: <jmap-wire-probe-html@phase2b.test>\r\n",
        "MIME-Version: 1.0\r\n",
        "Content-Type: text/html; charset=utf-8\r\n",
        "\r\n",
        "<html><body><h1>Probe</h1><p>HTML only.</p></body></html>\r\n",
    ))?;
    submit_raw_harness_message(concat!(
        "From: probe@phase2b.test\r\n",
        "To: jmap@localhost\r\n",
        "Message-ID: <jmap-wire-probe-bare@phase2b.test>\r\n",
        "\r\n",
        "jmap-wire probe bare: no subject, no MIME headers.\r\n",
    ))?;
    let probe = |message_id: &'static str| {
        james
            .wait_for_email(message_id, |email| has_message_id(email, message_id))
            .map(|email| email["id"].as_str().unwrap_or_default().to_owned())
    };
    // With the probes, more emails than James returns with their bodies
    // in one call.
    deliver_numbered(&james, "jmap-wire filler", 4)?;
    let mixed = probe("jmap-wire-probe-mixed@phase2b.test")?;
    let html = probe("jmap-wire-probe-html@phase2b.test")?;
    let bare = probe("jmap-wire-probe-bare@phase2b.test")?;
    let probes = serde_json::json!([mixed, html, bare]);

    let session: serde_json::Value = james
        .client
        .get(format!("{MAIL_HARNESS_JMAP_ENDPOINT}/.well-known/jmap"))
        .basic_auth(james.user, Some(james.password))
        .send()?
        .error_for_status()?
        .json()?;
    println!("JMAP-WIRE-FIXTURE session {session}");

    // The properties Zmail's sync asks for, and its arguments.
    let sync_properties = serde_json::json!([
        "id",
        "threadId",
        "mailboxIds",
        "keywords",
        "from",
        "replyTo",
        "to",
        "subject",
        "preview",
        "hasAttachment",
        "attachments",
        "bodyValues",
        "textBody",
        "htmlBody",
        "receivedAt",
        "messageId",
        "inReplyTo",
        "references",
        "cc",
        "header:Delivered-To:all",
        "header:X-Original-To:all",
        "header:Authentication-Results:all",
        "header:List-Unsubscribe:all",
        "header:List-Unsubscribe-Post:all"
    ]);
    let state = james.raw("Email/get", serde_json::json!({"ids": []}))?;
    let since = state["methodResponses"][0][1]["state"].clone();
    let all_ids = james.raw(
        "Email/query",
        serde_json::json!({"sort": [{"property": "receivedAt"}], "position": 0, "limit": 250}),
    )?;
    let six = all_ids["methodResponses"][0][1]["ids"]
        .as_array()
        .map(|ids| ids.iter().take(6).cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    let thread_ids = james.raw(
        "Email/get",
        serde_json::json!({"ids": probes, "properties": ["threadId"]}),
    )?;
    let threads = thread_ids["methodResponses"][0][1]["list"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|email| email["threadId"].clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let calls = [
        ("mailbox-get.all", "Mailbox/get", serde_json::json!({})),
        (
            "mailbox-get.ids-null",
            "Mailbox/get",
            serde_json::json!({"ids": null}),
        ),
        (
            "mailbox-get.some-properties",
            "Mailbox/get",
            serde_json::json!({"ids": null, "properties": ["name", "role", "parentId"]}),
        ),
        (
            "mailbox-query.sorted",
            "Mailbox/query",
            serde_json::json!({"filter": {"hasAnyRole": true}, "sort": [{"property": "name"}]}),
        ),
        (
            "mailbox-changes.since-unknown",
            "Mailbox/changes",
            serde_json::json!({"sinceState": "nope"}),
        ),
        (
            "email-query.page",
            "Email/query",
            serde_json::json!({
                "sort": [{"property": "receivedAt", "isAscending": false}],
                "position": 0, "limit": 2, "calculateTotal": true
            }),
        ),
        (
            "email-query.filtered",
            "Email/query",
            serde_json::json!({
                "filter": {"operator": "AND", "conditions": [
                    {"text": "probe"},
                    {"operator": "NOT", "conditions": [{"hasKeyword": "$seen"}]}
                ]},
                "sort": [{"property": "receivedAt", "isAscending": false}],
                "collapseThreads": true
            }),
        ),
        (
            "email-get.sync",
            "Email/get",
            serde_json::json!({
                "ids": probes, "properties": sync_properties, "fetchAllBodyValues": true
            }),
        ),
        (
            "email-get.default-properties",
            "Email/get",
            serde_json::json!({"ids": probes}),
        ),
        (
            "email-get.light",
            "Email/get",
            serde_json::json!({
                "ids": probes,
                "properties": ["id", "threadId", "mailboxIds", "keywords", "hasAttachment"]
            }),
        ),
        (
            "email-get.structure",
            "Email/get",
            serde_json::json!({
                "ids": [mixed],
                "properties": ["blobId", "size", "sentAt", "sender", "bcc", "headers",
                               "bodyStructure", "bodyValues", "textBody", "htmlBody", "attachments"],
                "bodyProperties": ["partId", "blobId", "size", "headers", "name", "type",
                                   "charset", "disposition", "cid", "language", "location",
                                   "subParts", "header:Content-Type"],
                "fetchTextBodyValues": true, "fetchHTMLBodyValues": true, "maxBodyValueBytes": 16
            }),
        ),
        (
            "email-get.header-forms",
            "Email/get",
            serde_json::json!({
                "ids": [mixed, bare],
                "properties": [
                    "header:Subject", "header:Subject:asText", "header:subject:asText:all",
                    "header:From:asAddresses", "header:To:asAddresses",
                    "header:To:asGroupedAddresses", "header:Cc:asAddresses:all",
                    "header:Message-ID:asMessageIds", "header:References:asMessageIds",
                    "header:Date:asDate", "header:List-Unsubscribe:asURLs",
                    "header:List-Post:asURLs", "header:Comments:asText:all",
                    "header:X-Probe", "header:X-Probe:all", "header:X-Probe:asText:all",
                    "header:X-Absent", "header:X-Absent:all", "header:X-Absent:asAddresses",
                    "header:Resent-Date:asDate", "header:Delivered-To:all"
                ]
            }),
        ),
        (
            "email-get.not-found",
            "Email/get",
            serde_json::json!({
                "ids": [html, "not-an-email-id"], "properties": ["subject", "receivedAt"]
            }),
        ),
        (
            "email-get.too-many",
            "Email/get",
            serde_json::json!({
                "ids": six, "properties": sync_properties, "fetchAllBodyValues": true
            }),
        ),
        (
            "email-get.unknown-property",
            "Email/get",
            serde_json::json!({
                "ids": [html], "properties": ["subject", "noSuchProperty"]
            }),
        ),
        (
            "email-changes.none",
            "Email/changes",
            serde_json::json!({"sinceState": since, "maxChanges": 500}),
        ),
        (
            "email-changes.cannot-calculate",
            "Email/changes",
            serde_json::json!({"sinceState": "nope"}),
        ),
        (
            "email-querychanges",
            "Email/queryChanges",
            serde_json::json!({
                "sinceQueryState": all_ids["methodResponses"][0][1]["queryState"],
                "sort": [{"property": "receivedAt"}]
            }),
        ),
        (
            "thread-get",
            "Thread/get",
            serde_json::json!({"ids": threads}),
        ),
    ];
    println!("JMAP-WIRE-FIXTURE email-get.state {state}");
    for (name, method, arguments) in calls {
        println!("JMAP-WIRE-FIXTURE {name} {}", james.raw(method, arguments)?);
    }
    // Two calls in one request, the second fed by the first (RFC 8620
    // section 3.7).
    let chained = james.raw_request(serde_json::json!([
        ["Email/query", {"accountId": james.account_id, "filter": {"subject": "jmap-wire probe"},
                         "sort": [{"property": "receivedAt"}]}, "c0"],
        ["Email/get", {"accountId": james.account_id,
                       "#ids": {"resultOf": "c0", "name": "Email/query", "path": "/ids"},
                       "properties": ["subject", "threadId"]}, "c1"]
    ]))?;
    println!("JMAP-WIRE-FIXTURE chained.query-get {chained}");

    let seven = all_ids["methodResponses"][0][1]["ids"]
        .as_array()
        .map(|ids| ids.iter().take(7).cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    read_the_probes_with_jmap_wire(&seven)
}

/// Reads the probe messages with `jmap-wire` alone, over its own client:
/// the mailboxes, then a query and a get of what it finds in one
/// request, and the changes since the state that get reported.
fn read_the_probes_with_jmap_wire(seven: &[serde_json::Value]) -> Result<()> {
    use jmap_wire::{
        Changes, Client, Comparator, Credentials, Get, IdBatches, Query, Request, capability,
        mail::{Email, EmailFilterCondition, EmailProperty, HeaderProperty, Mailbox, Role, Thread},
    };

    let runtime = Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let client = Client::builder()
            .credentials(Credentials::basic(
                MAIL_HARNESS_JMAP_ACCOUNT,
                MAIL_HARNESS_JMAP_PASSWORD,
            ))
            .connect(format!("{MAIL_HARNESS_JMAP_ENDPOINT}/.well-known/jmap").parse()?)
            .await?;
        let account = client.primary_account(capability::MAIL)?.to_owned();
        ensure!(
            client
                .session()
                .core()
                .and_then(|core| core.max_objects_in_get)
                .is_some(),
            "James states maxObjectsInGet"
        );

        let mailboxes = client.call(Get::<Mailbox>::new(&account)).await?;
        let inbox = mailboxes
            .list
            .iter()
            .find(|mailbox| mailbox.role == Some(Role::Inbox))
            .and_then(|mailbox| mailbox.id.clone())
            .context("James has an inbox")?;

        // The idiomatic read: a query, the emails it finds and their
        // threads, in one request.
        let mut request = Request::new();
        let query = request.call(
            Query::<Email>::new(&account)
                .filter(
                    EmailFilterCondition::new()
                        .in_mailbox(&inbox)
                        .subject("probe"),
                )
                .sort([Comparator::new("receivedAt").descending()])
                // No more than James returns with their bodies at once.
                .limit(5),
        )?;
        let emails = request.call(
            Get::<Email>::new(&account)
                .ids_from(query.ids())
                .properties([
                    EmailProperty::ThreadId,
                    EmailProperty::MailboxIds,
                    EmailProperty::Subject,
                    EmailProperty::From,
                    EmailProperty::ReceivedAt,
                    EmailProperty::TextBody,
                    EmailProperty::HtmlBody,
                    EmailProperty::Attachments,
                    EmailProperty::BodyValues,
                    HeaderProperty::message_ids("Message-ID").into(),
                ])
                .fetch_all_body_values(true)
                .max_body_value_bytes(16),
        )?;
        let threads = request.call(Get::<Thread>::new(&account).ids_from(emails.thread_ids()))?;
        let mut response = client.send(&request).await?;
        let found = response.get(&query)?.ids;
        let state = response.get(&emails)?.state;
        let emails = response.take(&emails)?.list;
        ensure!(found.len() >= 2, "the query finds the probes: {found:?}");
        ensure!(emails.len() == found.len(), "every email found is returned");
        // A reference that maps through a list (`/list/*/threadId`):
        // whether James resolves it is printed, not required.
        match response.take(&threads) {
            Ok(threads) => {
                ensure!(!threads.list.is_empty(), "the emails' threads are returned");
                println!(
                    "JMAP-WIRE-NOTE Thread/get by /list/*/threadId: {} threads",
                    threads.list.len()
                );
            }
            Err(jmap_wire::Error::Method(error)) => {
                println!("JMAP-WIRE-NOTE Thread/get by /list/*/threadId refused: {error}");
            }
            Err(error) => return Err(error.into()),
        }
        for email in &emails {
            ensure!(
                email.mailbox_list().contains(&inbox.as_str()),
                "each probe is in the inbox: {email:?}"
            );
            ensure!(
                email.received_at.is_some() && email.thread_id.is_some(),
                "the properties asked for are returned: {email:?}"
            );
        }
        let html_only = emails
            .iter()
            .find(|email| email.subject.as_deref() == Some("jmap-wire probe html only"))
            .context("the HTML-only probe is among them")?;
        let part = html_only
            .text_body
            .as_ref()
            .and_then(|parts| parts.first())
            .context("it has a text body part")?;
        ensure!(
            part.content_type.as_deref() == Some("text/html"),
            "RFC 8621 section 4.1.4: with no text/plain the HTML part is the text body: {part:?}"
        );
        let value = part
            .part_id
            .as_deref()
            .and_then(|part_id| html_only.body_value(part_id))
            .context("its text was fetched")?;
        ensure!(
            value.is_truncated() && value.value.as_ref().is_some_and(|text| text.len() <= 16),
            "maxBodyValueBytes cuts the value off and says so: {value:?}"
        );
        ensure!(
            html_only
                .header::<jmap_wire::mail::AsMessageIds>("message-id")
                .is_some_and(|ids| ids == ["jmap-wire-probe-html@phase2b.test"]),
            "a header field is read in the form it was fetched in: {:?}",
            html_only.extra
        );

        // Nothing changed since that answer's state.
        let state = state.context("James states the Email state")?;
        let changes = client
            .call(Changes::<Email>::new(&account, state).max_changes(50))
            .await?;
        ensure!(changes.new_state.is_some(), "the changes name a new state");

        // More emails with their bodies than James returns in one call.
        let ids = seven
            .iter()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        ensure!(ids.len() == 7, "the account holds seven emails: {ids:?}");
        let mut batches = IdBatches::for_session(client.session());
        let fetched = client
            .get_in_batches(&ids, &mut batches, |batch| {
                Get::<Email>::new(&account)
                    .ids(batch)
                    .properties([
                        EmailProperty::Subject,
                        EmailProperty::Attachments,
                        EmailProperty::TextBody,
                        EmailProperty::HtmlBody,
                        EmailProperty::BodyValues,
                    ])
                    .fetch_all_body_values(true)
            })
            .await?;
        println!(
            "JMAP-WIRE-NOTE seven emails with bodies came in batches of {}",
            batches.size()
        );
        ensure!(
            fetched.list.len() == 7 && batches.size() <= 5,
            "the batches halve to what James takes: {} emails, batches of {}",
            fetched.list.len(),
            batches.size()
        );
        Ok(())
    })
}

/// Zmail's write-back against James, through `apply_pending_ops` as the
/// sync runs it: read and unread, flag and unflag, and moves of an
/// email that is in a second mailbox as well (ADR 0008, step 3). What
/// James then holds is read back with plain JMAP calls.
///
/// Marking unread and unflagging are the two changes that used to send
/// `false` for the keyword; the moves are the ones that used to strip
/// the second mailbox.
#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn keyword_and_mailbox_changes_from_zmail_reach_james() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let target = store
        .sync_target(account_id)?
        .context("the JMAP target should load")?;
    let james = James::connect(MAIL_HARNESS_JMAP_ACCOUNT, MAIL_HARNESS_JMAP_PASSWORD)?;

    submit_harness_message(
        "Phase 2b JMAP write-back",
        "Changed by the write-back queue.",
    )?;
    let email_id = james.wait_for_email("the write-back message", |email| {
        email["subject"] == "Phase 2b JMAP write-back"
    })?["id"]
        .as_str()
        .context("the email has an id")?
        .to_owned();

    let mailboxes = james.call("Mailbox/get", serde_json::json!({"ids": null}))?;
    let mailbox_id = |name: &str| -> Result<String> {
        mailboxes[1]["list"]
            .as_array()
            .and_then(|list| list.iter().find(|mailbox| mailbox["name"] == name))
            .and_then(|mailbox| mailbox["id"].as_str())
            .map(str::to_owned)
            .with_context(|| format!("James has a mailbox named {name}: {mailboxes}"))
    };
    let (inbox, archive, trash) = (
        mailbox_id("INBOX")?,
        mailbox_id("Archive")?,
        mailbox_id("Trash")?,
    );

    // A second mailbox for the email, as a label is on servers that
    // have them.
    let created = james.call(
        "Mailbox/set",
        serde_json::json!({"create": {"label": {"name": "Receipts"}}}),
    )?;
    let label = created[1]["created"]["label"]["id"]
        .as_str()
        .with_context(|| format!("James created the mailbox: {created}"))?
        .to_owned();
    let labelled = james.call(
        "Email/set",
        serde_json::json!({"update": {&email_id: {format!("mailboxIds/{label}"): true}}}),
    )?;
    ensure!(
        labelled[1]["updated"].get(&email_id).is_some(),
        "James put the email under the label: {labelled}"
    );

    let runtime = Builder::new_current_thread().enable_all().build()?;
    let apply = |kind: PendingOpKind, source: &str, target_mailbox: Option<&str>| -> Result<()> {
        let report = runtime.block_on(zmail_jmap::apply_pending_ops(
            &target,
            MAIL_HARNESS_JMAP_PASSWORD,
            &[PendingOp {
                id: 1,
                account_id,
                kind,
                source_mailbox: source.to_owned(),
                remote_id: email_id.clone(),
                target_mailbox: target_mailbox.map(str::to_owned),
                attempts: 0,
                last_error: None,
            }],
        ))?;
        ensure!(
            report.applied == [1],
            "James took {kind:?} to {target_mailbox:?}: {:?}",
            report.failed
        );
        Ok(())
    };
    let email = || -> Result<serde_json::Value> {
        let got = james.call(
            "Email/get",
            serde_json::json!({"ids": [email_id], "properties": ["keywords", "mailboxIds"]}),
        )?;
        Ok(got[1]["list"][0].clone())
    };
    let set = |ids: &[&String]| {
        serde_json::Value::Object(
            ids.iter()
                .map(|id| ((*id).clone(), serde_json::Value::Bool(true)))
                .collect(),
        )
    };

    apply(PendingOpKind::MarkRead, "INBOX", None)?;
    ensure!(email()?["keywords"]["$seen"] == true, "read: {}", email()?);
    apply(PendingOpKind::MarkUnread, "INBOX", None)?;
    ensure!(
        email()?["keywords"].get("$seen").is_none(),
        "unread again: {}",
        email()?
    );
    apply(PendingOpKind::SetFlagged, "INBOX", None)?;
    ensure!(
        email()?["keywords"]["$flagged"] == true,
        "flagged: {}",
        email()?
    );
    apply(PendingOpKind::ClearFlagged, "INBOX", None)?;
    ensure!(
        email()?["keywords"].get("$flagged").is_none(),
        "unflagged: {}",
        email()?
    );

    // Archive: out of the inbox, still under the label.
    apply(PendingOpKind::Move, "INBOX", Some("Archive"))?;
    ensure!(
        email()?["mailboxIds"] == set(&[&archive, &label]),
        "archived, the label kept: {}",
        email()?
    );
    // Undo.
    apply(PendingOpKind::Move, "Archive", Some("INBOX"))?;
    ensure!(
        email()?["mailboxIds"] == set(&[&inbox, &label]),
        "back in the inbox, the label kept: {}",
        email()?
    );
    // Delete: the trash alone (RFC 8621 section 4.6).
    apply(PendingOpKind::Move, "INBOX", Some("Trash"))?;
    ensure!(
        email()?["mailboxIds"] == set(&[&trash]),
        "in the trash alone: {}",
        email()?
    );
    // And an email in one mailbox moves in one update.
    apply(PendingOpKind::Move, "Trash", Some("INBOX"))?;
    ensure!(
        email()?["mailboxIds"] == set(&[&inbox]),
        "back from the trash: {}",
        email()?
    );
    apply(PendingOpKind::Destroy, "INBOX", None)?;
    ensure!(email()?.is_null(), "destroyed: {}", email()?);
    Ok(())
}

/// The raw message the write probes upload and import.
const JMAP_WIRE_WRITE_PROBE: &str = concat!(
    "From: Probe Sender <probe@phase2b.test>\r\n",
    "To: jmap@localhost\r\n",
    "Subject: jmap-wire write probe\r\n",
    "Date: Mon, 23 Nov 2026 10:00:00 +0000\r\n",
    "Message-ID: <jmap-wire-write-probe@phase2b.test>\r\n",
    "MIME-Version: 1.0\r\n",
    "Content-Type: text/plain; charset=utf-8\r\n",
    "\r\n",
    "Uploaded as a blob and imported.\r\n",
);

/// Prints what Apache James answers to the write calls of JMAP Mail, for
/// the response fixtures of `crates/jmap-wire/tests/fixtures/james-3.9`
/// (each answer one log line, `JMAP-WIRE-FIXTURE <name> <JSON>`), and
/// then makes the same writes with `jmap-wire` alone, over its own
/// client: upload, import, download, keyword and mailbox changes,
/// `Mailbox/set`, creating a draft and `Email/copy`. What James does
/// with a call the RFC leaves room on is printed
/// (`JMAP-WIRE-NOTE`), not asserted.
#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn james_answers_the_write_calls_for_the_jmap_wire_fixtures() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let james = James::connect(MAIL_HARNESS_JMAP_ACCOUNT, MAIL_HARNESS_JMAP_PASSWORD)?;
    let fixture = |name: &str, answer: serde_json::Value| {
        println!("JMAP-WIRE-FIXTURE {name} {answer}");
        answer
    };

    let mailboxes = james.call("Mailbox/get", serde_json::json!({"ids": null}))?;
    let mailbox_id = |name: &str| -> Result<String> {
        mailboxes[1]["list"]
            .as_array()
            .and_then(|list| list.iter().find(|mailbox| mailbox["name"] == name))
            .and_then(|mailbox| mailbox["id"].as_str())
            .map(str::to_owned)
            .with_context(|| format!("James has a mailbox named {name}: {mailboxes}"))
    };
    let (inbox, archive, trash) = (
        mailbox_id("INBOX")?,
        mailbox_id("Archive")?,
        mailbox_id("Trash")?,
    );

    // The upload's answer is no Response object; it is captured as it
    // comes.
    let uploaded: serde_json::Value = james
        .client
        .post(&james.upload_url)
        .basic_auth(james.user, Some(james.password))
        .header("Content-Type", "message/rfc822")
        .body(JMAP_WIRE_WRITE_PROBE)
        .send()?
        .error_for_status()?
        .json()?;
    println!("JMAP-WIRE-FIXTURE upload {uploaded}");
    let imported = fixture(
        "email-import.created",
        james.raw(
            "Email/import",
            serde_json::json!({"emails": {"k0": {
                "blobId": uploaded["blobId"],
                "mailboxIds": {&inbox: true},
                "keywords": {"$seen": true}
            }}}),
        )?,
    );
    let email_id = imported["methodResponses"][0][1]["created"]["k0"]["id"]
        .as_str()
        .with_context(|| format!("James imported the probe: {imported}"))?
        .to_owned();
    fixture(
        "method-error.email-import-invalid-mailbox",
        james.raw(
            "Email/import",
            serde_json::json!({"emails": {
                "k0": {"blobId": "no-such-blob", "mailboxIds": {&inbox: true}},
                "k1": {"blobId": uploaded["blobId"], "mailboxIds": {"no-such-mailbox": true}}
            }}),
        )?,
    );

    let update = |patch: serde_json::Value| {
        james.raw(
            "Email/set",
            serde_json::json!({"update": {&email_id: patch}}),
        )
    };
    fixture(
        "email-set.keyword-set",
        update(serde_json::json!({"keywords/$flagged": true}))?,
    );
    fixture(
        "email-set.keyword-cleared",
        update(serde_json::json!({"keywords/$flagged": null}))?,
    );
    // What Zmail sent to clear a keyword before step 3.
    fixture(
        "email-set.keyword-false",
        update(serde_json::json!({"keywords/$seen": false}))?,
    );
    fixture(
        "email-set.mailbox-moved",
        update(serde_json::json!({
            format!("mailboxIds/{inbox}"): null,
            format!("mailboxIds/{archive}"): true
        }))?,
    );
    fixture(
        "email-set.mailboxes-replaced",
        update(serde_json::json!({"mailboxIds": {&inbox: true}}))?,
    );
    // An email must stay in a mailbox (RFC 8621 section 4.1.1). James
    // 3.9 answers `updated` and the email is gone.
    fixture(
        "email-set.no-mailbox",
        update(serde_json::json!({format!("mailboxIds/{inbox}"): null}))?,
    );
    fixture(
        "email-set.not-an-id",
        james.raw(
            "Email/set",
            serde_json::json!({"update": {"no-such-email": {"keywords/$seen": true}}}),
        )?,
    );
    fixture(
        "email-set.if-in-state-not-checked",
        james.raw(
            "Email/set",
            serde_json::json!({"ifInState": "not-the-state",
                               "update": {&email_id: {"keywords/$seen": true}}}),
        )?,
    );
    let created = fixture(
        "mailbox-set.created",
        james.raw(
            "Mailbox/set",
            serde_json::json!({"create": {"k0": {"name": "jmap-wire fixture"}}}),
        )?,
    );
    let fixture_mailbox = created["methodResponses"][0][1]["created"]["k0"]["id"].clone();
    fixture(
        "mailbox-set.destroyed",
        james.raw(
            "Mailbox/set",
            serde_json::json!({"destroy": [fixture_mailbox, "no-such-mailbox"]}),
        )?,
    );
    fixture(
        "method-error.email-copy",
        james.raw(
            "Email/copy",
            serde_json::json!({"fromAccountId": james.account_id,
                               "create": {"k0": {"id": email_id, "mailboxIds": {&trash: true}}}}),
        )?,
    );

    write_to_james_with_jmap_wire(&email_id, &inbox, &archive, &trash)
}

/// The same writes with `jmap-wire` alone, typed. `email_id` is the
/// probe imported before, which is in the inbox.
fn write_to_james_with_jmap_wire(
    email_id: &str,
    inbox: &str,
    archive: &str,
    trash: &str,
) -> Result<()> {
    use jmap_wire::{
        BlobDownload, Client, CopyMethod, Credentials, Get, Set, SetOutcome, capability,
        mail::{
            Email, EmailAddress, EmailCopy, EmailImport, EmailProperty, EmailToImport, EmailUpdate,
            Mailbox, NewBodyPart, NewEmail, NewMailbox,
        },
    };

    let runtime = Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let client = Client::builder()
            .credentials(Credentials::basic(
                MAIL_HARNESS_JMAP_ACCOUNT,
                MAIL_HARNESS_JMAP_PASSWORD,
            ))
            .connect(format!("{MAIL_HARNESS_JMAP_ENDPOINT}/.well-known/jmap").parse()?)
            .await?;
        let account = client.primary_account(capability::MAIL)?.to_owned();
        println!(
            "JMAP-WIRE-NOTE James states maxSizeUpload {:?}",
            client
                .session()
                .core()
                .and_then(|core| core.max_size_upload)
        );

        // Upload, import, and the message comes back as it went up.
        let raw = JMAP_WIRE_WRITE_PROBE
            .replace("jmap-wire-write-probe@", "jmap-wire-write-probe-2@")
            .into_bytes();
        let blob = client
            .upload(&account, "message/rfc822", raw.clone())
            .await?;
        ensure!(
            blob.size == Some(raw.len() as u64),
            "James says how much it took: {blob:?} for {} bytes",
            raw.len()
        );
        let mut import = EmailImport::new(&account);
        let creation_id =
            import.email(EmailToImport::new(&blob.blob_id, [inbox]).keywords(["$seen"]));
        let answer = client.call(import).await?;
        let imported = answer
            .outcome_of(&creation_id)
            .done()
            .with_context(|| format!("James imported the upload: {answer:?}"))?;
        let second = imported.id.clone().context("the import has an id")?;
        let message_blob = imported
            .blob_id
            .clone()
            .context("the import says its blob")?;

        let download = BlobDownload::new(&account, &message_blob)
            .name("probe.eml")
            .content_type("message/rfc822");
        let back = client.download(&download).await?;
        println!(
            "JMAP-WIRE-NOTE download: {} bytes as {:?}, {} the upload",
            back.bytes.len(),
            back.content_type,
            if back.bytes == raw {
                "byte for byte"
            } else {
                "not byte for byte"
            }
        );
        ensure!(
            String::from_utf8_lossy(&back.bytes).contains("Uploaded as a blob and imported."),
            "the download is the message"
        );
        let too_large = client
            .download(&download.clone().max_bytes(16))
            .await
            .expect_err("more than 16 bytes");
        ensure!(
            too_large.is_response_too_large(),
            "a download over its limit is refused: {too_large:?}"
        );
        let missing = client
            .download(&BlobDownload::new(&account, "no-such-blob"))
            .await
            .expect_err("no such blob");
        println!(
            "JMAP-WIRE-NOTE a blob James does not have: HTTP {:?}: {missing}",
            missing.http_status()
        );
        ensure!(
            missing.http_status().is_some(),
            "a missing blob is an HTTP error: {missing:?}"
        );

        // Keywords: set with true, cleared with null.
        let update = |update: EmailUpdate| {
            let mut set = Set::<Email>::new(&account);
            set.update(&second, update);
            client.call(set)
        };
        let keywords = || async {
            let got = client
                .call(
                    Get::<Email>::new(&account)
                        .ids([&second])
                        .properties([EmailProperty::Keywords, EmailProperty::MailboxIds]),
                )
                .await?;
            got.list.into_iter().next().context("the email is there")
        };
        let answer = update(EmailUpdate::new().set_keyword("$flagged")).await?;
        ensure!(
            answer.outcome_of_update(&second).is_done(),
            "flagged: {answer:?}"
        );
        ensure!(
            keywords().await?.has_keyword("$flagged"),
            "James flagged it"
        );
        let answer = update(
            EmailUpdate::new()
                .clear_keyword("$flagged")
                .clear_keyword("$seen"),
        )
        .await?;
        ensure!(
            answer.outcome_of_update(&second).is_done(),
            "a keyword is cleared with null: {answer:?}"
        );
        let email = keywords().await?;
        ensure!(
            !email.has_keyword("$flagged") && !email.has_keyword("$seen"),
            "James cleared both: {email:?}"
        );
        // Clearing what is not there changes nothing and is no error.
        let answer = update(EmailUpdate::new().clear_keyword("$flagged")).await?;
        println!(
            "JMAP-WIRE-NOTE clearing a keyword the email lacks: {:?}",
            answer.outcome_of_update(&second)
        );

        // Mailboxes: a label made with Mailbox/set, a move that keeps
        // it, and the whole set replaced.
        let mut set = Set::<Mailbox>::new(&account);
        let creation_id = set.create(NewMailbox::new("jmap-wire label"));
        let answer = client.call(set).await?;
        let label = answer
            .outcome_of_create(&creation_id)
            .done()
            .and_then(|mailbox| mailbox.id.clone())
            .with_context(|| format!("James made the mailbox: {answer:?}"))?;
        let answer = update(EmailUpdate::new().add_to_mailbox(&label)).await?;
        ensure!(
            answer.outcome_of_update(&second).is_done(),
            "labelled: {answer:?}"
        );
        let answer = update(EmailUpdate::new().move_between(inbox, archive)).await?;
        println!(
            "JMAP-WIRE-NOTE a move as two mailbox patches: {:?}",
            answer.outcome_of_update(&second)
        );
        if answer.outcome_of_update(&second).is_done() {
            let mut now_in = keywords()
                .await?
                .mailbox_list()
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            now_in.sort();
            let mut expected = vec![archive.to_owned(), label.clone()];
            expected.sort();
            ensure!(now_in == expected, "moved, the label kept: {now_in:?}");
        }
        // Out of its only two mailboxes and into another in one patch.
        let answer = update(
            EmailUpdate::new()
                .remove_from_mailbox(archive)
                .remove_from_mailbox(&label)
                .add_to_mailbox(inbox),
        )
        .await?;
        println!(
            "JMAP-WIRE-NOTE leaving every mailbox and joining one in the same patch: {:?}",
            answer.outcome_of_update(&second)
        );
        let answer = update(EmailUpdate::new().replace_mailboxes([trash])).await?;
        ensure!(
            answer.outcome_of_update(&second).is_done(),
            "to the trash: {answer:?}"
        );
        ensure!(
            keywords().await?.mailbox_list() == [trash],
            "in the trash alone"
        );
        // Leaving its only mailbox is refused.
        let answer = update(EmailUpdate::new().remove_from_mailbox(trash)).await?;
        println!(
            "JMAP-WIRE-NOTE leaving the only mailbox: {:?}",
            answer.outcome_of_update(&second)
        );

        // What James makes of the rest is noted, not asserted.
        let mut set = Set::<Email>::new(&account);
        let draft = set.create(
            NewEmail::new()
                .mailbox_ids([inbox])
                .keywords(["$draft"])
                .from([EmailAddress::named("Probe", MAIL_HARNESS_JMAP_ACCOUNT)])
                .to([EmailAddress::new("ada@phase2b.test")])
                .subject("jmap-wire draft")
                .text_body(NewBodyPart::text("body"))
                .body_value("body", "Created with Email/set.")
                .attachments(
                    [NewBodyPart::blob(&blob.blob_id, "message/rfc822").name("probe.eml")],
                ),
        );
        match client.call(set).await {
            Ok(answer) => {
                println!(
                    "JMAP-WIRE-NOTE Email/set create: {:?}",
                    answer.outcome_of_create(&draft)
                );
                if let SetOutcome::Done(email) = answer.outcome_of_create(&draft) {
                    ensure!(email.id.is_some(), "a created email has an id: {email:?}");
                }
            }
            Err(error) => println!("JMAP-WIRE-NOTE Email/set create: {error}"),
        }
        let mut copy = CopyMethod::<Email>::new(&account, &account);
        copy.create(EmailCopy::new(email_id).mailbox_ids([trash]));
        match client.call(copy).await {
            Ok(answer) => println!("JMAP-WIRE-NOTE Email/copy: {answer:?}"),
            Err(error) => println!("JMAP-WIRE-NOTE Email/copy: {error}"),
        }

        // Tidy up: the emails, then the mailbox.
        let mut set = Set::<Email>::new(&account);
        set.destroy([second.as_str(), email_id]);
        match client.call(set).await {
            Ok(answer) => println!(
                "JMAP-WIRE-NOTE destroying the probes: {:?} and {:?}",
                answer.outcome_of_destroy(&second),
                answer.outcome_of_destroy(email_id)
            ),
            Err(error) => println!("JMAP-WIRE-NOTE destroying the probes: {error}"),
        }
        let mut set = Set::<Mailbox>::new(&account);
        set.destroy([&label]);
        set.arguments().on_destroy_remove_emails(true);
        match client.call(set).await {
            Ok(answer) => println!(
                "JMAP-WIRE-NOTE Mailbox/set destroy with onDestroyRemoveEmails: {:?}",
                answer.outcome_of_destroy(&label)
            ),
            Err(error) => println!("JMAP-WIRE-NOTE Mailbox/set destroy: {error}"),
        }
        Ok(())
    })
}

impl James {
    /// One method call, with the account filled in: the whole response
    /// body, method errors included.
    fn raw(&self, method: &str, mut arguments: serde_json::Value) -> Result<serde_json::Value> {
        arguments["accountId"] = serde_json::json!(self.account_id);
        self.raw_request(serde_json::json!([[method, arguments, "c0"]]))
    }

    /// The response body to a request with these method calls; a
    /// request-level error (an HTTP error status with its body) is
    /// returned as `{"httpStatus": .., "body": ..}`.
    fn raw_request(&self, method_calls: serde_json::Value) -> Result<serde_json::Value> {
        let response = self
            .client
            .post(&self.api_url)
            .basic_auth(self.user, Some(self.password))
            .json(&serde_json::json!({
                "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
                "methodCalls": method_calls,
            }))
            .send()?;
        let status = response.status();
        let text = response.text()?;
        let body = serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
        Ok(if status.is_success() {
            body
        } else {
            serde_json::json!({"httpStatus": status.as_u16(), "body": body})
        })
    }
}

/// Snooze on James (#138, ADR 0011): Zmail makes a top-level "Snoozed"
/// mailbox (James sets no `snoozed` role, so Zmail finds it by name), the
/// snooze moves the email there, and waking it moves it back to the
/// Inbox without `$seen`.
#[test]
#[ignore = "requires docker compose and the Phase 2b live mail harness"]
fn snoozes_into_a_mailbox_it_makes_and_wakes_back_to_the_inbox_unread() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let _harness = DockerMailHarness::start()?;
    let store = Arc::new(LocalStore::open_ephemeral()?);
    let account_id = store.insert_account(&jmap_account())?;
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets.set_account_secret(account_id, MAIL_HARNESS_JMAP_PASSWORD)?;
    let runtime = BackgroundRuntime::start(2)?;
    let sync_service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    let subject = format!(
        "JMAP snooze probe {}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis()
    );
    submit_harness_message(&subject, "Wake me later.")?;
    let thread_id = sync_until_subject(&sync_service, &store, account_id, &subject)?;
    store.set_thread_read(thread_id, true)?;
    sync_service.sync_account_and_wait(account_id)?;

    let waiter = Builder::new_current_thread().enable_all().build()?;
    let snoozed_id = waiter.block_on(sync_service.ensure_snoozed_mailbox_and_wait(account_id))?;
    let james = James::for_account(&store, account_id)?;
    let mailboxes = james.call("Mailbox/get", serde_json::json!({}))?;
    let snoozed_server_id = mailboxes[1]["list"]
        .as_array()
        .and_then(|list| {
            list.iter()
                .find(|mailbox| mailbox["name"] == "Snoozed")
                .and_then(|mailbox| mailbox["id"].as_str())
        })
        .map(str::to_owned)
        .with_context(|| format!("James has the Snoozed mailbox: {mailboxes}"))?;

    store.thread_batch(|batch| batch.snooze_thread(thread_id, "2099-01-01T08:00:00Z"))??;
    sync_service.sync_account_and_wait(account_id)?;
    assert_eq!(
        store.snoozed_mailbox_id(account_id)?,
        Some(snoozed_id),
        "the sync keeps the folder as the Snoozed folder"
    );
    let email = james.wait_for_email("the email in the Snoozed mailbox", |email| {
        email["subject"] == subject.as_str()
            && email["mailboxIds"]
                .as_object()
                .is_some_and(|ids| ids.len() == 1 && ids.contains_key(&snoozed_server_id))
    })?;
    assert_eq!(
        store
            .snooze_wake_times(&[thread_id])?
            .get(&thread_id)
            .map(String::as_str),
        Some("2099-01-01T08:00:00Z"),
        "the snooze survives the sync that moved it"
    );

    // Its time comes.
    assert_eq!(
        store
            .wake_due_snoozes("2099-01-01T08:00:00Z", Some(account_id))?
            .len(),
        1
    );
    sync_service.sync_account_and_wait(account_id)?;
    let woken = james.wait_for_email("the email back in the Inbox", |candidate| {
        candidate["id"] == email["id"]
            && candidate["mailboxIds"]
                .as_object()
                .is_some_and(|ids| !ids.contains_key(&snoozed_server_id))
    })?;
    assert!(
        woken["keywords"].get("$seen").is_none(),
        "it came back unread: {woken}"
    );
    let back = store
        .list_threads(inbox_id(&store, account_id)?, 0..100)?
        .into_iter()
        .find(|thread| thread.subject == subject)
        .context("the email is back in the Inbox after the sync")?;
    assert_eq!(back.unread_count, 1);
    Ok(())
}
