//! Automatic replies (#138): the quiet notice beside an account whose
//! replies are on, each account's line in Settings → Accounts, and the
//! dialog that changes them. (Saving sends to the server on the sync
//! runtime, which GPUI's test scheduler can't wait for; zmail-sync's
//! tests and the live James test cover that.)

use gpui::{TestAppContext, px, size};
use zmail_core::{
    AuthKind, CachePolicySummary, NewAccount, NewIdentity, ProtocolKind,
    auto_reply::{AutoReply, AutoReplyLimits},
};
use zmail_setup::auto_reply::AutoReplyField;
use zmail_store::LocalStore;

use super::settings::settings_window;
use super::{Setup, click_on, drawn, open_workspace_with};
use crate::InitialView;
use crate::settings::SettingsSection;

/// A JMAP account whose automatic replies are on until 2099 and one
/// whose server doesn't offer them, beside the IMAP account of
/// [`Setup::Mail`]; returns their ids.
fn seed_jmap_accounts(store: &LocalStore) -> (i64, i64) {
    let account = |name: &str, email: &str| NewAccount {
        display_name: name.to_owned(),
        protocol: ProtocolKind::Jmap,
        auth: AuthKind::Password,
        endpoint: "https://jmap.example.test/.well-known/jmap".to_owned(),
        username: email.to_owned(),
        cache_policy: CachePolicySummary::performance_first(),
        outgoing: None,
        identities: vec![NewIdentity {
            display_name: "Rob".to_owned(),
            email_address: email.to_owned(),
            signature: String::new(),
            is_primary: true,
        }],
    };
    let away = store
        .insert_account(&account("Fastmail", "rob@fast.test"))
        .expect("stored");
    let plain = store
        .insert_account(&account("Plain JMAP", "rob@plain.test"))
        .expect("stored");
    store
        .record_auto_reply(
            away,
            Some(&AutoReply {
                enabled: true,
                from_date: None,
                to_date: Some("2099-01-01T00:00:00Z".to_owned()),
                subject: Some("Away".to_owned()),
                text_body: Some("I'm away.\nRob".to_owned()),
                html_body: Some("<p>I'm away.</p>".to_owned()),
            }),
        )
        .expect("kept");
    (away, plain)
}

#[gpui::test]
fn accounts_say_whether_automatic_replies_are_on(cx: &mut TestAppContext) {
    let mut seeded = (0, 0);
    let (_view, cx, harness) = open_workspace_with(
        cx,
        Setup::Mail,
        |_| InitialView::Inbox,
        |store| seeded = seed_jmap_accounts(store),
    );
    let (away, plain) = seeded;
    let imap = harness.store.list_accounts().expect("accounts")[0].id;
    // The sidebar marks only the account whose replies are on.
    assert!(drawn(format!("account-auto-reply-{away}"), cx));
    assert!(!drawn(format!("account-auto-reply-{plain}"), cx));
    assert!(!drawn(format!("account-auto-reply-{imap}"), cx));

    cx.update(|_, cx| crate::settings::open(Some(SettingsSection::Accounts), cx));
    cx.run_until_parked();
    let (root, mut window_cx) = settings_window(cx);
    window_cx.simulate_resize(size(px(820.0), px(3200.0)));
    window_cx.run_until_parked();
    let accounts = root.read_with(&window_cx, |root, _| root.accounts().clone());
    let status = |account_id: i64, cx: &mut gpui::VisualTestContext| {
        accounts.read_with(cx, |accounts, _| accounts.auto_reply_status(account_id))
    };
    assert!(
        status(away, &mut window_cx).is_some_and(|status| status.starts_with("On until ")),
        "{:?}",
        status(away, &mut window_cx)
    );
    assert_eq!(
        status(plain, &mut window_cx).as_deref(),
        Some("Not available for this account: its server doesn't offer automatic replies.")
    );
    // An IMAP account whose server Zmail found no ManageSieve on.
    assert_eq!(
        status(imap, &mut window_cx).as_deref(),
        Some("Not available for this account: its server doesn't offer automatic replies.")
    );
    for account_id in [away, plain, imap] {
        assert!(drawn(
            format!("auto-reply-status-{account_id}"),
            &mut window_cx
        ));
    }
    // Only an account whose server offers them can change them.
    assert!(drawn(format!("auto-reply-edit-{away}"), &mut window_cx));
    assert!(!drawn(format!("auto-reply-edit-{plain}"), &mut window_cx));
    assert!(!drawn(format!("auto-reply-edit-{imap}"), &mut window_cx));
}

