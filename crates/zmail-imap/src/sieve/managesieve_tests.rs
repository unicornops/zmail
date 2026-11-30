//! The ManageSieve client (RFC 5804) against a scripted server on a
//! loopback port: STARTTLS before anything secret, never clear text
//! when the upgrade doesn't happen, what arrived before the handshake
//! dropped, each sign-in mechanism, literals both ways, and `NO` and
//! `BYE` reported with the server's words.

use std::time::Duration;

use base64::Engine as _;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpListener,
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;
use zmail_core::AuthKind;
use zmail_security::tls::test_ca;

use super::managesieve::{ManageSieve, ScriptEntry, SieveServer, Token, Unreachable, lex};

const SECRET: &str = "sieve-secret";
const SERVER_LIMIT: Duration = Duration::from_secs(10);

/// Dovecot's greeting, more or less: no mechanisms before TLS.
const GREETING: &str = concat!(
    "\"IMPLEMENTATION\" \"Fake Sieve\"\r\n",
    "\"SASL\" \"\"\r\n",
    "\"SIEVE\" \"fileinto vacation date relational\"\r\n",
    "\"STARTTLS\"\r\n",
    "\"VERSION\" \"1.0\"\r\n",
    "OK \"ready\"\r\n",
);

/// The capabilities re-issued over TLS.
const TLS_CAPABILITIES: &str = concat!(
    "\"IMPLEMENTATION\" \"Fake Sieve\"\r\n",
    "\"SASL\" \"PLAIN OAUTHBEARER\"\r\n",
    "\"SIEVE\" \"fileinto vacation date relational\"\r\n",
    "\"VERSION\" \"1.0\"\r\n",
    "OK \"TLS negotiated\"\r\n",
);

/// One step of a scripted server.
#[derive(Debug, Clone)]
enum Step {
    /// Writes these bytes.
    Out(String),
    /// Reads one command (with any literal in it).
    Read,
    /// Runs the TLS handshake.
    Tls,
}

use Step::{Out, Read, Tls};

fn send(text: &str) -> Step {
    Out(text.to_owned())
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T> Io for T where T: AsyncRead + AsyncWrite + Unpin + Send {}

/// What the server received: each command, and whether it came over TLS.
#[derive(Debug, Default)]
struct Transcript {
    clear: Vec<String>,
    encrypted: Vec<String>,
}

impl Transcript {
    fn leaked_the_secret(&self) -> bool {
        let plain = base64::engine::general_purpose::STANDARD
            .encode(format!("\0user@example.test\0{SECRET}"));
        self.clear
            .iter()
            .any(|line| line.contains(SECRET) || line.contains(&plain))
    }
}

/// Reads one command: its line, and a client literal (`{n+}`) in it
/// with the rest of the line after it.
async fn read_command(socket: &mut BufReader<Box<dyn Io>>) -> std::io::Result<Option<String>> {
    let mut command = String::new();
    loop {
        let mut line = String::new();
        match socket.read_line(&mut line).await {
            Ok(0) => return Ok((!command.is_empty()).then_some(command)),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(error) => return Err(error),
        }
        let line = line.trim_end_matches(['\r', '\n']).to_owned();
        let literal = line
            .strip_suffix("+}")
            .and_then(|head| head.rsplit_once('{'))
            .and_then(|(_, length)| length.parse::<usize>().ok());
        command.push_str(&line);
        match literal {
            Some(length) => {
                let mut bytes = vec![0; length];
                socket.read_exact(&mut bytes).await?;
                command.push_str("\r\n");
                command.push_str(&String::from_utf8_lossy(&bytes));
            }
            None => return Ok(Some(command)),
        }
    }
}

/// A server on a free loopback port that runs `steps` on the first
/// connection, then reads until the client goes away.
async fn scripted(steps: Vec<Step>) -> (SieveServer, JoinHandle<Transcript>) {
    test_ca::trust();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("an address").port();
    let server = tokio::spawn(async move {
        let mut transcript = Transcript::default();
        let Ok(Ok((tcp, _))) = tokio::time::timeout(SERVER_LIMIT, listener.accept()).await else {
            return transcript;
        };
        let mut socket = BufReader::new(Box::new(tcp) as Box<dyn Io>);
        let mut encrypted = false;
        for step in steps {
            match step {
                Out(text) => {
                    if socket.get_mut().write_all(text.as_bytes()).await.is_err() {
                        return transcript;
                    }
                    let _ = socket.get_mut().flush().await;
                }
                Read => {
                    let Ok(Ok(Some(command))) =
                        tokio::time::timeout(SERVER_LIMIT, read_command(&mut socket)).await
                    else {
                        return transcript;
                    };
                    if encrypted {
                        transcript.encrypted.push(command);
                    } else {
                        transcript.clear.push(command);
                    }
                }
                Tls => {
                    let tcp = socket.into_inner();
                    let acceptor = TlsAcceptor::from(test_ca::server_config());
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return transcript;
                    };
                    socket = BufReader::new(Box::new(tls) as Box<dyn Io>);
                    encrypted = true;
                }
            }
        }
        // Whatever else the client sends, until it goes away.
        while let Ok(Ok(Some(command))) =
            tokio::time::timeout(SERVER_LIMIT, read_command(&mut socket)).await
        {
            if encrypted {
                transcript.encrypted.push(command);
            } else {
                transcript.clear.push(command);
            }
        }
        transcript
    });
    (
        SieveServer {
            host: "127.0.0.1".to_owned(),
            port,
        },
        server,
    )
}

