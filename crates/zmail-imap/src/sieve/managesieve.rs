//! A small ManageSieve client (RFC 5804), written for Zmail's automatic
//! replies (#138, ADR 0012): the commands they need and no more, over
//! the TLS configuration every mail connection shares (ADR 0009).
//!
//! - The connection is always upgraded with STARTTLS before anything
//!   secret is sent, and never carries on in clear text: a server that
//!   doesn't offer STARTTLS, or refuses it, ends the connection. Whatever
//!   the server sent after its `OK` to STARTTLS and before the handshake
//!   is dropped with the clear-text reader, so it is never read as if it
//!   came over TLS, and the capabilities are the ones re-issued over TLS.
//! - Sign-in is SASL `PLAIN` with a password, or `OAUTHBEARER` (RFC 7628)
//!   else `XOAUTH2` with an OAuth access token, as the server offers.
//! - `LISTSCRIPTS`, `GETSCRIPT`, `CHECKSCRIPT`, `PUTSCRIPT`, `SETACTIVE`,
//!   `DELETESCRIPT` and `LOGOUT`, with quoted strings and literals both
//!   ways (`{n+}` from the client, `{n}` from the server).
//! - `NO` and `BYE` are errors with the server's words, cleaned of
//!   control characters and cut short. Lines, literals and replies are
//!   bounded, and a connection that stops moving fails.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::{TlsConnector, rustls::pki_types::ServerName};
use url::Url;
use zmail_core::AuthKind;
use zmail_security::Zeroizing;

use crate::{ImapIo, stall::StallTimeout};

/// ManageSieve's port (RFC 5804 section 1.8).
pub const MANAGESIEVE_PORT: u16 = 4190;

/// How long connecting may take. Shorter than IMAP's: many IMAP servers
/// have no ManageSieve at all, and a firewall that drops the port
/// shouldn't hold a sync up for long.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the server gets to greet, and to answer LOGOUT.
const GREETING_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a read or write may make no progress.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest line Zmail reads from the server.
const MAX_LINE: usize = 64 * 1024;
/// The longest literal Zmail reads: a script, or an error.
const MAX_LITERAL: usize = 1024 * 1024;
/// The most lines in one reply.
const MAX_REPLY_LINES: usize = 10_000;
/// The longest server text kept in an error.
const MAX_WORDS: usize = 300;
/// Strings longer than this are sent as literals.
const MAX_QUOTED: usize = 1024;

/// Where an account's ManageSieve server listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SieveServer {
    /// The host, the account's IMAP host.
    pub host: String,
    /// The port, [`MANAGESIEVE_PORT`].
    pub port: u16,
}

impl SieveServer {
    /// The ManageSieve server of an IMAP account: the same host as its
    /// IMAP endpoint (`imaps://`, `imap+starttls://`, `imap://` or a bare
    /// `host[:port]`), on port 4190.
    pub fn for_imap_endpoint(endpoint: &str) -> Result<Self> {
        let host = match Url::parse(endpoint) {
            Ok(url) if url.host_str().is_some() => url
                .host_str()
                .map(|host| host.trim_matches(['[', ']']).to_owned())
                .unwrap_or_default(),
            _ => endpoint
                .rsplit_once(':')
                .map_or(endpoint, |(host, _)| host)
                .to_owned(),
        };
        if host.trim().is_empty() {
            bail!("the IMAP endpoint names no host");
        }
        Ok(Self {
            host,
            port: MANAGESIEVE_PORT,
        })
    }
}

impl std::fmt::Display for SieveServer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:{}", self.host, self.port)
    }
}

/// No ManageSieve server answered at the address: nothing listens, it
/// couldn't be reached, or what answered isn't ManageSieve.
#[derive(Debug)]
pub struct Unreachable(String);

impl std::fmt::Display for Unreachable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Unreachable {}

