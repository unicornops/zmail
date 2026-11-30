//! Automatic replies over ManageSieve (#138) against a fake server that
//! keeps scripts: Zmail writes, activates and deactivates only its own
//! `zmail-vacation` script, reads only that one back, leaves a server
//! whose own filters are active alone, and refuses days a server without
//! the `date` extension can't keep.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_rustls::TlsAcceptor;
use zmail_core::{
    AuthKind,
    auto_reply::{AutoReply, AutoReplyChange, AutoReplyLimits, NO_DAYS_REFUSAL},
};
use zmail_security::tls::test_ca;

use super::{
    SCRIPT_NAME, SieveAutoReply, SieveUpdate, managesieve::SieveServer, read_auto_reply,
    script::MARKER, update_auto_reply,
};

const LIMIT: Duration = Duration::from_secs(10);

/// What the fake server holds and was asked.
#[derive(Debug, Default)]
struct State {
    scripts: BTreeMap<String, String>,
    active: Option<String>,
    /// Every command after signing in, verb and arguments.
    commands: Vec<Vec<String>>,
    /// Whether anyone signed in.
    signed_in: bool,
    /// The `NO` text PUTSCRIPT answers with, if it refuses.
    refuse_put: Option<&'static str>,
}

impl State {
    /// The commands that change something on the server.
    fn writes(&self) -> Vec<Vec<String>> {
        self.commands
            .iter()
            .filter(|command| {
                matches!(
                    command[0].as_str(),
                    "PUTSCRIPT" | "SETACTIVE" | "DELETESCRIPT" | "RENAMESCRIPT"
                )
            })
            .map(|command| {
                // The script itself is checked on its own.
                command.iter().take(2).cloned().collect()
            })
            .collect()
    }
}

fn words(command: &[&str]) -> Vec<String> {
    command.iter().map(|word| (*word).to_owned()).collect()
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T> Io for T where T: AsyncRead + AsyncWrite + Unpin + Send {}

/// One command's words: atoms, quoted strings unescaped and literals.
async fn read_command(socket: &mut BufReader<Box<dyn Io>>) -> Option<Vec<String>> {
    let mut words = Vec::new();
    loop {
        let mut line = String::new();
        if socket.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        let mut chars = line.chars().peekable();
        let mut literal = None;
        while let Some(&next) = chars.peek() {
            match next {
                ' ' => {
                    chars.next();
                }
                '"' => {
                    chars.next();
                    let mut word = String::new();
                    while let Some(char) = chars.next() {
                        match char {
                            '\\' => word.extend(chars.next()),
                            '"' => break,
                            other => word.push(other),
                        }
                    }
                    words.push(word);
                }
                '{' => {
                    let rest: String = chars.by_ref().collect();
                    literal = rest
                        .trim_start_matches('{')
                        .trim_end_matches('}')
                        .trim_end_matches('+')
                        .parse::<usize>()
                        .ok();
                }
                _ => {
                    let mut word = String::new();
                    while let Some(&char) = chars.peek() {
                        if char == ' ' {
                            break;
                        }
                        word.push(char);
                        chars.next();
                    }
                    words.push(word);
                }
            }
        }
        match literal {
            Some(length) => {
                let mut bytes = vec![0; length];
                socket.read_exact(&mut bytes).await.ok()?;
                words.push(String::from_utf8(bytes).ok()?);
            }
            None => return Some(words),
        }
    }
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A fake server that keeps its scripts in `state`, offering `sieve`'s
/// extensions, for as many connections as the test makes.
async fn fake(sieve: &'static str, state: Arc<Mutex<State>>) -> SieveServer {
    test_ca::trust();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("an address").port();
    let capabilities = move |tls: bool| {
        format!(
            "\"IMPLEMENTATION\" \"Fake Sieve\"\r\n\"SASL\" \"{}\"\r\n\"SIEVE\" \"{sieve}\"\r\n{}\"VERSION\" \"1.0\"\r\n",
            if tls { "PLAIN" } else { "" },
            if tls { "" } else { "\"STARTTLS\"\r\n" },
        )
    };
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let state = state.clone();
            tokio::spawn(async move {
                let mut tcp = tcp;
                let greeting = format!("{}OK \"ready\"\r\n", capabilities(false));
                tcp.write_all(greeting.as_bytes()).await.ok()?;
                let mut clear = BufReader::new(Box::new(tcp) as Box<dyn Io>);
                let command = tokio::time::timeout(LIMIT, read_command(&mut clear))
                    .await
                    .ok()??;
                if command.first().map(String::as_str) != Some("STARTTLS") {
                    return None;
                }
                clear.get_mut().write_all(b"OK \"go\"\r\n").await.ok()?;
                let tls = TlsAcceptor::from(test_ca::server_config())
                    .accept(clear.into_inner())
                    .await
                    .ok()?;
                let mut socket = BufReader::new(Box::new(tls) as Box<dyn Io>);
                let caps = format!("{}OK\r\n", capabilities(true));
                socket.get_mut().write_all(caps.as_bytes()).await.ok()?;
                socket.get_mut().flush().await.ok()?;
                while let Ok(Some(command)) =
                    tokio::time::timeout(LIMIT, read_command(&mut socket)).await
                {
                    let reply = {
                        let mut state = state.lock().expect("the state");
                        answer(&mut state, &command)
                    };
                    socket.get_mut().write_all(reply.as_bytes()).await.ok()?;
                    socket.get_mut().flush().await.ok()?;
                    if command[0] == "LOGOUT" {
                        break;
                    }
                }
                Some(())
            });
        }
    });
    SieveServer {
        host: "127.0.0.1".to_owned(),
        port,
    }
}