/// The steps up to a signed-in session over TLS.
fn signed_in() -> Vec<Step> {
    vec![
        send(GREETING),
        Read,
        send("OK \"Begin TLS negotiation now\"\r\n"),
        Tls,
        send(TLS_CAPABILITIES),
        Read,
        send("OK \"Logged in.\"\r\n"),
    ]
}

async fn sign_in(server: &SieveServer) -> ManageSieve {
    let mut session = ManageSieve::connect(server).await.expect("connects");
    session
        .authenticate("user@example.test", SECRET, AuthKind::Password)
        .await
        .expect("signs in");
    session
}

#[tokio::test]
async fn upgrades_with_starttls_before_signing_in() {
    let mut steps = signed_in();
    steps.extend([Read, send("OK \"Logout completed.\"\r\n")]);
    let (server, transcript) = scripted(steps).await;
    let mut session = ManageSieve::connect(&server).await.expect("connects");
    // The capabilities are the ones re-issued over TLS.
    let capabilities = session.capabilities().clone();
    assert_eq!(capabilities.implementation.as_deref(), Some("Fake Sieve"));
    assert_eq!(capabilities.sasl, ["PLAIN", "OAUTHBEARER"]);
    assert!(capabilities.has_extension("vacation"));
    assert!(
        capabilities.has_extension("DATE"),
        "extensions match without case"
    );
    assert!(!capabilities.has_extension("variables"));
    assert_eq!(capabilities.version.as_deref(), Some("1.0"));
    session
        .authenticate("user@example.test", SECRET, AuthKind::Password)
        .await
        .expect("signs in");
    session.logout().await;

    let transcript = transcript.await.expect("the server finishes");
    assert_eq!(transcript.clear, ["STARTTLS"]);
    let plain =
        base64::engine::general_purpose::STANDARD.encode(format!("\0user@example.test\0{SECRET}"));
    assert_eq!(
        transcript.encrypted,
        [
            format!("AUTHENTICATE \"PLAIN\" \"{plain}\""),
            "LOGOUT".to_owned()
        ]
    );
    assert!(!transcript.leaked_the_secret());
}

#[tokio::test]
async fn never_carries_on_in_clear_text() {
    // No STARTTLS offered.
    let without = GREETING.replace("\"STARTTLS\"\r\n", "");
    let (server, transcript) = scripted(vec![send(&without)]).await;
    let error = ManageSieve::connect(&server).await.expect_err("refused");
    assert!(
        format!("{error:#}")
            .contains("doesn't offer STARTTLS, so Zmail won't continue without encryption"),
        "{error:#}"
    );
    let transcript = transcript.await.expect("the server finishes");
    assert!(transcript.clear.is_empty(), "{:?}", transcript.clear);

    // STARTTLS refused.
    let (server, transcript) =
        scripted(vec![send(GREETING), Read, send("NO \"not today\"\r\n")]).await;
    let error = ManageSieve::connect(&server).await.expect_err("refused");
    assert!(
        format!("{error:#}").contains("refused STARTTLS (not today)"),
        "{error:#}"
    );
    let transcript = transcript.await.expect("the server finishes");
    assert_eq!(transcript.clear, ["STARTTLS"]);
    assert!(!transcript.leaked_the_secret());

    // STARTTLS answered, then no handshake: the client gives up.
    let (server, transcript) = scripted(vec![
        send(GREETING),
        Read,
        send("OK \"go\"\r\n"),
        send("not a TLS server hello\r\n"),
    ])
    .await;
    assert!(ManageSieve::connect(&server).await.is_err());
    let transcript = transcript.await.expect("the server finishes");
    assert_eq!(transcript.clear, ["STARTTLS"]);
}