/// What the server says it offers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// `IMPLEMENTATION`, the server software.
    pub implementation: Option<String>,
    /// `SIEVE`, the Sieve extensions.
    pub sieve: Vec<String>,
    /// `SASL`, the sign-in mechanisms.
    pub sasl: Vec<String>,
    /// `STARTTLS`.
    pub starttls: bool,
    /// `VERSION`: a server that lists it has `CHECKSCRIPT`.
    pub version: Option<String>,
}

impl Capabilities {
    /// Whether the server's Sieve has `extension`, whatever its case.
    pub fn has_extension(&self, extension: &str) -> bool {
        self.sieve
            .iter()
            .any(|offered| offered.eq_ignore_ascii_case(extension))
    }

    fn has_sasl(&self, mechanism: &str) -> bool {
        self.sasl
            .iter()
            .any(|offered| offered.eq_ignore_ascii_case(mechanism))
    }

    fn from_lines(lines: &[Vec<Token>]) -> Self {
        let mut capabilities = Self::default();
        for line in lines {
            let mut strings = line.iter().filter_map(|token| match token {
                Token::Str(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
                Token::Atom(atom) => Some(atom.clone()),
                _ => None,
            });
            let Some(name) = strings.next() else {
                continue;
            };
            let value = strings.next();
            let list = |value: Option<String>| {
                value
                    .unwrap_or_default()
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect()
            };
            match name.to_ascii_uppercase().as_str() {
                "IMPLEMENTATION" => capabilities.implementation = value,
                "SIEVE" => capabilities.sieve = list(value),
                "SASL" => capabilities.sasl = list(value),
                "STARTTLS" => capabilities.starttls = true,
                "VERSION" => capabilities.version = value,
                _ => {}
            }
        }
        capabilities
    }
}

/// A script on the server, from `LISTSCRIPTS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptEntry {
    /// Its name.
    pub name: String,
    /// Whether it is the active one (at most one is).
    pub active: bool,
}

/// One piece of a server line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// An atom: `OK`, `ACTIVE`, a response code.
    Atom(String),
    /// A quoted string or a literal, as bytes.
    Str(Vec<u8>),
    /// `(`, opening a response code.
    Open,
    /// `)`, closing it.
    Close,
}

/// Splits one server line (without its CRLF) into tokens, and the length
/// of the literal it ends with, if it does (its bytes follow the line).
pub fn lex(line: &[u8]) -> Result<(Vec<Token>, Option<usize>)> {
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < line.len() {
        match line[index] {
            b' ' | b'\t' => index += 1,
            b'(' => {
                tokens.push(Token::Open);
                index += 1;
            }
            b')' => {
                tokens.push(Token::Close);
                index += 1;
            }
            b'"' => {
                index += 1;
                let mut value = Vec::new();
                loop {
                    match line.get(index) {
                        None => bail!("the ManageSieve server sent an unterminated string"),
                        Some(b'\\') => {
                            let escaped = line.get(index + 1).ok_or_else(|| {
                                anyhow!("the ManageSieve server sent an unterminated string")
                            })?;
                            value.push(*escaped);
                            index += 2;
                        }
                        Some(b'"') => {
                            index += 1;
                            break;
                        }
                        Some(byte) => {
                            value.push(*byte);
                            index += 1;
                        }
                    }
                }
                tokens.push(Token::Str(value));
            }
            b'{' => {
                let close = line[index..]
                    .iter()
                    .position(|byte| *byte == b'}')
                    .map(|offset| index + offset)
                    .ok_or_else(|| anyhow!("the ManageSieve server sent a broken literal"))?;
                if close + 1 != line.len() {
                    bail!("the ManageSieve server sent a literal before the end of a line");
                }
                let digits = &line[index + 1..close];
                let digits = digits.strip_suffix(b"+").unwrap_or(digits);
                if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) || digits.len() > 9 {
                    bail!("the ManageSieve server sent a broken literal");
                }
                let length = std::str::from_utf8(digits)
                    .ok()
                    .and_then(|digits| digits.parse().ok())
                    .ok_or_else(|| anyhow!("the ManageSieve server sent a broken literal"))?;
                return Ok((tokens, Some(length)));
            }
            _ => {
                let start = index;
                while index < line.len()
                    && !matches!(line[index], b' ' | b'\t' | b'(' | b')' | b'"' | b'{')
                {
                    index += 1;
                }
                tokens.push(Token::Atom(
                    String::from_utf8_lossy(&line[start..index]).into_owned(),
                ));
            }
        }
    }
    Ok((tokens, None))
}

