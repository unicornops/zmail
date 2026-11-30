//! Background body indexing of a JMAP account, against a scripted JMAP
//! server on loopback (#170).
//!
//! A JMAP sync delivers bodies, so a JMAP account is missing only the
//! bodies the disk budget evicted or the server left out. The indexer
//! fetches those with the IMAP indexer's limits: small batches, nothing
//! over [`INDEX_MAX_MESSAGE_BYTES`], and nothing while power or settings
//! say to wait. Opening one of those emails downloads its body at once,
//! whatever its size (#641).

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
};

use serde_json::{Value, json};
use zmail_core::{
    AccountSyncSnapshot, AuthKind, CachePolicySummary, MailboxSnapshot, MessageSnapshot,
    NewAccount, NewIdentity, ProtocolKind, ThreadSnapshot,
};
use zmail_security::{InMemorySecretStore, SecretStore};
use zmail_store::LocalStore;

use crate::{
    INDEX_MAX_MESSAGE_BYTES, IndexPause, SyncService,
    power::{PowerConditions, PowerMonitor},
};

/// A text email whose body names a word found nowhere in its headers.
const TEXT: &str = "e-text";
/// An email over the background size cap.
const LARGE: &str = "e-large";
/// An email with no text part at all (only an attachment, say).
const TEXTLESS: &str = "e-textless";
/// An email the server no longer has.
const GONE: &str = "e-gone";

/// One `Email/get` the server answered: the ids it asked for and whether
/// it asked for bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EmailGet {
    ids: Vec<String>,
    bodies: bool,
}

#[derive(Default)]
struct Seen {
    gets: Vec<EmailGet>,
    requests: usize,
}

/// A JMAP server holding [`TEXT`], [`LARGE`] and [`TEXTLESS`].
struct Server {
    endpoint: String,
    seen: Arc<Mutex<Seen>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("the mock binds");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        let seen = Arc::new(Mutex::new(Seen::default()));
        let (shared, url) = (seen.clone(), base.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                serve(stream, &url, &shared);
            }
        });
        Self {
            endpoint: base,
            seen,
        }
    }

    fn gets(&self) -> Vec<EmailGet> {
        self.seen.lock().expect("the calls").gets.clone()
    }

    fn requests(&self) -> usize {
        self.seen.lock().expect("the calls").requests
    }
}

fn emails() -> Vec<Value> {
    let part = |id: &str, kind: &str| json!({"partId": id, "type": kind});
    vec![
        json!({
            "id": TEXT, "threadId": "t-text", "size": 2_000,
            "textBody": [part("1", "text/plain")], "htmlBody": [part("2", "text/html")],
            "bodyValues": {
                "1": {"value": "The body names the petrelx only here.",
                      "isEncodingProblem": false, "isTruncated": false},
                "2": {"value": "<p>The body names the petrelx only here.</p>",
                      "isEncodingProblem": false, "isTruncated": false}
            },
            "messageId": ["text@example.test"]
        }),
        json!({
            "id": LARGE, "threadId": "t-large", "size": u64::from(INDEX_MAX_MESSAGE_BYTES) + 1,
            "textBody": [part("1", "text/plain")],
            "bodyValues": {"1": {"value": "Never fetched.", "isEncodingProblem": false,
                                 "isTruncated": false}}
        }),
        json!({
            "id": TEXTLESS, "threadId": "t-textless", "size": 900,
            "textBody": [], "htmlBody": [], "bodyValues": {}
        }),
    ]
}