#[tokio::test]
async fn what_came_before_the_handshake_is_never_read() {
    // Capabilities slipped in after the OK, in the same clear-text write,
    // offering a mechanism the real server doesn't.
    let injected = "OK \"go\"\r\n\"SASL\" \"LOGIN\"\r\n\"SIEVE\" \"vacation\"\r\nOK\r\n";
    let (server, _transcript) = scripted(vec![
        send(GREETING),
        Read,
        send(injected),
        Tls,
        send(TLS_CAPABILITIES),
    ])
    .await;
    // Either the handshake fails on bytes it wasn't meant to read, or the
    // capabilities are the ones that came over TLS.
    if let Ok(session) = ManageSieve::connect(&server).await {
        assert_eq!(session.capabilities().sasl, ["PLAIN", "OAUTHBEARER"]);
    }
}

#[tokio::test]
async fn a_closed_port_is_unreachable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("an address").port();
    drop(listener);
    let error = ManageSieve::connect(&SieveServer {
        host: "127.0.0.1".to_owned(),
        port,
    })
    .await
    .expect_err("nothing listens");
    assert!(error.downcast_ref::<Unreachable>().is_some(), "{error:#}");

    // A server that greets with something other than ManageSieve is no
    // ManageSieve server either.
    let (server, _) = scripted(vec![send("* OK IMAP4rev1 ready\r\n")]).await;
    let error = ManageSieve::connect(&server).await.expect_err("not sieve");
    assert!(error.downcast_ref::<Unreachable>().is_some(), "{error:#}");
}

#[tokio::test]
async fn reads_lists_literals_and_refusals() {
    let mut steps = signed_in();
    steps.extend([
        Read,
        send(concat!(
            "\"zmail-vacation\"\r\n",
            "{9}\r\nmy filter ACTIVE\r\n",
            "\"with \\\"quotes\\\"\"\r\n",
            "OK \"Listscripts completed.\"\r\n",
        )),
        Read,
        send("{14}\r\nline one\r\nlast\r\nOK \"Getscript completed.\"\r\n"),
        Read,
        send("OK (WARNINGS) \"line 2: something odd\"\r\n"),
        Read,
        send("NO (QUOTA/MAXSIZE) {19}\r\nThe script\r\nis big.\r\n"),
        Read,
        send("NO \"There is no script by that name.\"\r\n"),
        Read,
        send("BYE \"Disconnected for inactivity.\"\r\n"),
    ]);
    let (server, transcript) = scripted(steps).await;
    let mut session = sign_in(&server).await;

    assert_eq!(
        session.list_scripts().await.expect("listed"),
        [
            ScriptEntry {
                name: "zmail-vacation".to_owned(),
                active: false,
            },
            ScriptEntry {
                name: "my filter".to_owned(),
                active: true,
            },
            ScriptEntry {
                name: "with \"quotes\"".to_owned(),
                active: false,
            },
        ]
    );
    assert_eq!(
        session.get_script("zmail-vacation").await.expect("read"),
        "line one\r\nlast"
    );
    session
        .check_script("keep;\r\n")
        .await
        .expect("warnings are not a refusal");
    let error = session
        .put_script(
            "zmail-vacation",
            "require \"vacation\";\r\nvacation \"x\";\r\n",
        )
        .await
        .expect_err("too big");
    assert_eq!(
        format!("{error:#}"),
        "the ManageSieve server refused PUTSCRIPT: The script is big. (QUOTA/MAXSIZE)"
    );
    let error = session
        .set_active("nope")
        .await
        .expect_err("no such script");
    assert_eq!(
        format!("{error:#}"),
        "the ManageSieve server refused SETACTIVE: There is no script by that name."
    );
    let error = session.set_active("").await.expect_err("bye");
    assert_eq!(
        format!("{error:#}"),
        "the ManageSieve server closed the connection: Disconnected for inactivity."
    );
    drop(session);

    let transcript = transcript.await.expect("the server finishes");
    assert_eq!(
        transcript.encrypted[1..],
        [
            "LISTSCRIPTS".to_owned(),
            "GETSCRIPT \"zmail-vacation\"".to_owned(),
            "CHECKSCRIPT {7+}\r\nkeep;\r\n".to_owned(),
            "PUTSCRIPT \"zmail-vacation\" {36+}\r\nrequire \"vacation\";\r\nvacation \"x\";\r\n"
                .to_owned(),
            "SETACTIVE \"nope\"".to_owned(),
            "SETACTIVE \"\"".to_owned(),
        ]
    );
}

