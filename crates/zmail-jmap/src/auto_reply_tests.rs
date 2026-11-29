//! Automatic replies against a scripted JMAP server: read only when the
//! session offers them, changed by a patch of what the user changed, and
//! read back as the server holds them.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
};

use serde_json::{Value, json};
use zmail_core::{
    AuthKind,
    auto_reply::{AutoReply, AutoReplyChange},
};

use super::{ServerAutoReply, fetch_auto_reply, update_auto_reply_on};

/// A JMAP server on loopback with one VacationResponse, offered or not.
/// It keeps every request it is sent; `toDate` before `fromDate` is
/// refused, as servers may.
struct FakeServer {
    endpoint: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl FakeServer {
    fn start(offered: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reply = Arc::new(Mutex::new(json!({
            "id": "singleton", "isEnabled": false, "fromDate": null, "toDate": null,
            "subject": null, "textBody": null, "htmlBody": "<p>Old</p>"
        })));
        let (seen, url) = (requests.clone(), base.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                serve(stream, &url, offered, &reply, &seen);
            }
        });
        Self {
            endpoint: base,
            requests,
        }
    }

    fn calls(&self) -> Vec<Value> {
        self.requests
            .lock()
            .expect("the lock")
            .iter()
            .flat_map(|request| {
                request["methodCalls"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .collect()
    }
}

fn serve(
    mut stream: TcpStream,
    base: &str,
    offered: bool,
    reply: &Mutex<Value>,
    requests: &Mutex<Vec<Value>>,
) {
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
    let vacation = "urn:ietf:params:jmap:vacationresponse";
    let answer = if request_line.starts_with("GET") {
        let mut capabilities = json!({
            "urn:ietf:params:jmap:core": {
                "maxSizeUpload": 50_000_000, "maxConcurrentUpload": 4,
                "maxSizeRequest": 10_000_000, "maxConcurrentRequests": 4,
                "maxCallsInRequest": 16, "maxObjectsInGet": 500,
                "maxObjectsInSet": 500, "collationAlgorithms": []
            },
            "urn:ietf:params:jmap:mail": {}
        });
        let mut account = json!({"urn:ietf:params:jmap:mail": {}});
        let mut primary = json!({"urn:ietf:params:jmap:mail": "a1"});
        if offered {
            capabilities[vacation] = json!({});
            account[vacation] = json!({});
            primary[vacation] = json!("a1");
        }
        json!({
            "capabilities": capabilities,
            "accounts": {"a1": {"name": "rob@example.com", "isPersonal": true,
                                 "isReadOnly": false, "accountCapabilities": account}},
            "primaryAccounts": primary,
            "username": "rob@example.com",
            "apiUrl": format!("{base}/api"),
            "downloadUrl": format!("{base}/download/{{accountId}}/{{blobId}}/{{name}}?type={{type}}"),
            "uploadUrl": format!("{base}/upload/{{accountId}}/"),
            "eventSourceUrl": format!("{base}/events?types={{types}}&closeafter={{closeafter}}&ping={{ping}}"),
            "state": "s1"
        })
    } else {
        let request: Value = serde_json::from_slice(&body).expect("a JSON request");
        requests.lock().expect("the lock").push(request.clone());
        let mut responses = Vec::new();
        for call in request["methodCalls"]
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            let mut reply = reply.lock().expect("the lock");
            let response = match call[0].as_str() {
                Some("VacationResponse/get") => json!(["VacationResponse/get",
                    {"accountId": "a1", "state": "v1", "list": [*reply], "notFound": []}, call[2]]),
                Some("VacationResponse/set") => {
                    let patch = &call[1]["update"]["singleton"];
                    let mut next = reply.clone();
                    for (key, value) in patch.as_object().cloned().unwrap_or_default() {
                        next[key] = value;
                    }
                    let backwards = matches!(
                        (next["fromDate"].as_str(), next["toDate"].as_str()),
                        (Some(from), Some(to)) if to < from
                    );
                    if backwards {
                        json!(["VacationResponse/set", {"accountId": "a1", "notUpdated": {
                            "singleton": {"type": "invalidProperties",
                                          "description": "toDate is before fromDate"}
                        }}, call[2]])
                    } else {
                        *reply = next;
                        json!(["VacationResponse/set",
                            {"accountId": "a1", "updated": {"singleton": null}}, call[2]])
                    }
                }
                _ => json!(["error", {"type": "unknownMethod"}, call[2]]),
            };
            responses.push(response);
        }
        json!({"methodResponses": responses, "sessionState": "s1"})
    };
    let body = answer.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
}

async fn connect(server: &FakeServer) -> crate::Connection {
    crate::connect_client(
        &server.endpoint,
        "rob@example.com",
        "pw",
        AuthKind::Password,
    )
    .await
    .expect("the session loads")
}

#[tokio::test]
async fn the_auto_reply_is_read_changed_and_read_back() {
    let server = FakeServer::start(true);
    let client = connect(&server).await;
    let read = fetch_auto_reply(&client).await.expect("read");
    assert_eq!(
        read,
        ServerAutoReply::Read(AutoReply {
            html_body: Some("<p>Old</p>".to_owned()),
            ..AutoReply::default()
        })
    );

    let change = AutoReplyChange {
        enabled: Some(true),
        to_date: Some(Some("2027-01-05T00:00:00Z".to_owned())),
        text_body: Some(Some("Back on 5 January.".to_owned())),
        html_body: Some(None),
        ..AutoReplyChange::default()
    };
    let saved = update_auto_reply_on(&client, &change)
        .await
        .expect("the server takes it");
    assert_eq!(
        saved,
        AutoReply {
            enabled: true,
            to_date: Some("2027-01-05T00:00:00Z".to_owned()),
            text_body: Some("Back on 5 January.".to_owned()),
            ..AutoReply::default()
        },
        "as the server now holds it"
    );
    let calls = server.calls();
    let set = calls
        .iter()
        .find(|call| call[0] == "VacationResponse/set")
        .expect("a set");
    assert_eq!(
        set[1]["update"]["singleton"],
        json!({
            "isEnabled": true,
            "toDate": "2027-01-05T00:00:00Z",
            "textBody": "Back on 5 January.",
            "htmlBody": null
        }),
        "only what changed"
    );
    let requests = server.requests.lock().expect("the lock").clone();
    assert!(
        requests.iter().all(|request| request["using"]
            == json!([
                "urn:ietf:params:jmap:core",
                "urn:ietf:params:jmap:vacationresponse"
            ])),
        "{requests:?}"
    );

    let refused = AutoReplyChange {
        from_date: Some(Some("2027-02-01T00:00:00Z".to_owned())),
        ..AutoReplyChange::default()
    };
    let error = update_auto_reply_on(&client, &refused)
        .await
        .expect_err("refused");
    assert!(
        error.to_string().contains("toDate is before fromDate"),
        "{error}"
    );
}

#[tokio::test]
async fn a_server_without_automatic_replies_is_never_asked() {
    let server = FakeServer::start(false);
    let client = connect(&server).await;
    assert_eq!(
        fetch_auto_reply(&client).await.expect("read"),
        ServerAutoReply::NotOffered
    );
    let error = update_auto_reply_on(
        &client,
        &AutoReplyChange {
            enabled: Some(true),
            ..AutoReplyChange::default()
        },
    )
    .await
    .expect_err("not offered");
    assert_eq!(
        error.to_string(),
        "this account's server doesn't offer automatic replies"
    );
    assert!(server.calls().is_empty(), "{:?}", server.calls());
}