#[gpui::test]
fn the_dialog_shows_the_reply_and_checks_it_before_sending(cx: &mut TestAppContext) {
    let mut seeded = (0, 0);
    let (_view, cx, harness) = open_workspace_with(
        cx,
        Setup::Mail,
        |_| InitialView::Settings(SettingsSection::Accounts),
        |store| seeded = seed_jmap_accounts(store),
    );
    let (away, _) = seeded;
    let (root, mut window_cx) = settings_window(cx);
    window_cx.simulate_resize(size(px(820.0), px(3200.0)));
    window_cx.run_until_parked();
    let accounts = root.read_with(&window_cx, |root, _| root.accounts().clone());

    click_on(format!("auto-reply-edit-{away}"), &mut window_cx);
    assert!(accounts.read_with(&window_cx, |accounts, _| accounts.auto_reply_editor_open()));
    let input = |field: AutoReplyField, cx: &mut gpui::VisualTestContext| {
        accounts.read_with(cx, |accounts, _| accounts.auto_reply_input(field))
    };
    let text = |field: AutoReplyField, cx: &mut gpui::VisualTestContext| {
        input(field, cx).read_with(cx, |input, _| input.text().to_owned())
    };
    assert_eq!(text(AutoReplyField::Subject, &mut window_cx), "Away");
    assert_eq!(
        text(AutoReplyField::Message, &mut window_cx),
        "I'm away.\nRob"
    );
    assert_eq!(text(AutoReplyField::FirstDay, &mut window_cx), "");
    assert!(accounts.read_with(&window_cx, |accounts, _| accounts.auto_reply_enabled()));
    // The formatted version set elsewhere is mentioned, as a new message
    // replaces it.
    assert!(drawn("auto-reply-html-note".into(), &mut window_cx));

    // The switch turns them off in the form.
    click_on("auto-reply-enabled".into(), &mut window_cx);
    assert!(!accounts.read_with(&window_cx, |accounts, _| accounts.auto_reply_enabled()));
    click_on("auto-reply-enabled".into(), &mut window_cx);
    assert!(accounts.read_with(&window_cx, |accounts, _| accounts.auto_reply_enabled()));

    // A date Zmail can't read keeps the dialog open, saying why.
    let first_day = input(AutoReplyField::FirstDay, &mut window_cx);
    first_day.update(&mut window_cx, |input, cx| input.set_text("next week", cx));
    window_cx.run_until_parked();
    click_on("auto-reply-save".into(), &mut window_cx);
    assert!(accounts.read_with(&window_cx, |accounts, _| accounts.auto_reply_editor_open()));
    assert_eq!(
        accounts.read_with(&window_cx, |accounts, _| accounts
            .auto_reply_errors()
            .into_iter()
            .map(|(field, _)| field)
            .collect::<Vec<_>>()),
        [AutoReplyField::FirstDay]
    );
    assert!(drawn("auto-reply-error-FirstDay".into(), &mut window_cx));

    // Cancel leaves everything as it was.
    click_on("auto-reply-cancel".into(), &mut window_cx);
    assert!(!accounts.read_with(&window_cx, |accounts, _| accounts.auto_reply_editor_open()));
    assert!(
        harness
            .store
            .auto_reply(away)
            .expect("reads")
            .is_some_and(|reply| reply.enabled && reply.subject.as_deref() == Some("Away"))
    );

    // Saving with nothing changed says so and sends nothing.
    click_on(format!("auto-reply-edit-{away}"), &mut window_cx);
    click_on("auto-reply-save".into(), &mut window_cx);
    assert!(!accounts.read_with(&window_cx, |accounts, _| accounts.auto_reply_editor_open()));
    assert!(
        root.read_with(&window_cx, |root, cx| root.toast_messages(cx))
            .contains(&"Nothing changed.".to_owned())
    );
}