#[tokio::test]
async fn signs_in_with_oauth_when_offered() {
    // OAUTHBEARER (RFC 7628) when the server lists it.
    let mut steps = signed_in();
    steps.extend([Read, send("OK\r\n")]);
    let (server, transcript) = scripted(steps).await;
    let mut session = ManageSieve::connect(&server).await.expect("connects");
    session
        .authenticate("user@example.test", "token-1", AuthKind::OAuth2)
        .await
        .expect("signs in");
    session.logout().await;
    let transcript = transcript.await.expect("the server finishes");
    let bearer = base64::engine::general_purpose::STANDARD
        .encode("n,a=user@example.test,\x01auth=Bearer token-1\x01\x01");
    assert_eq!(
        transcript.encrypted[0],
        format!("AUTHENTICATE \"OAUTHBEARER\" \"{bearer}\"")
    );

    // XOAUTH2 otherwise; a failure's challenge is answered with an empty
    // response, and the server's refusal is the error.
    let capabilities = TLS_CAPABILITIES.replace("PLAIN OAUTHBEARER", "XOAUTH2");
    let (server, transcript) = scripted(vec![
        send(GREETING),
        Read,
        send("OK\r\n"),
        Tls,
        send(&capabilities),
        Read,
        send("\"eyJzdGF0dXMiOiI0MDEifQ==\"\r\n"),
        Read,
        send("NO \"Authentication failed.\"\r\n"),
    ])
    .await;
    let mut session = ManageSieve::connect(&server).await.expect("connects");
    let error = session
        .authenticate("user@example.test", "token-2", AuthKind::OAuth2)
        .await
        .expect_err("refused");
    assert!(
        format!("{error:#}").contains("Authentication failed."),
        "{error:#}"
    );
    drop(session);
    let transcript = transcript.await.expect("the server finishes");
    let xoauth2 = base64::engine::general_purpose::STANDARD
        .encode("user=user@example.test\x01auth=Bearer token-2\x01\x01");
    assert_eq!(
        transcript.encrypted[..2],
        [
            format!("AUTHENTICATE \"XOAUTH2\" \"{xoauth2}\""),
            "\"\"".to_owned()
        ]
    );
}

#[tokio::test]
async fn a_sign_in_the_server_does_not_offer_is_never_tried() {
    let capabilities = TLS_CAPABILITIES.replace("PLAIN OAUTHBEARER", "LOGIN");
    let (server, transcript) = scripted(vec![
        send(GREETING),
        Read,
        send("OK\r\n"),
        Tls,
        send(&capabilities),
    ])
    .await;
    let mut session = ManageSieve::connect(&server).await.expect("connects");
    let error = session
        .authenticate("user@example.test", SECRET, AuthKind::Password)
        .await
        .expect_err("no PLAIN");
    assert_eq!(
        format!("{error:#}"),
        "the ManageSieve server doesn't offer a sign-in Zmail can use (it offers LOGIN)"
    );
    drop(session);
    let transcript = transcript.await.expect("the server finishes");
    assert!(
        transcript.encrypted.is_empty(),
        "{:?}",
        transcript.encrypted
    );
}

#[test]
fn response_lines_lex_into_atoms_strings_and_literals() {
    assert_eq!(
        lex(b"\"a\\\"b\\\\\" ACTIVE {5}").expect("lexes"),
        (
            vec![
                Token::Str(b"a\"b\\".to_vec()),
                Token::Atom("ACTIVE".to_owned())
            ],
            Some(5)
        )
    );
    assert_eq!(
        lex(b"NO (QUOTA/MAXSIZE \"x\") \"too big\"").expect("lexes"),
        (
            vec![
                Token::Atom("NO".to_owned()),
                Token::Open,
                Token::Atom("QUOTA/MAXSIZE".to_owned()),
                Token::Str(b"x".to_vec()),
                Token::Close,
                Token::Str(b"too big".to_vec()),
            ],
            None
        )
    );
    // The server may send a literal the client form ends with too.
    assert_eq!(lex(b"{12+}").expect("lexes"), (vec![], Some(12)));
    for broken in [&b"\"open"[..], b"{12", b"{x}", b"{3} trailing", b"\"a\\"] {
        assert!(
            lex(broken).is_err(),
            "{:?}",
            String::from_utf8_lossy(broken)
        );
    }
}