fn answer(state: &mut State, command: &[String]) -> String {
    let verb = command[0].to_ascii_uppercase();
    if verb == "LOGOUT" {
        return "OK \"Logout completed.\"\r\n".to_owned();
    }
    if verb == "AUTHENTICATE" {
        state.signed_in = true;
        return "OK \"Logged in.\"\r\n".to_owned();
    }
    if !state.signed_in {
        return "NO \"sign in first\"\r\n".to_owned();
    }
    state.commands.push(command.to_vec());
    let arg = |index: usize| command.get(index).cloned().unwrap_or_default();
    match verb.as_str() {
        "LISTSCRIPTS" => {
            let mut reply = String::new();
            for name in state.scripts.keys() {
                reply.push_str(&quoted(name));
                if state.active.as_deref() == Some(name.as_str()) {
                    reply.push_str(" ACTIVE");
                }
                reply.push_str("\r\n");
            }
            reply + "OK\r\n"
        }
        "GETSCRIPT" => match state.scripts.get(&arg(1)) {
            Some(script) => format!("{{{}}}\r\n{script}\r\nOK\r\n", script.len()),
            None => "NO (NONEXISTENT) \"There is no script by that name.\"\r\n".to_owned(),
        },
        "CHECKSCRIPT" => "OK\r\n".to_owned(),
        "PUTSCRIPT" => match state.refuse_put {
            Some(reason) => format!("NO (QUOTA) {}\r\n", quoted(reason)),
            None => {
                state.scripts.insert(arg(1), arg(2));
                "OK\r\n".to_owned()
            }
        },
        "SETACTIVE" => {
            let name = arg(1);
            if name.is_empty() {
                state.active = None;
                "OK\r\n".to_owned()
            } else if state.scripts.contains_key(&name) {
                state.active = Some(name);
                "OK\r\n".to_owned()
            } else {
                "NO (NONEXISTENT) \"There is no script by that name.\"\r\n".to_owned()
            }
        }
        "DELETESCRIPT" => {
            state.scripts.remove(&arg(1));
            "OK\r\n".to_owned()
        }
        _ => "NO \"unexpected\"\r\n".to_owned(),
    }
}

const FULL: &str = "fileinto reject vacation date relational variables";

async fn read(server: &SieveServer) -> SieveAutoReply {
    read_auto_reply(server, "user@example.test", "secret", AuthKind::Password)
        .await
        .expect("read")
}

async fn update(server: &SieveServer, change: AutoReplyChange) -> anyhow::Result<SieveUpdate> {
    update_auto_reply(
        server,
        "user@example.test",
        "secret",
        AuthKind::Password,
        &change,
    )
    .await
}

fn switch_on() -> AutoReplyChange {
    AutoReplyChange {
        enabled: Some(true),
        from_date: Some(Some("2026-12-19T23:00:00Z".to_owned())),
        to_date: Some(Some("2027-01-04T23:00:00Z".to_owned())),
        subject: Some(Some("Away".to_owned())),
        text_body: Some(Some("Back on 5 January.".to_owned())),
        html_body: None,
    }
}

fn away() -> AutoReply {
    AutoReply {
        enabled: true,
        from_date: Some("2026-12-19T23:00:00Z".to_owned()),
        to_date: Some("2027-01-04T23:00:00Z".to_owned()),
        subject: Some("Away".to_owned()),
        text_body: Some("Back on 5 January.".to_owned()),
        html_body: None,
    }
}

fn shared(state: State) -> Arc<Mutex<State>> {
    Arc::new(Mutex::new(state))
}