/// Two IMAP accounts whose syncs found ManageSieve: one free to have
/// Zmail's script, one whose own filters are active.
fn seed_sieve_accounts(store: &LocalStore) -> (i64, i64) {
    let account = |name: &str, email: &str| NewAccount {
        display_name: name.to_owned(),
        protocol: ProtocolKind::Imap,
        auth: AuthKind::Password,
        endpoint: "imaps://mail.example.test".to_owned(),
        username: email.to_owned(),
        cache_policy: CachePolicySummary::performance_first(),
        outgoing: None,
        identities: vec![NewIdentity {
            display_name: "Rob".to_owned(),
            email_address: email.to_owned(),
            signature: String::new(),
            is_primary: true,
        }],
    };
    let free = store
        .insert_account(&account("Dovecot", "rob@dovecot.test"))
        .expect("stored");
    let filtered = store
        .insert_account(&account("Filtered", "rob@filtered.test"))
        .expect("stored");
    store
        .record_auto_reply_with_limits(
            free,
            Some(&AutoReply {
                enabled: true,
                from_date: None,
                to_date: None,
                subject: None,
                text_body: Some("Away this week.".to_owned()),
                html_body: None,
            }),
            AutoReplyLimits {
                no_days: true,
                own_filters: false,
            },
        )
        .expect("kept");
    store
        .record_auto_reply_with_limits(
            filtered,
            Some(&AutoReply::default()),
            AutoReplyLimits {
                no_days: false,
                own_filters: true,
            },
        )
        .expect("kept");
    (free, filtered)
}

#[gpui::test]
fn imap_accounts_with_managesieve_have_them_unless_their_own_filters_run(cx: &mut TestAppContext) {
    let mut seeded = (0, 0);
    let (_view, cx, _harness) = open_workspace_with(
        cx,
        Setup::Mail,
        |_| InitialView::Settings(SettingsSection::Accounts),
        |store| seeded = seed_sieve_accounts(store),
    );
    let (free, filtered) = seeded;
    let (root, mut window_cx) = settings_window(cx);
    window_cx.simulate_resize(size(px(820.0), px(3200.0)));
    window_cx.run_until_parked();
    let accounts = root.read_with(&window_cx, |root, _| root.accounts().clone());
    let status = |account_id: i64, cx: &mut gpui::VisualTestContext| {
        accounts.read_with(cx, |accounts, _| accounts.auto_reply_status(account_id))
    };
    assert_eq!(status(free, &mut window_cx).as_deref(), Some("On"));
    assert_eq!(
        status(filtered, &mut window_cx).as_deref(),
        Some(
            "Not available for this account: your server already runs its own mail filters, \
             and Zmail won't change them."
        )
    );
    assert!(drawn(format!("auto-reply-edit-{free}"), &mut window_cx));
    assert!(!drawn(
        format!("auto-reply-edit-{filtered}"),
        &mut window_cx
    ));

    // A server without days says so when a day is given.
    click_on(format!("auto-reply-edit-{free}"), &mut window_cx);
    let first_day = accounts.read_with(&window_cx, |accounts, _| {
        accounts.auto_reply_input(AutoReplyField::FirstDay)
    });
    first_day.update(&mut window_cx, |input, cx| input.set_text("2099-01-01", cx));
    window_cx.run_until_parked();
    click_on("auto-reply-save".into(), &mut window_cx);
    assert!(accounts.read_with(&window_cx, |accounts, _| accounts.auto_reply_editor_open()));
    assert_eq!(
        accounts.read_with(&window_cx, |accounts, _| accounts.auto_reply_errors()),
        [(
            AutoReplyField::FirstDay,
            zmail_core::auto_reply::NO_DAYS_REFUSAL.to_owned()
        )]
    );
}
