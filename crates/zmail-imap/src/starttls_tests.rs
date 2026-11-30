//! IMAP over STARTTLS (`imap+starttls://`, #225) against a fake server on
//! a loopback port: the connection is upgraded before anything secret is
//! sent, and it never carries on in clear text when the upgrade does not
//! happen.
//!
//! The cases: a server that upgrades properly, one that doesn't offer
//! STARTTLS, one that refuses it, one that answers it and then fails the
//! handshake, one that greets with `PREAUTH`, and one that slips responses
//! into the clear-text stream right after its `OK` (response injection, as
//! in CVE-2011-0411 and its client-side cousins), which must be thrown
//! away rather than read as if they came over TLS. And one that still
//! lists `LOGINDISABLED` over TLS, where a password is never sent but
//! OAuth2 still signs in.

use std::time::Duration;

use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpListener,
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;
use zmail_core::AuthKind;
use zmail_security::tls::test_ca;

use crate::check_sign_in;

/// The password the client signs in with: it must never cross the
/// connection before TLS.
const SECRET: &str = "starttls-secret";

/// How long a fake server waits for the client before giving up.
const SERVER_LIMIT: Duration = Duration::from_secs(10);

/// What the server does when the client sends `STARTTLS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Upgrade {
    /// Answers `OK` and runs the TLS handshake.
    Tls,
    /// Answers `NO`.
    Refuse,
    /// Answers `OK`, then answers the client's handshake in clear text.
    NoHandshake,
    /// Answers `OK` with more responses in the same clear-text write
    /// (made to look like the answers to the client's next commands),
    /// then runs the TLS handshake. Over TLS, it refuses the LOGIN.
    Inject,
}

/// One fake server's behaviour.
#[derive(Debug, Clone, Copy)]
struct Script {
    greeting: &'static str,
    /// The `* CAPABILITY` line it sends before TLS.
    capabilities: &'static str,
    /// The `* CAPABILITY` line it sends over TLS.
    tls_capabilities: &'static str,
    upgrade: Upgrade,
}

const PROPER: Script = Script {
    greeting: "* OK ready",
    capabilities: "* CAPABILITY IMAP4rev1 STARTTLS LOGINDISABLED",
    tls_capabilities: "* CAPABILITY IMAP4rev1 AUTH=PLAIN",
    upgrade: Upgrade::Tls,
};

/// Everything the server received, split at the TLS handshake.
#[derive(Debug, Default)]
struct Transcript {
    /// The command lines received in clear text.
    clear: Vec<String>,
    /// Any bytes received in clear text after `STARTTLS` was answered
    /// (a client that does not upgrade).
    clear_after_starttls: Vec<u8>,
    /// Whether the client had sent more bytes before the handshake.
    pipelined_after_starttls: bool,
    /// The command lines received over TLS.
    encrypted: Vec<String>,
}

impl Transcript {
    fn clear_verbs(&self) -> Vec<String> {
        verbs(&self.clear)
    }

    fn encrypted_verbs(&self) -> Vec<String> {
        verbs(&self.encrypted)
    }

    /// Whether the secret went over the connection in clear text.
    fn leaked_the_secret(&self) -> bool {
        self.clear.iter().any(|line| line.contains(SECRET))
            || String::from_utf8_lossy(&self.clear_after_starttls).contains(SECRET)
    }
}

fn verbs(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|line| line.split_whitespace().nth(1))
        .map(str::to_ascii_uppercase)
        .collect()
}

