//! Background body indexing's fetch, against the recorded servers of
//! `crates/jmap-wire/tests/fixtures` (#170): sizes first, bodies only for
//! emails within the cap, and each body stored as a sync stores it.

use serde_json::json;

use crate::{BodyIndexSession, read_characterisation_tests::Replay};

/// The ids each `Email/get` so far asked for, with whether it asked for
/// bodies.
fn gets(replay: &Replay) -> Vec<(Vec<String>, bool)> {
    replay.with_state(|state| {
        state
            .calls
            .iter()
            .filter(|call| call[0] == "Email/get")
            .map(|call| {
                let ids = call[1]["ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|id| id.as_str().map(str::to_owned))
                    .collect();
                let bodies = call[1]["properties"]
                    .as_array()
                    .is_some_and(|properties| properties.iter().any(|p| p == "bodyValues"));
                (ids, bodies)
            })
            .collect()
    })
}

#[tokio::test]
async fn bodies_are_fetched_within_the_size_cap_and_stored_as_a_sync_stores_them() {
    let replay = Replay::start_with("james-3.9", "all", "sync");
    let ids = replay.with_state(|state| {
        state.full["list"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|email| email["id"].as_str().map(str::to_owned))
            .collect::<Vec<_>>()
    });
    assert!(ids.len() >= 3, "{ids:?}");
    let synced = replay.sync(None, &[]).await.expect("the sync runs");
    replay.with_state(|state| {
        state.calls.clear();
        // One email is over the cap; the others have no size, which never
        // holds them back.
        state.full["list"][1]["size"] = json!(5_000_000);
    });

    let mut asked = ids.clone();
    asked.push("not-an-email".to_owned());
    let mut session = BodyIndexSession::connect(&replay.target(None), "pw")
        .await
        .expect("the session opens");
    let fetched = session
        .fetch(&asked, 4 * 1024 * 1024)
        .await
        .expect("the fetch runs");

    assert_eq!(fetched.oversized, [ids[1].clone()]);
    let fetched_ids = fetched
        .bodies
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let mut within = ids.clone();
    within.remove(1);
    assert_eq!(fetched_ids, within);

    // Sizes first; bodies only for the emails within the cap.
    let calls = gets(&replay);
    assert!(!calls[0].1, "{calls:?}");
    let with_bodies = calls
        .iter()
        .filter(|(_, bodies)| *bodies)
        .flat_map(|(ids, _)| ids.clone())
        .collect::<Vec<_>>();
    assert_eq!(with_bodies, within, "{calls:?}");

    // What the indexer stores is what the sync stored.
    let messages = synced
        .snapshot
        .mailboxes
        .iter()
        .flat_map(|mailbox| &mailbox.threads)
        .flat_map(|thread| &thread.messages)
        .collect::<Vec<_>>();
    for (id, body) in &fetched.bodies {
        let message = messages
            .iter()
            .find(|message| message.remote_id == *id)
            .expect("the sync stored the email");
        assert_eq!(body.body_text, message.body_text, "{id}");
        assert_eq!(body.sanitized_html, message.sanitized_html, "{id}");
        assert_eq!(body.raw_html, message.raw_html, "{id}");
        assert_eq!(body.has_remote_content, message.has_remote_content, "{id}");
        assert_eq!(body.attachments, message.attachments, "{id}");
        assert_eq!(body.headers, message.headers, "{id}");
    }

    // Nothing to fetch asks the server nothing.
    replay.with_state(|state| state.calls.clear());
    let none = session.fetch(&[], 4 * 1024 * 1024).await.expect("runs");
    assert!(none.bodies.is_empty() && none.oversized.is_empty());
    assert!(gets(&replay).is_empty());
}

#[tokio::test]
async fn bodies_are_fetched_in_batches_the_server_accepts() {
    // James returns at most five emails with their bodies per call.
    let replay = Replay::start_with("shapes", "all", "sync");
    let ids = replay.with_state(|state| {
        state.full["list"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|email| email["id"].as_str().map(str::to_owned))
            .collect::<Vec<_>>()
    });
    let mut session = BodyIndexSession::connect(&replay.target(None), "pw")
        .await
        .expect("the session opens");
    let fetched = session
        .fetch(&ids, 4 * 1024 * 1024)
        .await
        .expect("the fetch runs");
    assert_eq!(fetched.bodies.len(), ids.len());
}
