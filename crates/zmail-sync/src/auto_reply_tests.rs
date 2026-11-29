//! Sending an automatic reply to the server refuses, before connecting,
//! anything only a JMAP server with automatic replies can do.

use std::sync::Arc;

use zmail_core::{
    AuthKind,
    auto_reply::{AutoReply, AutoReplyChange},
};
use zmail_security::InMemorySecretStore;
use zmail_store::LocalStore;

use crate::{SyncService, tests::insert_account};

fn switch_on() -> AutoReplyChange {
    AutoReplyChange {
        enabled: Some(true),
        ..AutoReplyChange::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_jmap_accounts_with_automatic_replies_send_one() {
    let store = Arc::new(LocalStore::open_ephemeral().expect("a store"));
    let service = SyncService::new(
        tokio::runtime::Handle::current(),
        store.clone(),
        InMemorySecretStore::shared(),
    );
    let imap = insert_account(&store, AuthKind::Password);
    let error = service
        .set_auto_reply_and_wait(imap, switch_on())
        .await
        .expect_err("IMAP");
    assert_eq!(
        error.to_string(),
        "Zmail sets automatic replies on JMAP accounts only"
    );

    let error = service
        .set_auto_reply_and_wait(imap + 100, switch_on())
        .await
        .expect_err("no account");
    assert_eq!(error.to_string(), "that account no longer exists");

    // Nothing changed: nothing to send, and the stored reply stays.
    store
        .record_auto_reply(imap, Some(&AutoReply::default()))
        .expect("kept");
    let error = service
        .set_auto_reply_and_wait(imap, AutoReplyChange::default())
        .await
        .expect_err("empty");
    assert_eq!(error.to_string(), "nothing changed");
    assert_eq!(
        store.auto_reply(imap).expect("reads"),
        Some(AutoReply::default())
    );
}
