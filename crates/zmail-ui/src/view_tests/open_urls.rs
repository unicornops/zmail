//! `mailto:` links handed to the running app (#457): from the system's
//! open-URL event or a second launch, held until the store is unlocked
//! and an account is set up (#640), then a filled compose window each.

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use zmail_security::mailto::MailtoDraft;

use super::{Harness, Setup, insert_work_account, open_workspace};
use crate::WorkspaceView;
use crate::account_setup::{AccountSetupEvent, AccountSetupView, open_window};
use crate::open_urls::{self, OpenUrlInbox};

const LINK: &str = "mailto:ada@example.test,bo@example.test?cc=lead@example.test\
                    &subject=Picnic%20plans&body=Bring%20snacks%0D%0Aplease";

fn compose_windows(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> usize {
    cx.read_entity(view, |view, _| view.compose_windows.len())
}

/// The stored drafts, newest last, as mailto fields.
fn drafts(harness: &Harness) -> Vec<MailtoDraft> {
    let mut drafts = harness.store.list_drafts(None).expect("the drafts load");
    drafts.sort_by_key(|draft| draft.id);
    drafts
        .into_iter()
        .map(|summary| {
            let draft = harness
                .store
                .draft_detail(summary.id)
                .expect("the draft loads")
                .expect("the draft exists");
            MailtoDraft {
                to: draft.to,
                cc: draft.cc,
                bcc: draft.bcc,
                subject: draft.subject,
                body: draft.body,
            }
        })
        .collect()
}

#[gpui::test]
fn a_link_before_unlocking_waits_then_opens_a_filled_compose_window(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);

    // The store is still locked: no main window to open it in yet.
    cx.update(|_, cx| open_urls::receive(LINK, cx));
    cx.run_until_parked();
    assert_eq!(compose_windows(&view, cx), 0);
    assert_eq!(cx.update(|_, cx| OpenUrlInbox::held(cx)).len(), 1);
    assert!(drafts(&harness).is_empty());

    // Unlocked: the main window is open, and the link opens in it.
    let handle = cx
        .update(|window, _| window.window_handle().downcast::<WorkspaceView>())
        .expect("the workspace window");
    cx.update(|_, cx| open_urls::attach(handle, cx));
    cx.run_until_parked();
    assert!(cx.update(|_, cx| OpenUrlInbox::held(cx)).is_empty());
    assert_eq!(compose_windows(&view, cx), 1);
    let expected = MailtoDraft {
        to: vec!["ada@example.test".to_owned(), "bo@example.test".to_owned()],
        cc: vec!["lead@example.test".to_owned()],
        bcc: Vec::new(),
        subject: "Picnic plans".to_owned(),
        body: "Bring snacks\r\nplease".to_owned(),
    };
    assert_eq!(drafts(&harness), [expected]);
    let (compose, _) = super::compose_window(&view, cx);
    let draft_id = cx.read_entity(&compose, |compose, _| compose.draft_id());
    let draft = harness
        .store
        .draft_detail(draft_id.expect("a draft"))
        .expect("the draft loads")
        .expect("the draft exists");
    assert_eq!(draft.identity_email, "me@example.test");

    // While Zmail runs, each link opens its own window at once.
    cx.update(|_, cx| open_urls::receive("mailto:kai@example.test", cx));
    cx.run_until_parked();
    assert_eq!(compose_windows(&view, cx), 2);
    assert_eq!(
        drafts(&harness)[1],
        MailtoDraft {
            to: vec!["kai@example.test".to_owned()],
            ..MailtoDraft::default()
        }
    );
}

#[gpui::test]
fn links_through_the_channel_open_once_the_window_does(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Account);
    let (sender, receiver) = crate::url_channel();
    cx.update(|_, cx| open_urls::listen(receiver, cx));
    assert!(sender.send(LINK.to_owned()));
    cx.run_until_parked();
    assert_eq!(compose_windows(&view, cx), 0, "held until the window opens");

    let handle = cx
        .update(|window, _| window.window_handle().downcast::<WorkspaceView>())
        .expect("the workspace window");
    cx.update(|_, cx| open_urls::attach(handle, cx));
    cx.run_until_parked();
    assert_eq!(compose_windows(&view, cx), 1);
    assert_eq!(drafts(&harness).len(), 1);
}

#[gpui::test]
fn anything_but_a_mailto_link_is_dropped(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Account);
    let handle = cx
        .update(|window, _| window.window_handle().downcast::<WorkspaceView>())
        .expect("the workspace window");
    cx.update(|_, cx| open_urls::attach(handle, cx));
    for link in [
        "https://example.com/",
        "file:///etc/passwd",
        "zmail://settings",
        "mailto:a@example.test%0D%0ARCPT%20TO:<b@example.test>",
        "",
    ] {
        cx.update(|_, cx| open_urls::receive(link, cx));
    }
    cx.run_until_parked();
    assert_eq!(compose_windows(&view, cx), 0);
    assert!(drafts(&harness).is_empty());
    assert!(cx.update(|_, cx| OpenUrlInbox::held(cx)).is_empty());
}

/// The main window's first-run onboarding.
fn onboarding(
    view: &Entity<WorkspaceView>,
    cx: &mut VisualTestContext,
) -> Option<Entity<AccountSetupView>> {
    cx.read_entity(view, |view, _| {
        view.onboarding
            .as_ref()
            .map(|(onboarding, _)| onboarding.clone())
    })
}

