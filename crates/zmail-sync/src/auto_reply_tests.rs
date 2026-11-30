//! Sending an automatic reply to the server refuses, before connecting,
//! what no server can take: an empty change, an account that is gone,
//! and Proton, whose automatic replies Zmail can't set yet. (IMAP goes
//! to the account's ManageSieve server: `zmail-imap`'s fake server tests
//! and the live Dovecot test cover it.)

use std::sync::Arc;

use zmail_core::{
    AuthKind, CachePolicySummary, NewAccount, NewIdentity, ProtocolKind,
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
async fn only_accounts_whose_server_can_take_one_send_one() {
    let store = Arc::new(LocalStore::open_ephemeral().expect("a store"));
    let service = SyncService::new(
        tokio::runtime::Handle::current(),
        store.clone(),
        InMemorySecretStore::shared(),
    );
    let imap = insert_account(&store, AuthKind::Password);
    let proton = store
        .insert_account(&NewAccount {
            display_name: "Proton".to_owned(),
            protocol: ProtocolKind::Proton,
            auth: AuthKind::ProtonSession,
            endpoint: "https://mail-api.proton.me".to_owned(),
            username: "user@proton.test".to_owned(),
            cache_policy: CachePolicySummary::performance_first(),
            outgoing: None,
            identities: vec![NewIdentity {
                display_name: "Proton".to_owned(),
                email_address: "user@proton.test".to_owned(),
                signature: String::new(),
                is_primary: true,
            }],
        })
        .expect("stored");
    let error = service
        .set_auto_reply_and_wait(proton, switch_on())
        .await
        .expect_err("Proton");
    assert_eq!(
        error.to_string(),
        "Zmail can't set Proton Mail's automatic replies yet"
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
