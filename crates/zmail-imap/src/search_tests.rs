//! What server search sends and how it copes with the answers, against a
//! scripted local server (#170).
//!
//! async-imap 0.12 and imap-proto 0.17 cannot parse `* ESEARCH` (RFC
//! 4731), so the search keeps to plain `UID SEARCH` even when the server
//! advertises `ESEARCH`. Servers answer with `ESEARCH` only when a command
//! asks for it with `RETURN`, so plain `UID SEARCH` never gets one. Should
//! a server send one anyway, the search fails on its own connection, and
//! the caller keeps the local results.

use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use zmail_core::{
    AuthKind, BlobStore, BlobWriter, CachePolicySummary, ProtocolKind, SyncTarget,
    search::SearchQuery,
};

use crate::search_messages;

/// Search never stores attachments.
#[derive(Debug)]
struct NoBlobs;

impl BlobWriter for NoBlobs {
    fn write_blob(&self, logical_name: &str, _contents: &[u8]) -> std::io::Result<String> {
        Ok(logical_name.to_owned())
    }

    fn location(&self) -> &Path {
        Path::new("blobs")
    }
}

fn target(port: u16) -> SyncTarget {
    SyncTarget {
        id: 1,
        display_name: "Scripted".to_owned(),
        protocol: ProtocolKind::Imap,
        auth: AuthKind::Password,
        endpoint: format!("imap://127.0.0.1:{port}"),
        username: "user".to_owned(),
        cache_policy: CachePolicySummary::performance_first(),
        identities: Vec::new(),
        blobs: BlobStore::new(Arc::new(NoBlobs)),
        checkpoint: None,
        oauth2: None,
    }
}

/// A server that advertises `capabilities`, answers each `UID SEARCH`
/// with `search_reply` (untagged lines, before the tagged `OK`), and
/// records every command it receives, a command with a non-synchronizing
/// literal as one string.
struct Scripted {
    port: u16,
    commands: Arc<Mutex<Vec<String>>>,
    task: JoinHandle<()>,
}

impl Scripted {
    async fn start(capabilities: &'static str, search_reply: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let seen = commands.clone();
        let task = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("accept");
            serve(BufReader::new(socket), capabilities, search_reply, &seen).await;
        });
        Self {
            port,
            commands,
            task,
        }
    }

    fn commands(&self) -> Vec<String> {
        self.commands.lock().expect("the commands").clone()
    }

    fn searches(&self) -> Vec<String> {
        self.commands()
            .into_iter()
            .filter(|command| command.contains(" UID SEARCH "))
            .collect()
    }
}

