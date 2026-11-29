//! Unsubscribing from a mailing list in the reader (#138): the header's
//! Unsubscribe button, the message menu and the Message menu's command
//! open a confirmation that names the list and how the request goes; a
//! one-click request is sent only after it and its result is shown, an
//! email opens in a compose window for the user to send, and a web page
//! is only shown to copy. Nothing opens in a browser.

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use zmail_core::{AccountSyncSnapshot, MailboxSnapshot, MessageSnapshot, ThreadSnapshot};
use zmail_security::unsubscribe::{OneClickOutcome, UnsubscribeMethod};
use zmail_store::LocalStore;

use super::{Harness, Setup, click, drawn, open_workspace_with};
use crate::reader::UnsubscribeStep;
use crate::{InitialView, WorkspaceView};

const SENDER: &str = "Example News <news@news.example.test>";
const CONFIRMED: &str = "mx.example.test; dkim=pass header.d=news.example.test; dmarc=pass header.from=news.example.test";

/// A one-message newsletter thread with these list fields, its sender
/// confirmed by the user's mail server when `confirmed`.
fn newsletter(
    list_unsubscribe: Option<&str>,
    post: Option<&str>,
    confirmed: bool,
) -> ThreadSnapshot {
    let at = "2026-03-24T09:00:00Z".to_owned();
    ThreadSnapshot {
        remote_thread_id: "news".to_owned(),
        subject: "This week".to_owned(),
        participants: SENDER.to_owned(),
        preview: "The news this week".to_owned(),
        is_flagged: false,
        has_attachments: false,
        unread_count: 1,
        latest_message_at: at.clone(),
        messages: vec![MessageSnapshot {
            remote_id: "message-news".to_owned(),
            identity_email: "me@example.test".to_owned(),
            sender: SENDER.to_owned(),
            reply_to: None,
            recipients: "me@example.test".to_owned(),
            subject: "This week".to_owned(),
            body_preview: "The news this week".to_owned(),
            body_text: Some("The news this week".to_owned()),
            sanitized_html: None,
            raw_html: None,
            has_remote_content: false,
            is_read: false,
            is_flagged: false,
            received_at: at,
            attachments: Vec::new(),
            headers: zmail_core::MessageHeaders {
                captured: true,
                list_unsubscribe: list_unsubscribe.map(str::to_owned),
                list_unsubscribe_post: post.map(str::to_owned),
                authentication_results: confirmed.then(|| CONFIRMED.to_owned()),
                ..Default::default()
            },
        }],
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

fn only_thread(harness: &Harness) -> i64 {
    let store = &harness.store;
    let account_id = store.list_accounts().expect("the accounts load")[0].id;
    let inbox = store
        .mailbox_id_by_role(account_id, "inbox")
        .expect("the lookup works")
        .expect("an inbox");
    store.list_threads(inbox, 0..10).expect("the threads load")[0].id
}

fn open(
    cx: &mut TestAppContext,
    thread: ThreadSnapshot,
) -> (Entity<WorkspaceView>, &mut VisualTestContext, Harness) {
    open_workspace_with(
        cx,
        Setup::Account,
        |harness| InitialView::Thread(only_thread(harness)),
        move |store| seed(store, thread),
    )
}

/// What the open confirmation shows: its title, explanation, caution and
/// the step it is at.
#[derive(Debug, Clone, PartialEq)]
struct Shown {
    title: String,
    explanation: String,
    caution: Option<String>,
    method: UnsubscribeMethod,
    step: UnsubscribeStep,
}

fn shown(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> Option<Shown> {
    cx.read_entity(view, |view, cx| {
        view.reader
            .read(cx)
            .unsubscribe_prompt()
            .map(|prompt| Shown {
                title: prompt.offer.title(),
                explanation: prompt.offer.explanation(),
                caution: prompt.offer.caution(),
                method: prompt.offer.method.clone(),
                step: prompt.step.clone(),
            })
    })
}

fn can_unsubscribe(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> bool {
    cx.read_entity(view, |view, cx| view.reader.read(cx).can_unsubscribe())
}

/// Runs the windows until `done`, while the sync runtime answers.
fn settle_until(cx: &mut VisualTestContext, mut done: impl FnMut(&mut VisualTestContext) -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "timed out");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[gpui::test]
fn mail_without_list_fields_offers_no_unsubscribe(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open(cx, newsletter(None, None, true));
    assert!(!can_unsubscribe(&view, cx));
    assert!(!drawn("reader-unsubscribe-0".to_owned(), cx));
}

#[gpui::test]
fn an_http_address_alone_offers_no_unsubscribe(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open(
        cx,
        newsletter(Some("<http://lists.example.test/u>"), None, true),
    );
    assert!(!can_unsubscribe(&view, cx));
    assert!(!drawn("reader-unsubscribe-0".to_owned(), cx));
}

#[gpui::test]
fn a_one_click_request_is_sent_only_after_asking(cx: &mut TestAppContext) {
    // The list's address is on the loopback network, so the real request
    // is refused before anything connects: the result says so.
    let (view, cx, _harness) = open(
        cx,
        newsletter(
            Some("<mailto:leave@news.example.test>, <https://127.0.0.1/u/abc>"),
            Some("List-Unsubscribe=One-Click"),
            true,
        ),
    );
    assert!(can_unsubscribe(&view, cx));
    assert!(drawn("reader-unsubscribe-0".to_owned(), cx));
    assert_eq!(shown(&view, cx), None);

    click("reader-unsubscribe-0", cx);
    let asked = shown(&view, cx).expect("the confirmation opens");
    assert_eq!(asked.title, "Unsubscribe from news.example.test?");
    assert!(
        asked.explanation.contains("to 127.0.0.1 as a web request"),
        "{}",
        asked.explanation
    );
    assert_eq!(asked.caution, None);
    assert_eq!(asked.step, UnsubscribeStep::Asking);
    assert!(matches!(asked.method, UnsubscribeMethod::OneClick { .. }));
    assert!(drawn("reader-unsubscribe-dialog".to_owned(), cx));
    assert!(drawn("reader-unsubscribe-target".to_owned(), cx));

    // Cancel sends nothing.
    click("reader-unsubscribe-cancel", cx);
    assert_eq!(shown(&view, cx), None);

    click("reader-unsubscribe-0", cx);
    // The request runs on the sync service's own runtime thread, whose
    // answer wakes the window's task from there.
    cx.executor().allow_parking();
    click("reader-unsubscribe-confirm", cx);
    settle_until(cx, |cx| {
        matches!(
            shown(&view, cx).map(|shown| shown.step),
            Some(UnsubscribeStep::Done(_))
        )
    });
    assert_eq!(
        shown(&view, cx).map(|shown| shown.step),
        Some(UnsubscribeStep::Done(OneClickOutcome::LocalAddress {
            host: "127.0.0.1".to_owned()
        }))
    );
    assert!(drawn("reader-unsubscribe-result".to_owned(), cx));
    assert!(!drawn("reader-unsubscribe-confirm".to_owned(), cx));
    assert_eq!(cx.opened_url(), None, "nothing opens in a browser");
    click("reader-unsubscribe-close", cx);
    assert_eq!(shown(&view, cx), None);
}

#[gpui::test]
fn an_email_unsubscribe_opens_a_filled_message_to_send(cx: &mut TestAppContext) {
    // One-click is offered, but the sender isn't confirmed: the email.
    let (view, cx, harness) = open(
        cx,
        newsletter(
            Some(
                "<mailto:leave@news.example.test?subject=unsubscribe&cc=boss@example.test>, <https://lists.example.test/u/abc>",
            ),
            Some("List-Unsubscribe=One-Click"),
            false,
        ),
    );
    click("reader-unsubscribe-0", cx);
    let asked = shown(&view, cx).expect("the confirmation opens");
    assert!(matches!(asked.method, UnsubscribeMethod::Email { .. }));
    assert!(
        asked
            .explanation
            .contains("open a new email to leave@news.example.test"),
        "{}",
        asked.explanation
    );
    assert!(
        asked.caution.is_some(),
        "an unconfirmed sender is cautioned about"
    );
    assert!(drawn("reader-unsubscribe-caution".to_owned(), cx));
    assert!(cx.read_entity(&view, |view, _| view.compose_windows.is_empty()));

    click("reader-unsubscribe-confirm", cx);
    assert_eq!(shown(&view, cx), None);
    let (compose, _) = super::compose_window(&view, cx);
    let draft_id = cx
        .read_entity(&compose, |compose, _| compose.draft_id())
        .expect("the compose window has a draft");
    let draft = harness
        .store
        .draft_detail(draft_id)
        .expect("the draft loads")
        .expect("the draft exists");
    assert_eq!(draft.to, ["leave@news.example.test"]);
    assert!(draft.cc.is_empty(), "never a Cc the list asked for");
    assert_eq!(draft.subject, "unsubscribe");
    assert_eq!(draft.identity_email, "me@example.test");
    // Nothing is sent until the user sends it.
    assert!(
        harness
            .store
            .list_outbox_jobs(None)
            .expect("the outbox loads")
            .is_empty()
    );
    assert_eq!(cx.opened_url(), None);
}

#[gpui::test]
fn a_web_page_is_only_shown_to_copy(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open(
        cx,
        newsletter(Some("<https://lists.example.test/u/abc>"), None, true),
    );
    click("reader-unsubscribe-0", cx);
    let asked = shown(&view, cx).expect("the confirmation opens");
    assert!(matches!(asked.method, UnsubscribeMethod::WebPage { .. }));
    assert!(
        asked
            .explanation
            .starts_with("This list doesn't take one-click unsubscribe requests."),
        "{}",
        asked.explanation
    );
    assert!(!drawn("reader-unsubscribe-confirm".to_owned(), cx));
    click("reader-unsubscribe-copy", cx);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("https://lists.example.test/u/abc".to_owned())
    );
    assert_eq!(cx.opened_url(), None, "the page is never opened");
    click("reader-unsubscribe-close", cx);
    assert_eq!(shown(&view, cx), None);
}

#[gpui::test]
fn the_message_menu_command_asks_too(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open(
        cx,
        newsletter(Some("<mailto:leave@news.example.test>"), None, true),
    );
    cx.dispatch_action(crate::actions::Unsubscribe);
    cx.run_until_parked();
    let asked = shown(&view, cx).expect("the command opens the confirmation");
    assert_eq!(asked.title, "Unsubscribe from news.example.test?");
    assert!(cx.read_entity(&view, |view, _| view.compose_windows.is_empty()));
}