/// Reads one command line, or `None` at the end of the stream.
async fn read_command<S: AsyncRead + Unpin>(
    socket: &mut BufReader<S>,
) -> std::io::Result<Option<(String, String)>> {
    let mut line = String::new();
    match socket.read_line(&mut line).await {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        // A client that gives up drops the connection without a TLS
        // close_notify.
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let line = line.trim_end().to_owned();
    let tag = line.split_whitespace().next().unwrap_or("*").to_owned();
    Ok(Some((tag, line)))
}

/// Answers commands over TLS until the client goes away.
async fn serve_encrypted<S: AsyncRead + AsyncWrite + Unpin>(
    mut socket: BufReader<S>,
    script: Script,
    transcript: &mut Transcript,
) -> std::io::Result<()> {
    let upgrade = script.upgrade;
    while let Some((tag, line)) = read_command(&mut socket).await? {
        let verb = verbs(std::slice::from_ref(&line)).pop().unwrap_or_default();
        transcript.encrypted.push(line);
        let reply = match verb.as_str() {
            "CAPABILITY" => format!("{}\r\n{tag} OK done\r\n", script.tls_capabilities),
            // SASL (XOAUTH2): one continuation, then the client's
            // response on a line of its own.
            "AUTHENTICATE" => {
                socket.get_mut().write_all(b"+ \r\n").await?;
                socket.get_mut().flush().await?;
                if read_command(&mut socket).await?.is_none() {
                    return Ok(());
                }
                format!("{tag} OK signed in\r\n")
            }
            "LOGIN" if upgrade == Upgrade::Inject => {
                format!("{tag} NO [AUTHENTICATIONFAILED] the real server says no\r\n")
            }
            "LOGIN" => format!("{tag} OK signed in\r\n"),
            "LOGOUT" => format!("* BYE bye\r\n{tag} OK done\r\n"),
            _ => format!("{tag} BAD unexpected\r\n"),
        };
        socket.get_mut().write_all(reply.as_bytes()).await?;
        socket.get_mut().flush().await?;
    }
    Ok(())
}

/// The server's side of one connection.
async fn run_script(script: Script, listener: TcpListener) -> std::io::Result<Transcript> {
    let mut transcript = Transcript::default();
    let (tcp, _) = listener.accept().await?;
    let mut socket = BufReader::new(tcp);
    socket
        .get_mut()
        .write_all(format!("{}\r\n", script.greeting).as_bytes())
        .await?;
    while let Some((tag, line)) = read_command(&mut socket).await? {
        let verb = verbs(std::slice::from_ref(&line)).pop().unwrap_or_default();
        transcript.clear.push(line);
        match verb.as_str() {
            "CAPABILITY" => {
                let reply = format!("{}\r\n{tag} OK done\r\n", script.capabilities);
                socket.get_mut().write_all(reply.as_bytes()).await?;
            }
            "STARTTLS" if script.upgrade == Upgrade::Refuse => {
                let reply = format!("{tag} NO STARTTLS is switched off\r\n");
                socket.get_mut().write_all(reply.as_bytes()).await?;
            }
            "STARTTLS" => {
                let mut reply = format!("{tag} OK begin TLS now\r\n");
                match script.upgrade {
                    // Answers to the CAPABILITY and LOGIN a client would
                    // send next, numbered either way a client might count.
                    Upgrade::Inject => reply.push_str(
                        "* CAPABILITY IMAP4rev1 AUTH=PLAIN INJECTED\r\n\
                         A0001 OK injected\r\nA0002 OK injected\r\n\
                         A0003 OK injected\r\nA0004 OK injected\r\n",
                    ),
                    Upgrade::Tls | Upgrade::Refuse | Upgrade::NoHandshake => {}
                }
                // One write, so the injected lines arrive with the OK.
                socket.get_mut().write_all(reply.as_bytes()).await?;
                socket.get_mut().flush().await?;
                transcript.pipelined_after_starttls = !socket.buffer().is_empty();
                if script.upgrade == Upgrade::NoHandshake {
                    // The client's first handshake bytes, answered in
                    // clear text.
                    let mut hello = [0_u8; 512];
                    let read = socket.read(&mut hello).await?;
                    transcript
                        .clear_after_starttls
                        .extend_from_slice(&hello[..read]);
                    socket
                        .get_mut()
                        .write_all(b"* OK this is not TLS\r\n")
                        .await?;
                    // Whatever else comes, until the client gives up.
                    let _ = socket
                        .read_to_end(&mut transcript.clear_after_starttls)
                        .await;
                    return Ok(transcript);
                }
                let tcp = socket.into_inner();
                let tls = TlsAcceptor::from(test_ca::server_config())
                    .accept(tcp)
                    .await?;
                serve_encrypted(BufReader::new(tls), script, &mut transcript).await?;
                return Ok(transcript);
            }
            "LOGOUT" => {
                let reply = format!("* BYE bye\r\n{tag} OK done\r\n");
                socket.get_mut().write_all(reply.as_bytes()).await?;
            }
            // LOGIN and anything else in clear text: recorded, and
            // accepted, so a client that sends it would carry on.
            _ => {
                let reply = format!("{tag} OK fine\r\n");
                socket.get_mut().write_all(reply.as_bytes()).await?;
            }
        }
        socket.get_mut().flush().await?;
    }
    Ok(transcript)
}

/// Starts a fake server running `script` and returns the
/// `imap+starttls://` endpoint the client signs in to.
async fn serve(script: Script) -> (String, JoinHandle<Transcript>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("address").port();
    let task = tokio::spawn(async move {
        tokio::time::timeout(SERVER_LIMIT, run_script(script, listener))
            .await
            .expect("the client finished in time")
            .expect("the fake server's side")
    });
    (format!("imap+starttls://localhost:{port}"), task)
}

async fn sign_in(endpoint: &str) -> anyhow::Result<()> {
    sign_in_with(endpoint, AuthKind::Password).await
}

async fn sign_in_with(endpoint: &str, auth: AuthKind) -> anyhow::Result<()> {
    test_ca::trust();
    check_sign_in(endpoint, "user", SECRET, auth).await
}

#[tokio::test]
async fn shared_tls_starttls_upgrades_before_signing_in() {
    let (endpoint, server) = serve(PROPER).await;
    sign_in(&endpoint).await.expect("signs in over STARTTLS");
    let transcript = server.await.expect("the server task");

    // CAPABILITY is checked before the upgrade, and nothing but
    // STARTTLS follows it in clear text.
    assert_eq!(transcript.clear_verbs(), ["CAPABILITY", "STARTTLS"]);
    assert!(!transcript.pipelined_after_starttls, "{transcript:?}");
    // After the handshake the capabilities are read again (RFC 3501
    // section 6.2.1), then the password goes, encrypted.
    assert_eq!(
        transcript.encrypted_verbs(),
        ["CAPABILITY", "LOGIN", "LOGOUT"]
    );
    assert!(transcript.encrypted[1].contains(SECRET));
    assert!(!transcript.leaked_the_secret());
}

#[tokio::test]
async fn a_server_that_does_not_offer_starttls_is_refused() {
    let (endpoint, server) = serve(Script {
        capabilities: "* CAPABILITY IMAP4rev1 AUTH=PLAIN",
        ..PROPER
    })
    .await;
    let error = sign_in(&endpoint)
        .await
        .expect_err("no STARTTLS, no connection");
    let message = format!("{error:#}");
    assert!(message.contains("doesn't offer STARTTLS"), "{message}");
    assert!(message.contains("without encryption"), "{message}");
    let transcript = server.await.expect("the server task");
    // The client asked, and stopped there.
    assert_eq!(transcript.clear_verbs(), ["CAPABILITY"]);
    assert!(transcript.encrypted.is_empty());
    assert!(!transcript.leaked_the_secret());
}

#[tokio::test]
async fn a_refused_starttls_stops_the_connection() {
    let (endpoint, server) = serve(Script {
        upgrade: Upgrade::Refuse,
        ..PROPER
    })
    .await;
    let error = sign_in(&endpoint)
        .await
        .expect_err("a refused upgrade, no connection");
    let message = format!("{error:#}");
    assert!(message.contains("refused STARTTLS"), "{message}");
    assert!(message.contains("without encryption"), "{message}");
    let transcript = server.await.expect("the server task");
    assert_eq!(transcript.clear_verbs(), ["CAPABILITY", "STARTTLS"]);
    assert!(!transcript.leaked_the_secret());
}

#[tokio::test]
async fn a_failed_handshake_after_starttls_stops_the_connection() {
    let (endpoint, server) = serve(Script {
        upgrade: Upgrade::NoHandshake,
        ..PROPER
    })
    .await;
    let error = sign_in(&endpoint)
        .await
        .expect_err("no handshake, no connection");
    let message = format!("{error:#}");
    assert!(message.contains("failed to negotiate TLS"), "{message}");
    let transcript = server.await.expect("the server task");
    assert_eq!(transcript.clear_verbs(), ["CAPABILITY", "STARTTLS"]);
    // What followed STARTTLS was the start of a TLS handshake (a
    // ClientHello record), not IMAP in clear text.
    assert_eq!(
        transcript.clear_after_starttls.first(),
        Some(&0x16),
        "{transcript:?}"
    );
    assert!(!transcript.leaked_the_secret());
}

#[tokio::test]
async fn a_preauth_greeting_is_refused() {
    let (endpoint, server) = serve(Script {
        greeting: "* PREAUTH signed in already",
        ..PROPER
    })
    .await;
    let error = sign_in(&endpoint)
        .await
        .expect_err("PREAUTH before TLS, no connection");
    let message = format!("{error:#}");
    assert!(message.contains("before encryption"), "{message}");
    let transcript = server.await.expect("the server task");
    assert!(transcript.clear.is_empty(), "{transcript:?}");
}

/// Responses sent in clear text right after the `OK` to STARTTLS are
/// thrown away with the clear-text connection: the client reads only
/// what comes over TLS. A client that kept them would take the injected
/// `OK`s as the answers to its CAPABILITY and LOGIN, and sign in; this
/// server's real (encrypted) answer to the LOGIN is a refusal.
#[tokio::test]
async fn responses_injected_before_the_handshake_are_discarded() {
    let (endpoint, server) = serve(Script {
        upgrade: Upgrade::Inject,
        ..PROPER
    })
    .await;
    let error = sign_in(&endpoint)
        .await
        .expect_err("the injected OK must not sign in");
    let message = format!("{error:#}");
    assert!(message.contains("the real server says no"), "{message}");
    let transcript = server.await.expect("the server task");
    assert!(!message.contains("injected"), "{message}");
    assert_eq!(transcript.clear_verbs(), ["CAPABILITY", "STARTTLS"]);
    // Both commands were really sent, and answered, over TLS.
    assert_eq!(transcript.encrypted_verbs(), ["CAPABILITY", "LOGIN"]);
    assert!(!transcript.leaked_the_secret());
}

/// A server that still lists `LOGINDISABLED` over TLS takes no password
/// at all (RFC 3501 section 6.2.3), so Zmail says so and never sends
/// one, rather than sending `LOGIN` for the server to refuse.
#[tokio::test]
async fn login_disabled_over_tls_refuses_a_password_without_sending_it() {
    let (endpoint, server) = serve(Script {
        tls_capabilities: "* CAPABILITY IMAP4rev1 AUTH=PLAIN LOGINDISABLED",
        ..PROPER
    })
    .await;
    let error = sign_in(&endpoint)
        .await
        .expect_err("LOGINDISABLED over TLS, no password sign-in");
    let message = format!("{error:#}");
    assert!(message.contains("LOGINDISABLED"), "{message}");
    assert!(
        message.contains("doesn't accept a password, even over TLS"),
        "{message}"
    );
    // Not worded as a wrong password: retyping it would not help.
    assert!(!message.contains("authentication failed"), "{message}");
    let transcript = server.await.expect("the server task");
    assert_eq!(transcript.clear_verbs(), ["CAPABILITY", "STARTTLS"]);
    assert_eq!(transcript.encrypted_verbs(), ["CAPABILITY"]);
    assert!(
        transcript
            .encrypted
            .iter()
            .all(|line| !line.contains(SECRET)),
        "{transcript:?}"
    );
    assert!(!transcript.leaked_the_secret());
}

/// `LOGINDISABLED` turns off only the `LOGIN` command: OAuth2 signs in
/// with `AUTHENTICATE`, which it leaves alone.
#[tokio::test]
async fn login_disabled_over_tls_still_lets_oauth2_sign_in() {
    let (endpoint, server) = serve(Script {
        tls_capabilities: "* CAPABILITY IMAP4rev1 AUTH=XOAUTH2 LOGINDISABLED",
        ..PROPER
    })
    .await;
    sign_in_with(&endpoint, AuthKind::OAuth2)
        .await
        .expect("XOAUTH2 signs in although LOGIN is disabled");
    let transcript = server.await.expect("the server task");
    assert_eq!(transcript.clear_verbs(), ["CAPABILITY", "STARTTLS"]);
    assert_eq!(
        transcript.encrypted_verbs(),
        ["CAPABILITY", "AUTHENTICATE", "LOGOUT"]
    );
    assert!(!transcript.leaked_the_secret());
}