#[test]
fn the_server_is_the_imap_host_on_port_4190() {
    for (endpoint, host) in [
        ("imaps://mail.example.test", "mail.example.test"),
        ("imaps://mail.example.test:993", "mail.example.test"),
        ("imap+starttls://127.0.0.1:3243", "127.0.0.1"),
        ("imap://localhost:143", "localhost"),
        ("mail.example.test:993", "mail.example.test"),
        ("mail.example.test", "mail.example.test"),
    ] {
        assert_eq!(
            SieveServer::for_imap_endpoint(endpoint).expect("an endpoint"),
            SieveServer {
                host: host.to_owned(),
                port: 4190,
            },
            "{endpoint}"
        );
    }
}

#[tokio::test]
async fn a_server_without_vacation_or_managesieve_offers_none() {
    let state = shared(State::default());
    let server = fake("fileinto reject", state.clone()).await;
    assert_eq!(read(&server).await, SieveAutoReply::NotOffered);
    assert!(
        matches!(
            update(&server, switch_on()).await,
            Ok(SieveUpdate::NotOffered)
        ),
        "nothing to change"
    );
    assert!(!state.lock().expect("state").signed_in, "never signed in");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let closed = SieveServer {
        host: "127.0.0.1".to_owned(),
        port: listener.local_addr().expect("an address").port(),
    };
    drop(listener);
    assert_eq!(read(&closed).await, SieveAutoReply::NotOffered);
}

#[tokio::test]
async fn switching_on_uploads_and_activates_zmails_script_and_off_deactivates_it() {
    let state = shared(State::default());
    let server = fake(FULL, state.clone()).await;
    // Nothing yet: off, with days.
    assert_eq!(
        read(&server).await,
        SieveAutoReply::Read {
            reply: AutoReply::default(),
            limits: AutoReplyLimits::default(),
        }
    );

    let saved = update(&server, switch_on()).await.expect("saved");
    assert_eq!(
        saved,
        SieveUpdate::Saved {
            reply: away(),
            limits: AutoReplyLimits::default(),
        }
    );
    {
        let state = state.lock().expect("state");
        assert_eq!(
            state.writes(),
            [
                words(&["PUTSCRIPT", SCRIPT_NAME]),
                words(&["SETACTIVE", SCRIPT_NAME]),
            ]
        );
        assert!(
            state
                .commands
                .iter()
                .any(|command| command[0] == "CHECKSCRIPT"),
            "checked before it is stored"
        );
        assert_eq!(state.active.as_deref(), Some(SCRIPT_NAME));
        assert!(state.scripts[SCRIPT_NAME].starts_with(MARKER));
    }
    assert_eq!(
        read(&server).await,
        SieveAutoReply::Read {
            reply: away(),
            limits: AutoReplyLimits::default(),
        }
    );

    // A new message replaces the active script in place.
    state.lock().expect("state").commands.clear();
    let saved = update(
        &server,
        AutoReplyChange {
            text_body: Some(Some("Back on 6 January.".to_owned())),
            ..AutoReplyChange::default()
        },
    )
    .await
    .expect("saved");
    assert!(
        matches!(saved, SieveUpdate::Saved { reply, .. } if reply.text_body.as_deref() == Some("Back on 6 January."))
    );
    assert_eq!(
        state.lock().expect("state").writes(),
        [words(&["PUTSCRIPT", SCRIPT_NAME])]
    );

    // Off: Zmail's script is deactivated and kept, with its message.
    state.lock().expect("state").commands.clear();
    let saved = update(
        &server,
        AutoReplyChange {
            enabled: Some(false),
            ..AutoReplyChange::default()
        },
    )
    .await
    .expect("saved");
    let off = AutoReply {
        enabled: false,
        text_body: Some("Back on 6 January.".to_owned()),
        ..away()
    };
    assert_eq!(
        saved,
        SieveUpdate::Saved {
            reply: off.clone(),
            limits: AutoReplyLimits::default(),
        }
    );
    {
        let state = state.lock().expect("state");
        assert_eq!(
            state.writes(),
            [
                words(&["PUTSCRIPT", SCRIPT_NAME]),
                words(&["SETACTIVE", ""]),
            ]
        );
        assert_eq!(state.active, None);
        assert!(state.scripts.contains_key(SCRIPT_NAME));
    }
    assert_eq!(
        read(&server).await,
        SieveAutoReply::Read {
            reply: off,
            limits: AutoReplyLimits::default(),
        }
    );
}