impl Drop for Scripted {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(
    mut socket: BufReader<TcpStream>,
    capabilities: &str,
    search_reply: &str,
    seen: &Mutex<Vec<String>>,
) {
    let greeting = format!("* OK [CAPABILITY {capabilities}] ready\r\n");
    if socket
        .get_mut()
        .write_all(greeting.as_bytes())
        .await
        .is_err()
    {
        return;
    }
    loop {
        let mut command = String::new();
        match socket.read_line(&mut command).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        // A non-synchronizing literal (`{n+}`) carries on without waiting
        // for a continuation: its bytes and the rest of the command follow.
        while command.ends_with("+}\r\n") {
            if socket.read_line(&mut command).await.unwrap_or(0) == 0 {
                return;
            }
        }
        seen.lock()
            .expect("the commands")
            .push(command.trim_end().to_owned());
        let mut words = command.split_whitespace();
        let tag = words.next().unwrap_or("*").to_owned();
        let verb = words.next().unwrap_or_default().to_ascii_uppercase();
        let reply = match verb.as_str() {
            "CAPABILITY" => format!("* CAPABILITY {capabilities}\r\n{tag} OK done\r\n"),
            "EXAMINE" | "SELECT" => format!(
                "* FLAGS (\\Seen \\Flagged)\r\n* 5 EXISTS\r\n* 0 RECENT\r\n\
                 * OK [UIDVALIDITY 7] ok\r\n* OK [UIDNEXT 6] ok\r\n\
                 {tag} OK [READ-ONLY] examined\r\n"
            ),
            "UID" => format!("{search_reply}{tag} OK searched\r\n"),
            "LOGOUT" => format!("* BYE bye\r\n{tag} OK logged out\r\n"),
            _ => format!("{tag} OK done\r\n"),
        };
        if socket.get_mut().write_all(reply.as_bytes()).await.is_err() || verb == "LOGOUT" {
            return;
        }
    }
}

async fn search(server: &Scripted, query: &str) -> anyhow::Result<Vec<String>> {
    let hits = search_messages(
        &target(server.port),
        "secret",
        &SearchQuery::parse(query),
        &["INBOX".to_owned()],
        10,
    )
    .await?;
    Ok(hits.into_iter().map(|hit| hit.remote_id).collect())
}

#[tokio::test]
async fn an_esearch_server_is_still_asked_with_plain_uid_search() {
    let server = Scripted::start("IMAP4rev1 ESEARCH LITERAL+", "* SEARCH 3 5\r\n").await;
    let hits = search(&server, "budget").await.expect("the search runs");
    // Newest first.
    assert_eq!(hits, ["5", "3"]);
    let searches = server.searches();
    assert_eq!(searches.len(), 1, "{searches:?}");
    assert!(
        searches[0].ends_with(" UID SEARCH TEXT \"budget\""),
        "no RETURN options, so the server answers with SEARCH: {searches:?}"
    );
}

#[tokio::test]
async fn search_text_that_spells_return_stays_a_quoted_string() {
    let server = Scripted::start("IMAP4rev1 ESEARCH", "* SEARCH\r\n").await;
    let hits = search(&server, "RETURN (ALL)")
        .await
        .expect("the search runs");
    assert!(hits.is_empty());
    let searches = server.searches();
    assert!(
        searches[0].ends_with(" UID SEARCH TEXT \"RETURN\" TEXT \"(ALL)\""),
        "{searches:?}"
    );
}

#[tokio::test]
async fn non_ascii_text_goes_as_one_utf8_literal_when_the_server_offers_literal_plus() {
    let server = Scripted::start("IMAP4rev1 LITERAL+", "* SEARCH 4\r\n").await;
    let hits = search(&server, "smørrebrød")
        .await
        .expect("the search runs");
    assert_eq!(hits, ["4"]);
    let searches = server.searches();
    assert_eq!(searches.len(), 1, "{searches:?}");
    assert!(
        searches[0].ends_with(" UID SEARCH CHARSET UTF-8 TEXT {12+}\r\nsmørrebrød"),
        "{searches:?}"
    );
}

#[tokio::test]
async fn literal_minus_also_carries_short_utf8_text() {
    let server = Scripted::start("IMAP4rev1 LITERAL-", "* SEARCH 2\r\n").await;
    let hits = search(&server, "from:Zoë").await.expect("the search runs");
    assert_eq!(hits, ["2"]);
    assert!(
        server.searches()[0].ends_with(" UID SEARCH CHARSET UTF-8 FROM {4+}\r\nZoë"),
        "{:?}",
        server.searches()
    );
}

#[tokio::test]
async fn without_literals_non_ascii_text_is_never_sent() {
    let server = Scripted::start("IMAP4rev1", "* SEARCH 1\r\n").await;
    let error = search(&server, "smørrebrød")
        .await
        .expect_err("the search cannot carry the text");
    assert!(
        format!("{error:#}").contains("UTF-8 literals"),
        "the caller keeps local results and says why: {error:#}"
    );
    assert!(server.searches().is_empty(), "{:?}", server.commands());
}

/// Also the canary for the parser: once an async-imap update can read
/// `* ESEARCH`, this search succeeds and the test fails. Then the search
/// can ask for `UID SEARCH RETURN (ALL)` where `ESEARCH` is advertised
/// (#170), and this test should check that answer instead.
#[tokio::test]
async fn an_esearch_answer_fails_only_the_search_and_never_hangs() {
    let server = Scripted::start(
        "IMAP4rev1 ESEARCH",
        "* ESEARCH (TAG \"A4\") UID ALL 3:5\r\n",
    )
    .await;
    let started = Instant::now();
    let error = search(&server, "budget")
        .await
        .expect_err("async-imap cannot read an ESEARCH answer");
    let message = format!("{error:#}");
    assert!(
        message.contains("failed to search IMAP mailbox INBOX") && message.contains("ESEARCH"),
        "{message}"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}