#[gpui::test]
fn a_link_with_no_account_waits_for_the_first_account(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let handle = cx
        .update(|window, _| window.window_handle().downcast::<WorkspaceView>())
        .expect("the workspace window");
    cx.update(|_, cx| open_urls::attach(handle, cx));
    cx.update(|_, cx| open_urls::receive(LINK, cx));
    cx.run_until_parked();

    // No account to write from: the link waits, and the setup says so.
    assert_eq!(compose_windows(&view, cx), 0);
    assert_eq!(cx.update(|_, cx| OpenUrlInbox::held(cx)).len(), 1);
    let setup = onboarding(&view, cx).expect("the onboarding shows");
    let notice = cx.read_entity(&setup, |setup, _| setup.notice.clone());
    assert_eq!(
        notice.as_deref(),
        Some("Add a mail account first. Your email link opens in a new message once it is set up.")
    );

    // The flow stores the account and carries on with its last steps:
    // the link still waits, so nothing covers them.
    let account_id = insert_work_account(&harness.store);
    cx.update(|_, cx| {
        setup.update(cx, |_, cx| {
            cx.emit(AccountSetupEvent::Added {
                account_id,
                message: String::new(),
            });
        });
    });
    cx.run_until_parked();
    assert_eq!(compose_windows(&view, cx), 0);
    assert_eq!(cx.update(|_, cx| OpenUrlInbox::held(cx)).len(), 1);

    // Done: the link opens on the new account.
    cx.update(|_, cx| {
        setup.update(cx, |_, cx| {
            cx.emit(AccountSetupEvent::Finished {
                account_id: Some(account_id),
            });
        });
    });
    cx.run_until_parked();
    assert!(onboarding(&view, cx).is_none());
    assert!(cx.update(|_, cx| OpenUrlInbox::held(cx)).is_empty());
    assert_eq!(compose_windows(&view, cx), 1);
    let drafts = drafts(&harness);
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].subject, "Picnic plans");
    assert_eq!(drafts[0].cc, ["lead@example.test"]);
}

#[gpui::test]
fn an_account_added_elsewhere_opens_a_waiting_link(cx: &mut TestAppContext) {
    // The command line adds the account while the window shows no
    // setup flow: the next look at the store opens the link.
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    let handle = cx
        .update(|window, _| window.window_handle().downcast::<WorkspaceView>())
        .expect("the workspace window");
    cx.update(|_, cx| open_urls::attach(handle, cx));
    cx.update(|_, cx| open_urls::receive("mailto:kai@example.test", cx));
    cx.run_until_parked();
    assert_eq!(compose_windows(&view, cx), 0);

    insert_work_account(&harness.store);
    cx.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.onboarding = None;
            view.refresh_from_store(cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(compose_windows(&view, cx), 1);
    assert_eq!(
        drafts(&harness),
        [MailtoDraft {
            to: vec!["kai@example.test".to_owned()],
            ..MailtoDraft::default()
        }]
    );
}

#[gpui::test]
fn with_no_onboarding_the_add_account_window_says_the_link_waits(cx: &mut TestAppContext) {
    // Every account was removed: no onboarding, so the Add Account
    // window opens, saying the link waits for it.
    let (view, cx, harness) = open_workspace(cx, Setup::NoAccount);
    cx.update(|_, cx| view.update(cx, |view, _| view.onboarding = None));
    let handle = cx
        .update(|window, _| window.window_handle().downcast::<WorkspaceView>())
        .expect("the workspace window");
    cx.update(|_, cx| open_urls::attach(handle, cx));
    cx.update(|_, cx| open_urls::receive(LINK, cx));
    cx.run_until_parked();
    let window = cx
        .update(|_, cx| open_window(cx))
        .expect("the Add Account window opens");
    let setup = window
        .read_with(cx, |root, _| root.setup().clone())
        .expect("the window is open");
    let notice = cx.read_entity(&setup, |setup, _| setup.notice.clone());
    assert!(
        notice
            .as_deref()
            .is_some_and(|notice| notice.contains("Your email link opens")),
        "{notice:?}"
    );

    // Stored, with the window's last steps still to go: it waits.
    let account_id = insert_work_account(&harness.store);
    cx.update(|_, cx| {
        setup.update(cx, |_, cx| {
            cx.emit(AccountSetupEvent::Added {
                account_id,
                message: String::new(),
            });
        });
    });
    cx.run_until_parked();
    assert_eq!(compose_windows(&view, cx), 0);

    // The window closes: the link opens.
    cx.update(|_, cx| {
        setup.update(cx, |_, cx| {
            cx.emit(AccountSetupEvent::Finished {
                account_id: Some(account_id),
            });
        });
    });
    cx.run_until_parked();
    assert_eq!(compose_windows(&view, cx), 1);
    assert!(cx.update(|_, cx| OpenUrlInbox::held(cx)).is_empty());

    // Adding a second account doesn't hold links back.
    cx.update(|_, cx| crate::account_setup::open_add_account_with_notice(None, cx));
    cx.update(|_, cx| open_urls::receive("mailto:kai@example.test", cx));
    cx.run_until_parked();
    assert_eq!(compose_windows(&view, cx), 2);
}

#[gpui::test]
fn a_second_launch_with_no_link_brings_the_main_window_forward(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Account);
    let (sender, receiver) = crate::url_channel();
    cx.update(|_, cx| open_urls::listen(receiver, cx));
    let handle = cx
        .update(|window, _| window.window_handle().downcast::<WorkspaceView>())
        .expect("the workspace window");
    cx.update(|_, cx| open_urls::attach(handle, cx));
    cx.run_until_parked();

    cx.deactivate_window();
    assert!(!cx.update(|window, _| window.is_window_active()));
    assert!(sender.bring_forward());
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.is_window_active()));
    // Only the window: no new message.
    assert_eq!(compose_windows(&view, cx), 0);
    assert!(drafts(&harness).is_empty());
}
