//! An account's automatic reply as its server last said (#138): recorded,
//! replaced, cleared when the server stops offering one, and gone with
//! the account.

use zmail_core::{
    AuthKind, CachePolicySummary, NewAccount, NewIdentity, ProtocolKind,
    auto_reply::{AutoReply, AutoReplyLimits},
};

use crate::LocalStore;

fn jmap_account(store: &LocalStore, email: &str) -> i64 {
    store
        .insert_account(&NewAccount {
            display_name: email.to_owned(),
            protocol: ProtocolKind::Jmap,
            auth: AuthKind::Password,
            endpoint: "https://jmap.example.test/.well-known/jmap".to_owned(),
            username: email.to_owned(),
            cache_policy: CachePolicySummary::performance_first(),
            outgoing: None,
            identities: vec![NewIdentity {
                display_name: "Jane".to_owned(),
                email_address: email.to_owned(),
                signature: String::new(),
                is_primary: true,
            }],
        })
        .expect("the account is stored")
}

fn away() -> AutoReply {
    AutoReply {
        enabled: true,
        from_date: Some("2026-12-20T00:00:00Z".to_owned()),
        to_date: Some("2027-01-05T00:00:00Z".to_owned()),
        subject: Some("Away".to_owned()),
        text_body: Some("Back on 5 January.\nJane".to_owned()),
        html_body: Some("<p>Back on 5 January.</p>".to_owned()),
    }
}

#[test]
fn an_auto_reply_is_kept_replaced_and_cleared() {
    let store = LocalStore::open_ephemeral().expect("a store");
    let jane = jmap_account(&store, "jane@example.test");
    let kai = jmap_account(&store, "kai@example.test");
    assert_eq!(store.auto_reply(jane).expect("reads"), None);
    assert!(store.auto_replies().expect("reads").is_empty());

    store.record_auto_reply(jane, Some(&away())).expect("kept");
    assert_eq!(store.auto_reply(jane).expect("reads"), Some(away()));
    assert_eq!(store.auto_reply(kai).expect("reads"), None);

    let off = AutoReply {
        enabled: false,
        from_date: None,
        to_date: None,
        subject: None,
        text_body: None,
        html_body: None,
    };
    store.record_auto_reply(kai, Some(&off)).expect("kept");
    store.record_auto_reply(jane, Some(&off)).expect("replaced");
    assert_eq!(store.auto_reply(jane).expect("reads"), Some(off.clone()));
    assert_eq!(
        store.auto_replies().expect("reads"),
        [(jane, off.clone()), (kai, off.clone())]
    );

    // A server that no longer offers automatic replies.
    store.record_auto_reply(jane, None).expect("cleared");
    assert_eq!(store.auto_reply(jane).expect("reads"), None);
    assert_eq!(store.auto_replies().expect("reads"), [(kai, off)]);
}

#[test]
fn an_auto_reply_goes_with_its_account() {
    let store = LocalStore::open_ephemeral().expect("a store");
    let jane = jmap_account(&store, "jane@example.test");
    store.record_auto_reply(jane, Some(&away())).expect("kept");
    store.delete_account(jane).expect("removed");
    assert!(store.auto_replies().expect("reads").is_empty());
}

#[test]
fn what_a_sieve_server_allows_is_kept_with_the_reply() {
    let store = LocalStore::open_ephemeral().expect("a store");
    let jane = jmap_account(&store, "jane@example.test");
    // Nothing known: no limits either.
    assert_eq!(
        store.auto_reply_limits(jane).expect("reads"),
        AutoReplyLimits::default()
    );
    let limits = AutoReplyLimits {
        no_days: true,
        own_filters: true,
    };
    store
        .record_auto_reply_with_limits(jane, Some(&away()), limits)
        .expect("kept");
    assert_eq!(store.auto_reply(jane).expect("reads"), Some(away()));
    assert_eq!(store.auto_reply_limits(jane).expect("reads"), limits);

    // A reply recorded without limits (a JMAP server's) has none.
    store
        .record_auto_reply(jane, Some(&away()))
        .expect("replaced");
    assert_eq!(
        store.auto_reply_limits(jane).expect("reads"),
        AutoReplyLimits::default()
    );

    // Cleared with the reply.
    store
        .record_auto_reply_with_limits(jane, Some(&away()), limits)
        .expect("kept");
    store
        .record_auto_reply_with_limits(jane, None, limits)
        .expect("cleared");
    assert_eq!(store.auto_reply(jane).expect("reads"), None);
    assert_eq!(
        store.auto_reply_limits(jane).expect("reads"),
        AutoReplyLimits::default()
    );
}

#[test]
fn the_limits_migration_keeps_the_replies_recorded_before_it() {
    let store = LocalStore::open_ephemeral().expect("a store");
    let jane = jmap_account(&store, "jane@example.test");
    store.record_auto_reply(jane, Some(&away())).expect("kept");
    // The store as it was before migration 0045.
    store
        .connection()
        .expect("connection")
        .execute_batch(
            "ALTER TABLE account_auto_replies DROP COLUMN no_days;
             ALTER TABLE account_auto_replies DROP COLUMN own_filters;
             DELETE FROM schema_migrations WHERE version = '0045_auto_reply_limits';",
        )
        .expect("rolled back");
    store.apply_migrations().expect("migrates");
    assert_eq!(store.auto_reply(jane).expect("reads"), Some(away()));
    assert_eq!(
        store.auto_reply_limits(jane).expect("reads"),
        AutoReplyLimits::default()
    );
}