/// One line from the server, CRLF dropped; at most [`MAX_LINE`] bytes.
async fn read_raw_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    let read = (&mut *reader)
        .take(MAX_LINE as u64 + 2)
        .read_until(b'\n', &mut line)
        .await
        .context("failed to read from the ManageSieve server")?;
    if read == 0 {
        bail!("the ManageSieve server closed the connection");
    }
    if line.last() != Some(&b'\n') {
        bail!("the ManageSieve server sent a line too long to read");
    }
    line.pop();
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Ok(line)
}

/// One logical line: a line, and each literal it ends with followed by
/// the rest of the line after it.
async fn read_tokens<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut total = 0usize;
    loop {
        let line = read_raw_line(reader).await?;
        let (mut lexed, literal) = lex(&line)?;
        tokens.append(&mut lexed);
        let Some(length) = literal else {
            return Ok(tokens);
        };
        total += length + line.len();
        if length > MAX_LITERAL || total > MAX_LITERAL * 2 {
            bail!("the ManageSieve server sent more than Zmail reads at once");
        }
        let mut bytes = vec![0; length];
        reader
            .read_exact(&mut bytes)
            .await
            .context("failed to read from the ManageSieve server")?;
        tokens.push(Token::Str(bytes));
    }
}

/// How the server ended a reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    No,
    Bye,
}

/// A whole reply: the lines before its status, the status, its response
/// code and its text.
#[derive(Debug)]
struct Reply {
    lines: Vec<Vec<Token>>,
    status: Status,
    code: Option<String>,
    text: String,
}

impl Reply {
    /// The server's words, for an error: the text, then the code.
    fn words(&self) -> String {
        match (&self.code, self.text.is_empty()) {
            (Some(code), false) => format!("{} ({code})", self.text),
            (Some(code), true) => code.clone(),
            (None, _) => self.text.clone(),
        }
    }
}

/// `bytes` from the server, made safe to show: control characters and
/// runs of white space become one space, and it is cut short.
fn server_words(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let cleaned = text
        .chars()
        .map(|char| if char.is_control() { ' ' } else { char })
        .collect::<String>();
    let words = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    match words.char_indices().nth(MAX_WORDS) {
        Some((cut, _)) => format!("{}…", &words[..cut]),
        None => words,
    }
}

/// The status line `tokens`, when they are one.
fn status_of(tokens: &[Token]) -> Option<Status> {
    match tokens.first() {
        Some(Token::Atom(atom)) if atom.eq_ignore_ascii_case("OK") => Some(Status::Ok),
        Some(Token::Atom(atom)) if atom.eq_ignore_ascii_case("NO") => Some(Status::No),
        Some(Token::Atom(atom)) if atom.eq_ignore_ascii_case("BYE") => Some(Status::Bye),
        _ => None,
    }
}

fn status_reply(lines: Vec<Vec<Token>>, status: Status, tokens: &[Token]) -> Reply {
    let mut code = None;
    let mut rest = &tokens[1..];
    if rest.first() == Some(&Token::Open) {
        let close = rest
            .iter()
            .position(|token| *token == Token::Close)
            .unwrap_or(rest.len());
        let words = rest[1..close]
            .iter()
            .map(|token| match token {
                Token::Atom(atom) => server_words(atom.as_bytes()),
                Token::Str(bytes) => server_words(bytes),
                _ => String::new(),
            })
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        code = (!words.is_empty()).then_some(words);
        rest = rest.get(close + 1..).unwrap_or_default();
    }
    let text = rest
        .iter()
        .find_map(|token| match token {
            Token::Str(bytes) => Some(server_words(bytes)),
            _ => None,
        })
        .unwrap_or_default();
    Reply {
        lines,
        status,
        code,
        text,
    }
}

