//! Background work that fails or stops short says so: a message body that
//! could not be downloaded, a conversation with more still to download,
//! and a server search that could not run.

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};

use super::{Setup, click, focus, open_workspace, search_input, selected_thread};
use crate::WorkspaceView;
use crate::reader::banners::download_failed_sentence;
use crate::search::SearchScopeState;
use crate::workspace::BodyDownloadOutcome;
use zmail_setup::accounts::DownloadFailure;

fn download_failed_shown(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> bool {
    download_failure_shown(view, cx).is_some()
}

/// The kind of failure the reader's download-failed banner is for, if it
/// shows one.
fn download_failure_shown(
    view: &Entity<WorkspaceView>,
    cx: &mut VisualTestContext,
) -> Option<DownloadFailure> {
    cx.read_entity(view, |view, cx| {
        view.reader.read(cx).state().download_failed
    })
}

#[gpui::test]
fn a_failed_body_download_says_so_with_retry(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);
    let thread_id = selected_thread(&view, cx).expect("a conversation is open");
    view.update(cx, |view, cx| {
        view.body_download_finished(
            thread_id,
            BodyDownloadOutcome::Failed(DownloadFailure::Unreachable),
            cx,
        )
    });
    cx.run_until_parked();
    assert!(download_failed_shown(&view, cx));
    assert!(cx.debug_bounds("reader-download-retry").is_some());

    // Another conversation has no such banner.
    let other = harness.threads[1];
    let mailbox_id = harness.inbox_id.expect("an inbox");
    view.update(cx, |view, cx| view.show_thread(other, mailbox_id, cx));
    cx.run_until_parked();
    assert!(!download_failed_shown(&view, cx));

    // Back on it, Retry tries again (here the bodies are stored, so it
    // has nothing to fetch) and the banner goes.
    view.update(cx, |view, cx| view.show_thread(thread_id, mailbox_id, cx));
    cx.run_until_parked();
    assert!(download_failed_shown(&view, cx));
    click("reader-download-retry", cx);
    assert!(!download_failed_shown(&view, cx));

    // A download that works clears it too.
    view.update(cx, |view, cx| {
        view.body_download_finished(
            thread_id,
            BodyDownloadOutcome::Failed(DownloadFailure::Unreachable),
            cx,
        );
        view.body_download_finished(thread_id, BodyDownloadOutcome::Downloaded, cx);
    });
    cx.run_until_parked();
    assert!(!download_failed_shown(&view, cx));
}

/// Issue #718: the banner says what can fix the failure, by its kind, and
/// the reader shows the kind the last download of that conversation hit.
#[gpui::test]
fn a_failed_body_download_says_what_can_fix_it(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_workspace(cx, Setup::Mail);
    let thread_id = selected_thread(&view, cx).expect("a conversation is open");
    for failure in [
        DownloadFailure::Keys,
        DownloadFailure::SignIn,
        DownloadFailure::Unreachable,
        DownloadFailure::Other,
    ] {
        view.update(cx, |view, cx| {
            view.body_download_finished(thread_id, BodyDownloadOutcome::Failed(failure), cx)
        });
        cx.run_until_parked();
        assert_eq!(download_failure_shown(&view, cx), Some(failure));
        assert!(cx.debug_bounds("reader-download-retry").is_some());
    }
}

/// Issue #718: a key failure points at the account's status, which names
/// the key and why, not at the connection.
#[test]
fn a_key_failure_points_at_the_account_status() {
    assert_eq!(
        download_failed_sentence(DownloadFailure::Keys),
        "Zmail is showing the preview it has. It couldn't unlock this account's keys: \
         Settings → Accounts says which, and why."
    );
}

/// Issue #718: a network failure points at the connection.
#[test]
fn a_network_failure_points_at_the_connection() {
    assert_eq!(
        download_failed_sentence(DownloadFailure::Unreachable),
        "Zmail is showing the preview it has. Check your connection, then try again."
    );
}

/// Issue #718: a refused or ended sign-in points at signing in again.
#[test]
fn a_sign_in_failure_points_at_signing_in_again() {
    assert_eq!(
        download_failed_sentence(DownloadFailure::SignIn),
        "Zmail is showing the preview it has. Sign in to this account again in Settings → \
         Accounts, then try again."
    );
}

/// Issue #718: any other failure says only to try again, blaming nothing.
#[test]
fn any_other_failure_gets_a_neutral_line() {
    let sentence = download_failed_sentence(DownloadFailure::Other);
    assert_eq!(
        sentence,
        "Zmail is showing the preview it has. Try again in a moment."
    );
    assert!(!sentence.contains("connection"));
}

