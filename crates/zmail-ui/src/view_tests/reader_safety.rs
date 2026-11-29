//! The reader's banners (UI plan Phase 4): the remote-content notice with
//! its choices (ADR 0006) and the tiered sender-safety banners with
//! "Looks safe" and "Show details".

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use zmail_core::{
    AccountSyncSnapshot, MailboxSnapshot, MessageSnapshot, ThreadSnapshot,
    preferences::SenderWarnings,
};
use zmail_store::LocalStore;

use super::{Harness, Setup, click_on, drawn, open_workspace_with};
use crate::settings::SettingsSection;
use crate::{InitialView, WorkspaceView};

/// A one-message thread from `sender` with an optional Reply-To.
fn thread(id: &str, sender: &str, reply_to: Option<&str>, remote_content: bool) -> ThreadSnapshot {
    let at = "2026-03-24T09:00:00Z".to_owned();
    ThreadSnapshot {
        remote_thread_id: id.to_owned(),
        subject: format!("Thread {id}"),
        participants: sender.to_owned(),
        preview: "Please confirm your account".to_owned(),
        is_flagged: false,
        has_attachments: false,
        unread_count: 1,
        latest_message_at: at.clone(),
        messages: vec![MessageSnapshot {
            remote_id: format!("message-{id}"),
            identity_email: "me@example.test".to_owned(),
            sender: sender.to_owned(),
            reply_to: reply_to.map(str::to_owned),
            recipients: "me@example.test".to_owned(),
            subject: format!("Thread {id}"),
            body_preview: "Please confirm your account".to_owned(),
            body_text: Some("Please confirm your account".to_owned()),
            sanitized_html: None,
            raw_html: None,
            has_remote_content: remote_content,
            is_read: false,
            is_flagged: false,
            received_at: at,
            attachments: Vec::new(),
            headers: zmail_core::MessageHeaders {
                captured: true,
                ..Default::default()
            },
        }],
    }
}

/// `thread` with its messages confirmed by the user's mail server: a
/// trusted `Authentication-Results` with a DMARC pass for `domain`.
fn confirmed(mut thread: ThreadSnapshot, domain: &str) -> ThreadSnapshot {
    with_checks(
        &mut thread,
        &format!(
            "mx.example.test; spf=pass smtp.mailfrom={domain}; dmarc=pass header.from={domain}"
        ),
    );
    thread
}

/// Sets every message's stored `Authentication-Results`.
fn with_checks(thread: &mut ThreadSnapshot, field: &str) {
    for message in &mut thread.messages {
        message.headers.authentication_results = Some(field.to_owned());
    }
}

fn seed(store: &LocalStore, thread: ThreadSnapshot) {
    let account_id = store.list_accounts().expect("the accounts load")[0].id;
    store
        .replace_account_snapshot(
            account_id,
            &AccountSyncSnapshot {
                checkpoint: "test".to_owned(),
                detail: "test".to_owned(),
                identities: None,
                mailboxes: vec![MailboxSnapshot {
                    name: "Inbox".to_owned(),
                    role: Some("inbox".to_owned()),
                    threads: vec![thread],
                    ..Default::default()
                }],
            },
        )
        .expect("the mail is stored");
}

/// The only Inbox thread and its message id.
fn only_thread(harness: &Harness) -> (i64, i64) {
    let store = &harness.store;
    let account_id = store.list_accounts().expect("the accounts load")[0].id;
    let inbox = store
        .mailbox_id_by_role(account_id, "inbox")
        .expect("the lookup works")
        .expect("an inbox");
    let thread_id = store.list_threads(inbox, 0..10).expect("the threads load")[0].id;
    let thread = store
        .thread_view(thread_id)
        .expect("the thread loads")
        .expect("the thread exists");
    (thread_id, thread.messages[0].id)
}

fn open_thread(
    cx: &mut TestAppContext,
    thread: ThreadSnapshot,
) -> (Entity<WorkspaceView>, &mut VisualTestContext, Harness) {
    open_workspace_with(
        cx,
        Setup::Account,
        |harness| InitialView::Thread(only_thread(harness).0),
        move |store| seed(store, thread),
    )
}