/// Reads a whole reply. A line that is neither a status nor starts with
/// a string is not ManageSieve.
async fn read_reply<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Reply> {
    let mut lines = Vec::new();
    loop {
        let tokens = read_tokens(reader).await?;
        if let Some(status) = status_of(&tokens) {
            return Ok(status_reply(lines, status, &tokens));
        }
        if !matches!(tokens.first(), Some(Token::Str(_))) {
            bail!("the ManageSieve server sent something Zmail can't read");
        }
        lines.push(tokens);
        if lines.len() > MAX_REPLY_LINES {
            bail!("the ManageSieve server sent more than Zmail reads at once");
        }
    }
}

/// A string argument as it goes on the wire: quoted when it can be, a
/// non-synchronising literal otherwise.
fn string_argument(value: &[u8]) -> Vec<u8> {
    let quotable = value.len() <= MAX_QUOTED
        && !value
            .iter()
            .any(|byte| matches!(byte, b'\r' | b'\n' | b'\0'));
    if quotable {
        let mut quoted = Vec::with_capacity(value.len() + 2);
        quoted.push(b'"');
        for byte in value {
            if matches!(byte, b'"' | b'\\') {
                quoted.push(b'\\');
            }
            quoted.push(*byte);
        }
        quoted.push(b'"');
        quoted
    } else {
        literal_argument(value)
    }
}

/// A non-synchronising literal (RFC 5804 section 4), for scripts.
fn literal_argument(value: &[u8]) -> Vec<u8> {
    let mut literal = format!("{{{}+}}\r\n", value.len()).into_bytes();
    literal.extend_from_slice(value);
    literal
}

/// Why a STARTTLS connection stopped before TLS.
fn refuse_clear_text(why: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("{why}, so Zmail won't continue without encryption")
}

type SieveStream = BufReader<StallTimeout<Box<dyn ImapIo>>>;

/// A ManageSieve connection, upgraded to TLS.
#[derive(Debug)]
pub struct ManageSieve {
    stream: SieveStream,
    capabilities: Capabilities,
}

impl ManageSieve {
    /// Connects to `server`, upgrades with STARTTLS and reads the
    /// capabilities again over TLS; not signed in yet. An address where
    /// no ManageSieve server answers is an [`Unreachable`] error.
    pub async fn connect(server: &SieveServer) -> Result<Self> {
        let tcp = match timeout(
            CONNECT_TIMEOUT,
            TcpStream::connect((server.host.as_str(), server.port)),
        )
        .await
        {
            Ok(Ok(tcp)) => tcp,
            Ok(Err(error)) => {
                return Err(Unreachable(format!("failed to connect to {server}: {error}")).into());
            }
            Err(_) => {
                return Err(Unreachable(format!("timed out connecting to {server}")).into());
            }
        };
        let mut clear = BufReader::new(StallTimeout::new(tcp, Some(STALL_TIMEOUT)));
        let greeting = match timeout(GREETING_TIMEOUT, read_reply(&mut clear)).await {
            Ok(Ok(greeting)) if greeting.status == Status::Ok => greeting,
            Ok(Ok(greeting)) => bail!(
                "the ManageSieve server {server} refused the connection: {}",
                greeting.words()
            ),
            Ok(Err(error)) => {
                return Err(Unreachable(format!(
                    "{server} didn't greet as a ManageSieve server: {error:#}"
                ))
                .into());
            }
            Err(_) => {
                return Err(Unreachable(format!("{server} sent no ManageSieve greeting")).into());
            }
        };
        if !Capabilities::from_lines(&greeting.lines).starttls {
            return Err(refuse_clear_text(format!(
                "the ManageSieve server {server} doesn't offer STARTTLS"
            )));
        }
        let stream = clear.get_mut();
        stream
            .write_all(b"STARTTLS\r\n")
            .await
            .and(stream.flush().await)
            .context("failed to send STARTTLS to the ManageSieve server")?;
        let answer = read_reply(&mut clear).await?;
        if answer.status != Status::Ok {
            return Err(refuse_clear_text(format!(
                "the ManageSieve server {server} refused STARTTLS ({})",
                answer.words()
            )));
        }
        // The clear-text reader goes here, with whatever it had read past
        // the OK.
        let tcp = clear.into_inner().into_inner();
        let connector = TlsConnector::from(
            zmail_security::tls::client_config()
                .context("failed to set up TLS for the ManageSieve connection")?,
        );
        let name = ServerName::try_from(server.host.clone())
            .with_context(|| format!("invalid ManageSieve server name {}", server.host))?;
        let tls = timeout(CONNECT_TIMEOUT, connector.connect(name, tcp))
            .await
            .context("timed out while establishing ManageSieve TLS")?
            .with_context(|| format!("failed to negotiate TLS with {server}"))?;
        let mut stream = BufReader::new(StallTimeout::new(
            Box::new(tls) as Box<dyn ImapIo>,
            Some(STALL_TIMEOUT),
        ));
        // The server re-issues its capabilities over TLS (RFC 5804
        // section 2.2); what it said in clear text is forgotten.
        let capabilities = timeout(GREETING_TIMEOUT, read_reply(&mut stream))
            .await
            .context("the ManageSieve server didn't list its capabilities after STARTTLS")??;
        if capabilities.status != Status::Ok {
            bail!(
                "the ManageSieve server {server} ended the connection after STARTTLS: {}",
                capabilities.words()
            );
        }
        Ok(Self {
            stream,
            capabilities: Capabilities::from_lines(&capabilities.lines),
        })
    }