fn more_to_download_shown(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> bool {
    cx.read_entity(view, |view, cx| {
        view.reader.read(cx).state().more_to_download
    })
}

/// Issue #641: a download that stopped at its batch budget (Proton
/// hydrates up to 256 MiB of encrypted mail at a time) leaves messages
/// showing their previews. The reader says there is more to download,
/// rather than looking finished, and Download More fetches the rest.
#[gpui::test]
fn a_conversation_with_more_to_download_says_so(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);
    let thread_id = selected_thread(&view, cx).expect("a conversation is open");
    view.update(cx, |view, cx| {
        view.body_download_finished(thread_id, BodyDownloadOutcome::MoreToDownload, cx)
    });
    cx.run_until_parked();
    assert!(more_to_download_shown(&view, cx));
    assert!(!download_failed_shown(&view, cx), "nothing failed");
    assert!(cx.debug_bounds("reader-download-more").is_some());

    // Another conversation has no such banner.
    let other = harness.threads[1];
    let mailbox_id = harness.inbox_id.expect("an inbox");
    view.update(cx, |view, cx| view.show_thread(other, mailbox_id, cx));
    cx.run_until_parked();
    assert!(!more_to_download_shown(&view, cx));

    // Back on it, Download More fetches the rest (here the bodies are
    // stored, so it has nothing to fetch) and the banner goes.
    view.update(cx, |view, cx| view.show_thread(thread_id, mailbox_id, cx));
    cx.run_until_parked();
    assert!(more_to_download_shown(&view, cx));
    click("reader-download-more", cx);
    assert!(!more_to_download_shown(&view, cx));

    // A download that fetched the rest clears it, and one that failed
    // says that instead.
    view.update(cx, |view, cx| {
        view.body_download_finished(thread_id, BodyDownloadOutcome::MoreToDownload, cx);
        view.body_download_finished(thread_id, BodyDownloadOutcome::Downloaded, cx);
    });
    cx.run_until_parked();
    assert!(!more_to_download_shown(&view, cx));
    view.update(cx, |view, cx| {
        view.body_download_finished(thread_id, BodyDownloadOutcome::MoreToDownload, cx);
        view.body_download_finished(
            thread_id,
            BodyDownloadOutcome::Failed(DownloadFailure::Unreachable),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(!more_to_download_shown(&view, cx));
    assert!(download_failed_shown(&view, cx));
}

fn search_scope(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> SearchScopeState {
    cx.read_entity(view, |view, cx| {
        view.message_list.read(cx).state().search_scope.clone()
    })
}

#[gpui::test]
fn a_failed_server_search_says_results_may_be_incomplete(cx: &mut TestAppContext) {
    let (view, cx, _harness) = open_workspace(cx, Setup::Account);
    let search = search_input(&view, cx);
    focus(&search, cx);
    cx.simulate_input("invoice");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    // The account's server search fails (offline, say).
    view.update(cx, |view, cx| {
        let generation = view.search_context.generation;
        view.search_context.servers_pending = 1;
        view.server_search_finished(generation, "Work".to_owned(), false, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        search_scope(&view, cx).failed_servers().as_deref(),
        Some("Work\u{2019}s server")
    );

    // A result for an earlier search is ignored, and a new search starts
    // afresh.
    view.update(cx, |view, cx| {
        let earlier = view.search_context.generation.wrapping_sub(1);
        view.server_search_finished(earlier, "Home".to_owned(), false, cx);
    });
    assert_eq!(search_scope(&view, cx).servers_failed, ["Work"]);
    focus(&search, cx);
    cx.simulate_input(" total");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(search_scope(&view, cx).failed_servers(), None);
}

#[test]
fn failed_servers_are_named_in_a_sentence() {
    let scope = |names: &[&str]| SearchScopeState {
        servers_failed: names.iter().map(|name| (*name).to_owned()).collect(),
        ..SearchScopeState::default()
    };
    assert_eq!(scope(&[]).failed_servers(), None);
    assert_eq!(
        scope(&["Work", "Home", "Club"]).failed_servers().as_deref(),
        Some("the servers of Work, Home and Club")
    );
}

/// Issue #704: why a body download failed is logged with its whole chain
/// (a Proton key that does not unlock, say), not dropped.
#[test]
fn a_failed_body_download_is_logged_with_its_reason() {
    let error = anyhow::anyhow!(
        "Proton key with ID user-key could not be unlocked: Zmail could not read it (bad armor)"
    )
    .context("the hydration worker failed");
    assert_eq!(
        crate::workspace::body_download_failure(7, &error),
        "zmail: downloading the messages of conversation 7 failed: the hydration worker \
         failed: Proton key with ID user-key could not be unlocked: Zmail could not read it \
         (bad armor)"
    );
}