#[tokio::test]
async fn the_users_own_active_filters_are_left_alone() {
    let filters =
        "require \"fileinto\";\r\nif header :contains \"subject\" \"x\" { fileinto \"X\"; }\r\n";
    let state = shared(State {
        scripts: BTreeMap::from([("my-filters".to_owned(), filters.to_owned())]),
        active: Some("my-filters".to_owned()),
        ..State::default()
    });
    let server = fake(FULL, state.clone()).await;
    let own_filters = AutoReplyLimits {
        own_filters: true,
        ..AutoReplyLimits::default()
    };
    assert_eq!(
        read(&server).await,
        SieveAutoReply::Read {
            reply: AutoReply::default(),
            limits: own_filters,
        }
    );
    assert_eq!(
        update(&server, switch_on()).await.expect("answered"),
        SieveUpdate::OwnFilters {
            reply: AutoReply::default(),
            limits: own_filters,
        }
    );
    let state = state.lock().expect("state");
    assert!(state.writes().is_empty(), "{:?}", state.commands);
    assert!(
        !state
            .commands
            .iter()
            .any(|command| command[0] == "GETSCRIPT"),
        "someone else's script is never read"
    );
    assert_eq!(state.active.as_deref(), Some("my-filters"));
    assert_eq!(state.scripts["my-filters"], filters);
}

#[tokio::test]
async fn zmails_inactive_script_beside_active_filters_is_shown_but_not_switched_on() {
    let mut ours = String::new();
    {
        // Zmail's script from an earlier switch-off.
        let state = shared(State::default());
        let server = fake(FULL, state.clone()).await;
        update(&server, switch_on()).await.expect("saved");
        ours.clone_from(&state.lock().expect("state").scripts[SCRIPT_NAME]);
    }
    let state = shared(State {
        scripts: BTreeMap::from([
            ("my-filters".to_owned(), "keep;\r\n".to_owned()),
            (SCRIPT_NAME.to_owned(), ours),
        ]),
        active: Some("my-filters".to_owned()),
        ..State::default()
    });
    let server = fake(FULL, state.clone()).await;
    let reply = AutoReply {
        enabled: false,
        ..away()
    };
    let limits = AutoReplyLimits {
        own_filters: true,
        ..AutoReplyLimits::default()
    };
    assert_eq!(
        read(&server).await,
        SieveAutoReply::Read {
            reply: reply.clone(),
            limits,
        }
    );
    assert_eq!(
        update(&server, switch_on()).await.expect("answered"),
        SieveUpdate::OwnFilters { reply, limits }
    );
    assert!(state.lock().expect("state").writes().is_empty());
}

#[tokio::test]
async fn a_script_of_zmails_name_that_zmail_did_not_write_is_left_alone() {
    let state = shared(State {
        scripts: BTreeMap::from([(SCRIPT_NAME.to_owned(), "keep;\r\n".to_owned())]),
        ..State::default()
    });
    let server = fake(FULL, state.clone()).await;
    let limits = AutoReplyLimits {
        own_filters: true,
        ..AutoReplyLimits::default()
    };
    assert_eq!(
        read(&server).await,
        SieveAutoReply::Read {
            reply: AutoReply::default(),
            limits,
        }
    );
    assert!(matches!(
        update(&server, switch_on()).await,
        Ok(SieveUpdate::OwnFilters { .. })
    ));
    let state = state.lock().expect("state");
    assert!(state.writes().is_empty());
    assert_eq!(state.scripts[SCRIPT_NAME], "keep;\r\n");
}

#[tokio::test]
async fn a_server_without_dates_refuses_days_and_takes_the_rest() {
    let state = shared(State::default());
    let server = fake("fileinto vacation", state.clone()).await;
    let no_days = AutoReplyLimits {
        no_days: true,
        ..AutoReplyLimits::default()
    };
    assert_eq!(
        read(&server).await,
        SieveAutoReply::Read {
            reply: AutoReply::default(),
            limits: no_days,
        }
    );
    let error = update(&server, switch_on()).await.expect_err("no days");
    assert_eq!(error.to_string(), NO_DAYS_REFUSAL);
    assert!(state.lock().expect("state").writes().is_empty());

    let saved = update(
        &server,
        AutoReplyChange {
            from_date: None,
            to_date: None,
            ..switch_on()
        },
    )
    .await
    .expect("saved");
    assert_eq!(
        saved,
        SieveUpdate::Saved {
            reply: AutoReply {
                from_date: None,
                to_date: None,
                ..away()
            },
            limits: no_days,
        }
    );
    assert!(
        !state.lock().expect("state").scripts[SCRIPT_NAME].contains("currentdate"),
        "no date test on a server without them"
    );
}

#[tokio::test]
async fn a_refused_upload_is_reported_and_nothing_is_switched_on() {
    let state = shared(State {
        refuse_put: Some("Quota exceeded."),
        ..State::default()
    });
    let server = fake(FULL, state.clone()).await;
    let error = update(&server, switch_on()).await.expect_err("refused");
    assert!(
        format!("{error:#}").contains("refused PUTSCRIPT: Quota exceeded. (QUOTA)"),
        "{error:#}"
    );
    let state = state.lock().expect("state");
    assert_eq!(state.writes(), [words(&["PUTSCRIPT", SCRIPT_NAME])]);
    assert_eq!(state.active, None);
}