    /// What the server offers, as it said over TLS.
    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    /// Signs in: `PLAIN` with a password; with an OAuth access token,
    /// `OAUTHBEARER`, else `XOAUTH2`. A mechanism the server doesn't
    /// list is never tried.
    pub async fn authenticate(
        &mut self,
        username: &str,
        secret: &str,
        auth: AuthKind,
    ) -> Result<()> {
        let (mechanism, response) = match auth {
            AuthKind::Password if self.capabilities.has_sasl("PLAIN") => (
                "PLAIN",
                Zeroizing::new(format!("\0{username}\0{secret}").into_bytes()),
            ),
            AuthKind::OAuth2 if self.capabilities.has_sasl("OAUTHBEARER") => (
                "OAUTHBEARER",
                Zeroizing::new(
                    format!("n,a={username},\x01auth=Bearer {secret}\x01\x01").into_bytes(),
                ),
            ),
            AuthKind::OAuth2 if self.capabilities.has_sasl("XOAUTH2") => (
                "XOAUTH2",
                Zeroizing::new(
                    format!("user={username}\x01auth=Bearer {secret}\x01\x01").into_bytes(),
                ),
            ),
            AuthKind::ProtonSession => bail!("Proton accounts have no ManageSieve server"),
            _ => bail!(
                "the ManageSieve server doesn't offer a sign-in Zmail can use (it offers {})",
                if self.capabilities.sasl.is_empty() {
                    "none".to_owned()
                } else {
                    self.capabilities.sasl.join(" ")
                }
            ),
        };
        let encoded =
            Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(response.as_slice()));
        let mut command = Zeroizing::new(b"AUTHENTICATE ".to_vec());
        command.extend_from_slice(&string_argument(mechanism.as_bytes()));
        command.push(b' ');
        command.extend_from_slice(&string_argument(encoded.as_bytes()));
        command.extend_from_slice(b"\r\n");
        self.write(&command).await?;
        // A challenge after the initial response is a failure's details
        // (XOAUTH2, OAUTHBEARER): an empty response asks for the
        // server's refusal, and a second one is cancelled.
        let mut challenges = 0;
        loop {
            let tokens = read_tokens(&mut self.stream).await?;
            if let Some(status) = status_of(&tokens) {
                let reply = status_reply(Vec::new(), status, &tokens);
                return match status {
                    Status::Ok => Ok(()),
                    Status::No => Err(anyhow!(
                        "the ManageSieve server refused the sign-in: {}",
                        reply.words()
                    )),
                    Status::Bye => Err(anyhow!(
                        "the ManageSieve server closed the connection: {}",
                        reply.words()
                    )),
                };
            }
            challenges += 1;
            let answer: &[u8] = if challenges == 1 {
                b"\"\"\r\n"
            } else {
                b"\"*\"\r\n"
            };
            self.write(answer).await?;
            if challenges > 2 {
                bail!("the ManageSieve server kept asking during sign-in");
            }
        }
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let stream = self.stream.get_mut();
        stream
            .write_all(bytes)
            .await
            .and(stream.flush().await)
            .context("failed to write to the ManageSieve server")
    }

    /// Sends `verb` with `arguments` (already on-the-wire) and reads its
    /// reply; `NO` and `BYE` are errors with the server's words.
    async fn command(&mut self, verb: &str, arguments: &[Vec<u8>]) -> Result<Reply> {
        let mut command = verb.as_bytes().to_vec();
        for argument in arguments {
            command.push(b' ');
            command.extend_from_slice(argument);
        }
        command.extend_from_slice(b"\r\n");
        self.write(&command).await?;
        let reply = read_reply(&mut self.stream).await?;
        match reply.status {
            Status::Ok => Ok(reply),
            Status::No => Err(anyhow!(
                "the ManageSieve server refused {verb}: {}",
                reply.words()
            )),
            Status::Bye => Err(anyhow!(
                "the ManageSieve server closed the connection: {}",
                reply.words()
            )),
        }
    }

    /// The scripts on the server, and which is active.
    pub async fn list_scripts(&mut self) -> Result<Vec<ScriptEntry>> {
        let reply = self.command("LISTSCRIPTS", &[]).await?;
        Ok(reply
            .lines
            .iter()
            .filter_map(|line| {
                let Some(Token::Str(name)) = line.first() else {
                    return None;
                };
                let active = line[1..].iter().any(
                    |token| matches!(token, Token::Atom(atom) if atom.eq_ignore_ascii_case("ACTIVE")),
                );
                Some(ScriptEntry {
                    name: String::from_utf8_lossy(name).into_owned(),
                    active,
                })
            })
            .collect())
    }

    /// The script named `name`.
    pub async fn get_script(&mut self, name: &str) -> Result<String> {
        let reply = self
            .command("GETSCRIPT", &[string_argument(name.as_bytes())])
            .await?;
        let script = reply
            .lines
            .first()
            .and_then(|line| match line.first() {
                Some(Token::Str(script)) => Some(script.clone()),
                _ => None,
            })
            .ok_or_else(|| anyhow!("the ManageSieve server sent no script"))?;
        String::from_utf8(script).context("the ManageSieve server sent a script that isn't UTF-8")
    }

    /// Asks the server whether `script` is valid, without storing it
    /// (servers that list `VERSION`).
    pub async fn check_script(&mut self, script: &str) -> Result<()> {
        self.command("CHECKSCRIPT", &[literal_argument(script.as_bytes())])
            .await
            .map(|_| ())
    }

    /// Stores `script` as `name`, replacing a script of that name.
    pub async fn put_script(&mut self, name: &str, script: &str) -> Result<()> {
        self.command(
            "PUTSCRIPT",
            &[
                string_argument(name.as_bytes()),
                literal_argument(script.as_bytes()),
            ],
        )
        .await
        .map(|_| ())
    }

    /// Makes `name` the active script; an empty name deactivates them all.
    pub async fn set_active(&mut self, name: &str) -> Result<()> {
        self.command("SETACTIVE", &[string_argument(name.as_bytes())])
            .await
            .map(|_| ())
    }

    /// Removes the script named `name` (never the active one: the server
    /// refuses).
    pub async fn delete_script(&mut self, name: &str) -> Result<()> {
        self.command("DELETESCRIPT", &[string_argument(name.as_bytes())])
            .await
            .map(|_| ())
    }

    /// Says goodbye, briefly; the connection goes either way.
    pub async fn logout(mut self) {
        let _ = timeout(GREETING_TIMEOUT, self.command("LOGOUT", &[])).await;
    }
}