fn serve(mut stream: TcpStream, base: &str, seen: &Mutex<Seen>) {
    let mut reader = BufReader::new(stream.try_clone().expect("the stream clones"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    seen.lock().expect("the calls").requests += 1;

    let answer = if request_line.starts_with("GET") {
        json!({
            "capabilities": {
                "urn:ietf:params:jmap:core": {
                    "maxSizeUpload": 50_000_000, "maxConcurrentUpload": 4,
                    "maxSizeRequest": 10_000_000, "maxConcurrentRequests": 4,
                    "maxCallsInRequest": 16, "maxObjectsInGet": 500,
                    "maxObjectsInSet": 500, "collationAlgorithms": []
                },
                "urn:ietf:params:jmap:mail": {}
            },
            "accounts": {"a1": {"name": "me@example.test", "isPersonal": true,
                                 "isReadOnly": false, "accountCapabilities": {}}},
            "primaryAccounts": {"urn:ietf:params:jmap:mail": "a1"},
            "username": "me@example.test",
            "apiUrl": format!("{base}/api"),
            "downloadUrl": format!("{base}/download/{{accountId}}/{{blobId}}/{{name}}?type={{type}}"),
            "uploadUrl": format!("{base}/upload/{{accountId}}/"),
            "eventSourceUrl": format!("{base}/events?types={{types}}&closeafter={{closeafter}}&ping={{ping}}"),
            "state": "s1"
        })
    } else {
        let request: Value = serde_json::from_slice(&body).expect("a JSON request");
        let call = &request["methodCalls"][0];
        let response = if call[0] == "Email/get" {
            json!(["Email/get", email_get(&call[1], seen), call[2]])
        } else {
            json!(["error", {"type": "unknownMethod"}, call[2]])
        };
        json!({"methodResponses": [response], "sessionState": "s1"})
    };
    let body = answer.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
}

fn email_get(arguments: &Value, seen: &Mutex<Seen>) -> Value {
    let ids = arguments["ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    let properties = arguments["properties"].as_array().cloned();
    let bodies = properties
        .as_ref()
        .is_some_and(|properties| properties.iter().any(|property| property == "bodyValues"));
    seen.lock().expect("the calls").gets.push(EmailGet {
        ids: ids.clone(),
        bodies,
    });
    let list = emails()
        .into_iter()
        .filter(|email| ids.iter().any(|id| email["id"] == *id))
        .map(|email| match &properties {
            // Only what was asked for, as a server answers.
            Some(properties) => Value::Object(
                email
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(name, _)| {
                        *name == "id" || properties.iter().any(|wanted| wanted == *name)
                    })
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect(),
            ),
            None => email,
        })
        .collect::<Vec<_>>();
    let not_found = ids
        .iter()
        .filter(|id| !list.iter().any(|email| email["id"] == **id))
        .cloned()
        .collect::<Vec<_>>();
    json!({"accountId": "a1", "state": "em-1", "list": list, "notFound": not_found})
}

struct Conditions(PowerConditions);

impl PowerMonitor for Conditions {
    fn conditions(&self) -> PowerConditions {
        self.0
    }
}

fn plugged_in() -> Arc<Conditions> {
    Arc::new(Conditions(PowerConditions {
        on_battery: Some(false),
        metered: Some(false),
    }))
}

fn message(remote_id: &str, subject: &str, received_at: &str) -> MessageSnapshot {
    MessageSnapshot {
        remote_id: remote_id.to_owned(),
        identity_email: "me@example.test".to_owned(),
        sender: "Sam <sam@example.test>".to_owned(),
        reply_to: None,
        recipients: "me@example.test".to_owned(),
        subject: subject.to_owned(),
        body_preview: "preview".to_owned(),
        // Evicted, or left out by the server: the indexer's to fetch.
        body_text: None,
        sanitized_html: None,
        raw_html: None,
        has_remote_content: false,
        is_read: false,
        is_flagged: false,
        received_at: received_at.to_owned(),
        attachments: Vec::new(),
        headers: zmail_core::MessageHeaders {
            captured: true,
            ..Default::default()
        },
    }
}

fn thread_of(message: MessageSnapshot) -> ThreadSnapshot {
    ThreadSnapshot {
        remote_thread_id: format!("t-{}", message.remote_id),
        subject: message.subject.clone(),
        participants: message.sender.clone(),
        preview: message.body_preview.clone(),
        is_flagged: false,
        has_attachments: false,
        unread_count: 1,
        latest_message_at: message.received_at.clone(),
        messages: vec![message],
    }
}

/// A JMAP account on `server` whose mirror holds every email without its
/// body; [`TEXT`] is in two mailboxes (a label), so two rows share its id.
fn account(server: &Server) -> (tokio::runtime::Runtime, Arc<LocalStore>, SyncService, i64) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("the runtime starts");
    let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
    let account_id = store
        .insert_account(&NewAccount {
            display_name: "Scripted JMAP".to_owned(),
            protocol: ProtocolKind::Jmap,
            auth: AuthKind::Password,
            endpoint: server.endpoint.clone(),
            username: "me@example.test".to_owned(),
            cache_policy: CachePolicySummary::performance_first(),
            outgoing: None,
            identities: vec![NewIdentity {
                display_name: "Me".to_owned(),
                email_address: "me@example.test".to_owned(),
                signature: String::new(),
                is_primary: true,
            }],
        })
        .expect("the account should be inserted");
    let inbox = MailboxSnapshot {
        name: "Inbox".to_owned(),
        role: Some("inbox".to_owned()),
        threads: [
            message(TEXT, "Petrel survey", "2026-11-20T10:00:00Z"),
            message(LARGE, "Large scans", "2026-11-19T10:00:00Z"),
            message(TEXTLESS, "Only an attachment", "2026-11-18T10:00:00Z"),
            message(GONE, "Deleted elsewhere", "2026-11-17T10:00:00Z"),
        ]
        .into_iter()
        .map(thread_of)
        .collect(),
        ..Default::default()
    };
    let label = MailboxSnapshot {
        name: "Birds".to_owned(),
        threads: vec![thread_of(message(
            TEXT,
            "Petrel survey",
            "2026-11-20T10:00:00Z",
        ))],
        ..Default::default()
    };
    store
        .replace_account_snapshot(
            account_id,
            &AccountSyncSnapshot {
                checkpoint: String::new(),
                detail: "Synced".to_owned(),
                identities: None,
                mailboxes: vec![inbox, label],
            },
        )
        .expect("the mirror is written");
    let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
    secrets
        .set_account_secret(account_id, "pw")
        .expect("the password stores");
    let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
    (runtime, store, service, account_id)
}

#[test]
fn a_jmap_account_indexes_the_bodies_it_is_missing() {
    let server = Server::start();
    let (_runtime, store, service, account_id) = account(&server);
    service.set_power_monitor(plugged_in());
    assert!(
        store
            .search_threads(account_id, "petrelx", 10)
            .expect("the search runs")
            .is_empty(),
        "the body is not stored yet"
    );
    assert_eq!(
        store
            .index_progress(account_id)
            .expect("progress")
            .pending(),
        5
    );

    let report = service
        .index_account_and_wait(account_id)
        .expect("the pass runs");
    assert_eq!(report.paused, None);
    // Both rows of the labelled email.
    assert_eq!(report.indexed, 2, "{report:?}");

    let hits = store
        .search_threads(account_id, "petrelx", 10)
        .expect("the search runs");
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert!(hits.iter().all(|hit| hit.subject == "Petrel survey"));
    assert!(hits.iter().all(|hit| !hit.from_server));
    // Nothing left: the large, textless and deleted emails are skipped,
    // and still hydrate when opened or are found by server search.
    let progress = store.index_progress(account_id).expect("progress");
    assert_eq!(progress.pending(), 0, "{progress:?}");
    assert_eq!(progress.skipped, 3, "{progress:?}");

    let gets = server.gets();
    let bodies = gets
        .iter()
        .filter(|get| get.bodies)
        .flat_map(|get| get.ids.clone())
        .collect::<Vec<_>>();
    assert!(
        !bodies.iter().any(|id| id == LARGE),
        "a large email's body is never downloaded in the background: {gets:?}"
    );
    // The labelled email's body is asked for once, for both rows.
    assert_eq!(
        bodies.iter().filter(|id| *id == TEXT).count(),
        1,
        "{gets:?}"
    );
    // A textless email is not asked for again and again.
    assert_eq!(
        bodies.iter().filter(|id| *id == TEXTLESS).count(),
        1,
        "{gets:?}"
    );
    // Sizes come first, in batches the size of the indexer's.
    assert!(!gets[0].bodies, "{gets:?}");
    assert!(
        gets.iter()
            .all(|get| get.ids.len() <= crate::INDEX_BATCH_SIZE),
        "{gets:?}"
    );

    // A second pass has nothing to do and never contacts the server.
    let requests = server.requests();
    let again = service
        .index_account_and_wait(account_id)
        .expect("the pass runs");
    assert_eq!(again.indexed, 0, "{again:?}");
    assert_eq!(server.requests(), requests);
}

#[test]
fn a_jmap_account_waits_on_battery_and_metered_links() {
    let server = Server::start();
    let (_runtime, store, service, account_id) = account(&server);
    for (conditions, pause) in [
        (
            PowerConditions {
                on_battery: Some(true),
                metered: Some(false),
            },
            IndexPause::OnBattery,
        ),
        (
            PowerConditions {
                on_battery: Some(false),
                metered: Some(true),
            },
            IndexPause::Metered,
        ),
    ] {
        service.set_power_monitor(Arc::new(Conditions(conditions)));
        let report = service
            .index_account_and_wait(account_id)
            .expect("the pass runs");
        assert_eq!(report.paused, Some(pause));
        assert_eq!(report.indexed, 0);
    }
    assert_eq!(server.requests(), 0, "the server is never contacted");
    assert_eq!(
        store
            .index_progress(account_id)
            .expect("progress")
            .pending(),
        5
    );
}

/// The thread in the Inbox with `subject`.
fn inbox_thread(store: &LocalStore, account_id: i64, subject: &str) -> i64 {
    let inbox = store
        .list_mailboxes(account_id)
        .expect("mailboxes")
        .into_iter()
        .find(|mailbox| mailbox.name == "Inbox")
        .expect("the Inbox")
        .id;
    store
        .list_threads(inbox, 0..50)
        .expect("threads")
        .into_iter()
        .find(|thread| thread.subject == subject)
        .unwrap_or_else(|| panic!("a thread {subject:?}"))
        .id
}

/// Issue #641 (row 35): opening a JMAP email whose body the disk budget
/// evicted downloads the body again, as opening an IMAP or Proton message
/// does, rather than showing the preview until the background indexer
/// reaches it. An email over the background cap downloads too, since the
/// user asked for it, and no size is asked for first.
#[test]
fn opening_a_jmap_email_whose_body_was_evicted_downloads_it_again() {
    let server = Server::start();
    let (runtime, store, service, account_id) = account(&server);

    let thread = inbox_thread(&store, account_id, "Petrel survey");
    runtime
        .block_on(service.hydrate_thread_body_and_wait(account_id, thread))
        .expect("the body downloads");
    let view = store
        .thread_view(thread)
        .expect("the thread loads")
        .expect("the thread");
    assert_eq!(
        view.messages[0].body_text.as_deref(),
        Some("The body names the petrelx only here."),
        "the body is stored again"
    );
    assert!(
        store
            .messages_missing_bodies(thread)
            .expect("the query runs")
            .expect("the thread")
            .is_empty(),
        "nothing is left to download"
    );

    let large = inbox_thread(&store, account_id, "Large scans");
    runtime
        .block_on(service.hydrate_thread_body_and_wait(account_id, large))
        .expect("the body downloads");
    let view = store
        .thread_view(large)
        .expect("the thread loads")
        .expect("the thread");
    assert_eq!(
        view.messages[0].body_text.as_deref(),
        Some("Never fetched."),
        "an opened email is not held to the background cap"
    );

    let gets = server.gets();
    assert_eq!(
        gets,
        [
            EmailGet {
                ids: vec![TEXT.to_owned()],
                bodies: true,
            },
            EmailGet {
                ids: vec![LARGE.to_owned()],
                bodies: true,
            },
        ],
        "one Email/get with the body for each, and no sizes first"
    );
}