/// The id of the conversation the reader shows.
fn reader_thread(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> Option<i64> {
    cx.read_entity(view, |view, cx| {
        view.reader
            .read(cx)
            .state()
            .thread
            .as_ref()
            .map(|thread| thread.id)
    })
}

#[gpui::test]
fn a_lookalike_sender_shows_a_danger_banner_until_looks_safe(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_thread(
        cx,
        thread(
            "lookalike",
            "PayPal <security@paypa1.com>",
            Some("evil@evil.example"),
            true,
        ),
    );
    let (thread_id, message_id) = only_thread(&harness);
    assert_eq!(reader_thread(&view, cx), Some(thread_id));

    assert!(drawn(format!("remote-content-{message_id}"), cx));
    assert!(drawn(format!("sender-safety-{message_id}"), cx));
    // The evidence stays hidden until asked for.
    assert!(!drawn(format!("sender-safety-{message_id}-details"), cx));
    click_on(format!("sender-safety-{message_id}-toggle-details"), cx);
    assert!(drawn(format!("sender-safety-{message_id}-details"), cx));

    click_on(format!("sender-safety-dismiss-{message_id}"), cx);
    assert!(!drawn(format!("sender-safety-{message_id}"), cx));
    // Only the sender warning goes; the remote-content notice stays.
    assert!(drawn(format!("remote-content-{message_id}"), cx));
    let thread = harness
        .store
        .thread_view(thread_id)
        .expect("the thread loads")
        .expect("the thread exists");
    assert!(thread.messages[0].sender_warning_dismissed);
}

#[gpui::test]
fn remote_content_loads_per_message_or_always_for_the_sender(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_thread(
        cx,
        confirmed(
            thread("remote", "News <news@example.test>", None, true),
            "example.test",
        ),
    );
    let (_, message_id) = only_thread(&harness);
    let remote_state = |cx: &mut VisualTestContext| {
        cx.read_entity(&view, |view, cx| {
            let reader = view.reader.read(cx);
            let state = reader.state();
            let message = &state.thread.as_ref().expect("a thread").messages[0];
            crate::reader::remote_content_state_for_test(
                message,
                state.remote_content_messages.contains(&message.id),
            )
        })
    };
    let sender_allowed = |harness: &Harness| {
        let account_id = harness.store.list_accounts().expect("the accounts load")[0].id;
        harness
            .store
            .remote_content_allowed_for_sender(account_id, "news@example.test")
            .expect("the choice loads")
    };

    // Blocked by default, with both choices offered.
    assert_eq!(remote_state(cx), Some("blocked"));
    assert!(drawn(format!("remote-content-load-{message_id}"), cx));
    assert!(drawn(format!("remote-content-always-{message_id}"), cx));

    // Load remote content: this message, this session, nothing stored.
    click_on(format!("remote-content-load-{message_id}"), cx);
    assert_eq!(remote_state(cx), Some("message"));
    assert!(!drawn(format!("remote-content-load-{message_id}"), cx));
    assert!(drawn(format!("remote-content-always-{message_id}"), cx));
    assert!(!sender_allowed(&harness));

    // Always for this sender: stored per account and address.
    click_on(format!("remote-content-always-{message_id}"), cx);
    assert_eq!(remote_state(cx), Some("sender"));
    assert!(sender_allowed(&harness));
    assert!(drawn(format!("remote-content-block-{message_id}"), cx));

    // Block undoes both.
    click_on(format!("remote-content-block-{message_id}"), cx);
    assert_eq!(remote_state(cx), Some("blocked"));
    assert!(!sender_allowed(&harness));
    assert!(drawn(format!("remote-content-load-{message_id}"), cx));
}

#[gpui::test]
fn privacy_lists_always_allowed_senders_and_removes_them(cx: &mut TestAppContext) {
    let (_view, cx, harness) = open_thread(
        cx,
        confirmed(
            thread("remote", "News <news@example.test>", None, true),
            "example.test",
        ),
    );
    let (_, message_id) = only_thread(&harness);
    let account_id = harness.store.list_accounts().expect("the accounts load")[0].id;

    // Nobody is always allowed yet: Privacy says so.
    cx.update(|_, cx| crate::settings::open(Some(SettingsSection::Privacy), cx));
    cx.run_until_parked();
    let (root, mut window_cx) = super::settings::settings_window(cx);
    let privacy = root.read_with(&window_cx, |root, _| root.privacy().clone());
    let listed = |window_cx: &mut VisualTestContext| {
        privacy.read_with(window_cx, |privacy, _| {
            privacy
                .allowed_senders()
                .iter()
                .map(|sender| (sender.account_id, sender.address.clone()))
                .collect::<Vec<_>>()
        })
    };
    assert!(listed(&mut window_cx).is_empty());
    assert!(window_cx.debug_bounds("allowed-senders-empty").is_some());

    // Always for this sender in the main window: the open section picks
    // it up on its next refresh.
    click_on(format!("remote-content-always-{message_id}"), cx);
    root.update(&mut window_cx, |root, cx| root.refresh(cx));
    window_cx.run_until_parked();
    assert_eq!(
        listed(&mut window_cx),
        vec![(account_id, "news@example.test".to_owned())]
    );
    assert!(window_cx.debug_bounds("allowed-senders-empty").is_none());

    // Remove: stored no more, the list is empty again, and the reader
    // shows the message blocked with both choices back.
    click_on(
        format!("allowed-sender-remove-{account_id}-news@example.test"),
        &mut window_cx,
    );
    cx.run_until_parked();
    assert!(
        !harness
            .store
            .remote_content_allowed_for_sender(account_id, "news@example.test")
            .expect("the choice loads")
    );
    assert!(listed(&mut window_cx).is_empty());
    assert!(window_cx.debug_bounds("allowed-senders-empty").is_some());
    assert!(
        root.read_with(&window_cx, |root, cx| root.toast_messages(cx))
            .contains(&"Remote content from news@example.test is blocked again.".to_owned())
    );
    assert!(drawn(format!("remote-content-load-{message_id}"), cx));
    assert!(drawn(format!("remote-content-always-{message_id}"), cx));
}

#[gpui::test]
fn a_suspect_sender_is_never_trusted_for_remote_content(cx: &mut TestAppContext) {
    // A look-alike domain (Danger): only this message's content can load,
    // even after Looks safe.
    let (_view, cx, harness) = open_thread(
        cx,
        thread("lookalike", "PayPal <security@paypa1.com>", None, true),
    );
    let (_, message_id) = only_thread(&harness);
    assert!(drawn(format!("sender-safety-{message_id}"), cx));
    assert!(drawn(format!("remote-content-load-{message_id}"), cx));
    assert!(!drawn(format!("remote-content-always-{message_id}"), cx));
    click_on(format!("sender-safety-dismiss-{message_id}"), cx);
    assert!(!drawn(format!("remote-content-always-{message_id}"), cx));
    click_on(format!("remote-content-load-{message_id}"), cx);
    assert!(drawn(format!("remote-content-{message_id}"), cx));
    assert!(!drawn(format!("remote-content-always-{message_id}"), cx));
}

#[gpui::test]
fn a_reply_to_elsewhere_is_not_trusted_for_remote_content(cx: &mut TestAppContext) {
    // Caution: the same.
    let (_view, cx, harness) = open_thread(
        cx,
        thread(
            "reply-to",
            "Billing <billing@example.test>",
            Some("collect@elsewhere.example"),
            true,
        ),
    );
    let (_, message_id) = only_thread(&harness);
    assert!(drawn(format!("remote-content-load-{message_id}"), cx));
    assert!(!drawn(format!("remote-content-always-{message_id}"), cx));
}

#[gpui::test]
fn an_info_warning_still_offers_always_for_this_sender(cx: &mut TestAppContext) {
    let (_view, cx, harness) = open_thread(
        cx,
        confirmed(
            thread(
                "info",
                "Kai Santos <kai@example.test>",
                Some("replies@news.example.test"),
                true,
            ),
            "example.test",
        ),
    );
    let (_, message_id) = only_thread(&harness);
    assert!(drawn(format!("remote-content-always-{message_id}"), cx));
}

/// The remote-content state and notice of the reader's only message.
fn remote_notice(
    view: &Entity<WorkspaceView>,
    cx: &mut VisualTestContext,
) -> (Option<&'static str>, String) {
    cx.read_entity(view, |view, cx| {
        let reader = view.reader.read(cx);
        let state = reader.state();
        let message = &state.thread.as_ref().expect("a thread").messages[0];
        let allowed = state.remote_content_messages.contains(&message.id);
        (
            crate::reader::remote_content_state_for_test(message, allowed),
            crate::reader::remote_content_notice_for_test(reader, message).unwrap_or_default(),
        )
    })
}

#[gpui::test]
fn an_unconfirmed_sender_is_never_always_allowed(cx: &mut TestAppContext) {
    // No Authentication-Results, and the sender already always allowed
    // (chosen on another message): this one stays blocked and says why,
    // and Always for this sender is not offered.
    let (view, cx, harness) = open_workspace_with(
        cx,
        Setup::Account,
        |harness| InitialView::Thread(only_thread(harness).0),
        move |store| {
            seed(
                store,
                thread("unchecked", "News <news@example.test>", None, true),
            );
            let account_id = store.list_accounts().expect("the accounts load")[0].id;
            let inbox = store
                .mailbox_id_by_role(account_id, "inbox")
                .expect("the lookup works")
                .expect("an inbox");
            let thread_id = store.list_threads(inbox, 0..10).expect("the threads load")[0].id;
            let message_id = store
                .thread_view(thread_id)
                .expect("the thread loads")
                .expect("the thread exists")
                .messages[0]
                .id;
            store
                .set_remote_content_for_message_sender(message_id, true)
                .expect("the choice stores");
        },
    );
    let (_, message_id) = only_thread(&harness);
    assert_eq!(
        remote_notice(&view, cx),
        (
            Some("blocked"),
            "Remote content is blocked in this message to protect your privacy. The sender isn't confirmed, so it can be loaded for this message only.".to_owned()
        )
    );
    assert!(drawn(format!("remote-content-load-{message_id}"), cx));
    assert!(!drawn(format!("remote-content-always-{message_id}"), cx));
    click_on(format!("remote-content-load-{message_id}"), cx);
    assert_eq!(remote_notice(&view, cx).0, Some("message"));
    assert!(!drawn(format!("remote-content-always-{message_id}"), cx));
}

#[gpui::test]
fn a_confirmed_sender_gets_the_usual_notice(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_thread(
        cx,
        confirmed(
            thread("checked", "News <news@example.test>", None, true),
            "example.test",
        ),
    );
    assert_eq!(
        remote_notice(&view, cx),
        (
            Some("blocked"),
            "Remote content is blocked in this message to protect your privacy.".to_owned()
        )
    );
}

#[gpui::test]
fn a_dmarc_fail_shows_a_caution_banner_even_with_fewer_warnings(cx: &mut TestAppContext) {
    let mut failed = thread("dmarc", "Bank <alerts@bank.example>", None, true);
    with_checks(
        &mut failed,
        "mx.example.test; spf=fail smtp.mailfrom=evil.example; dmarc=fail header.from=bank.example",
    );
    let (_view, cx, harness) = open_thread_at(cx, failed, SenderWarnings::Fewer);
    let (_, message_id) = only_thread(&harness);
    assert!(drawn(format!("sender-safety-{message_id}"), cx));
    // A sender the server could not confirm is never always allowed,
    // even after Looks safe.
    assert!(!drawn(format!("remote-content-always-{message_id}"), cx));
    click_on(format!("sender-safety-dismiss-{message_id}"), cx);
    assert!(!drawn(format!("sender-safety-{message_id}"), cx));
    assert!(!drawn(format!("remote-content-always-{message_id}"), cx));
}

#[gpui::test]
fn a_safe_sender_without_remote_content_shows_no_banners(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_thread(
        cx,
        thread("plain", "Kai Santos <kai@example.test>", None, false),
    );
    let (thread_id, message_id) = only_thread(&harness);
    assert_eq!(reader_thread(&view, cx), Some(thread_id));
    assert!(!drawn(format!("remote-content-{message_id}"), cx));
    assert!(!drawn(format!("sender-safety-{message_id}"), cx));
}

#[gpui::test]
fn a_reply_to_on_another_domain_shows_a_caution_banner(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_thread(
        cx,
        thread(
            "reply-to",
            "Billing <billing@example.test>",
            Some("collect@elsewhere.example"),
            false,
        ),
    );
    let (thread_id, message_id) = only_thread(&harness);
    assert_eq!(reader_thread(&view, cx), Some(thread_id));
    assert!(drawn(format!("sender-safety-{message_id}"), cx));
}

/// Like [`open_thread`], with the sender-warning level saved first.
fn open_thread_at(
    cx: &mut TestAppContext,
    thread: ThreadSnapshot,
    level: SenderWarnings,
) -> (Entity<WorkspaceView>, &mut VisualTestContext, Harness) {
    open_workspace_with(
        cx,
        Setup::Account,
        |harness| InitialView::Thread(only_thread(harness).0),
        move |store| {
            seed(store, thread);
            store
                .update_ui_preferences(|preferences| preferences.sender_warnings = level)
                .expect("the preferences save");
        },
    )
}

#[gpui::test]
fn fewer_warnings_hides_an_info_banner_live(cx: &mut TestAppContext) {
    // Replies go to a subdomain of the sender's own domain: Info.
    let (_view, cx, harness) = open_thread_at(
        cx,
        thread(
            "info",
            "Kai Santos <kai@example.test>",
            Some("replies@news.example.test"),
            false,
        ),
        SenderWarnings::Standard,
    );
    let (_, message_id) = only_thread(&harness);
    assert!(drawn(format!("sender-safety-{message_id}"), cx));

    // Settings → Privacy → Fewer Warnings: the banner goes at once.
    cx.update(|_, cx| crate::settings::open(Some(SettingsSection::Privacy), cx));
    cx.run_until_parked();
    let (root, mut window_cx) = super::settings::settings_window(cx);
    let select = root.read_with(&window_cx, |root, cx| {
        root.privacy().read(cx).sender_warnings().clone()
    });
    select.update(&mut window_cx, |select, cx| select.pick(1, cx));
    window_cx.run_until_parked();
    cx.run_until_parked();
    assert_eq!(
        harness
            .store
            .ui_preferences()
            .expect("the preferences load")
            .sender_warnings,
        SenderWarnings::Fewer
    );
    assert!(!drawn(format!("sender-safety-{message_id}"), cx));
}

#[gpui::test]
fn fewer_warnings_still_shows_a_caution_banner(cx: &mut TestAppContext) {
    // Replies go to an unrelated domain: Caution, which always shows.
    let (_view, cx, harness) = open_thread_at(
        cx,
        thread(
            "caution",
            "Kai Santos <kai@example.test>",
            Some("billing@unrelated.example"),
            false,
        ),
        SenderWarnings::Fewer,
    );
    let (_, message_id) = only_thread(&harness);
    assert!(drawn(format!("sender-safety-{message_id}"), cx));
}

/// `thread` with an HTML body: a newsletter whose remote images include
/// `pixels` tracking pixels.
fn with_html(mut thread: ThreadSnapshot, pixels: usize) -> ThreadSnapshot {
    let mut html = String::from(
        "<p>This week's news</p><img src=\"https://news.example.test/logo.png\" width=\"200\" alt=\"News\">",
    );
    for pixel in 0..pixels {
        html.push_str(&format!(
            "<img src=\"https://news.example.test/open/{pixel}.gif\" width=\"1\" height=\"1\">"
        ));
    }
    for message in &mut thread.messages {
        message.body_text = None;
        message.raw_html = Some(html.clone());
        message.sanitized_html = Some(html.clone());
    }
    thread
}

#[gpui::test]
fn the_notice_counts_images_that_look_like_trackers(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_thread(
        cx,
        with_html(
            confirmed(
                thread("trackers", "News <news@example.test>", None, true),
                "example.test",
            ),
            2,
        ),
    );
    assert_eq!(
        remote_notice(&view, cx),
        (
            Some("blocked"),
            "Remote content is blocked in this message to protect your privacy, including 2 images that look like trackers.".to_owned()
        )
    );
}

#[gpui::test]
fn one_tracker_reads_in_the_singular(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_thread(
        cx,
        with_html(thread("tracker", "News <news@example.test>", None, true), 1),
    );
    // An unconfirmed sender's notice keeps its second sentence.
    assert_eq!(
        remote_notice(&view, cx),
        (
            Some("blocked"),
            "Remote content is blocked in this message to protect your privacy, including 1 image that looks like a tracker. The sender isn't confirmed, so it can be loaded for this message only.".to_owned()
        )
    );
    // Loading remote content loads the tracker too, and the notice still
    // says it is there.
    let (_, message_id) = only_thread(&harness);
    click_on(format!("remote-content-load-{message_id}"), cx);
    assert_eq!(
        remote_notice(&view, cx),
        (
            Some("message"),
            "Remote content is allowed in this message until Zmail quits, including 1 image that looks like a tracker.".to_owned()
        )
    );
}

#[gpui::test]
fn no_trackers_leave_the_notice_as_it_was(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_thread(
        cx,
        with_html(
            confirmed(
                thread("no-trackers", "News <news@example.test>", None, true),
                "example.test",
            ),
            0,
        ),
    );
    assert_eq!(
        remote_notice(&view, cx),
        (
            Some("blocked"),
            "Remote content is blocked in this message to protect your privacy.".to_owned()
        )
    );
}

#[gpui::test]
fn an_always_allowed_sender_hears_about_trackers_too(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_thread(
        cx,
        with_html(
            confirmed(
                thread("always", "News <news@example.test>", None, true),
                "example.test",
            ),
            3,
        ),
    );
    let (_, message_id) = only_thread(&harness);
    click_on(format!("remote-content-always-{message_id}"), cx);
    assert_eq!(
        remote_notice(&view, cx),
        (
            Some("sender"),
            "Remote content from news@example.test is always allowed, including 3 images that look like trackers.".to_owned()
        )
    );
}
