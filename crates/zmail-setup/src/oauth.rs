//! The OAuth2 browser sign-in, step by step: the authorization URL (with
//! PKCE and a random state, from `zmail-auth`), the loopback listener that
//! catches the provider's redirect, and the token exchange.
//!
//! `zmail_auth::OAuth2Client::authorize_interactively` does all three in
//! one call and prints the URL to standard output, which suits the CLI and
//! the GUI's background thread. A terminal UI owns the screen, so it uses
//! [`BrowserSignIn`] instead: it shows [`BrowserSignIn::url`] itself (and
//! opens it with the system's opener), then waits with
//! [`BrowserSignIn::wait`] off its event loop. The loopback listener is
//! bound when the sign-in starts, before the URL is shown, so the
//! browser's redirect never arrives before Zmail listens (#649).
//!
//! The redirect goes to `127.0.0.1` on the machine running Zmail, so it
//! only works when the browser runs there too. Over SSH it can't reach a
//! remote terminal UI ([`REMOTE_LOOPBACK_NOTE`]). Zmail doesn't offer the
//! device flow instead: Google doesn't allow the Gmail scope with it.
//!
//! Zmail ships no OAuth client ID or secret of its own: the user brings
//! their own client (`crate::google` has the guide for Gmail).

use std::net::TcpListener;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use zmail_auth::{AuthorizationRequest, OAuth2Client, TokenSet};

/// How long the loopback listener waits for the browser, as
/// `authorize_interactively` does.
pub const REDIRECT_TIMEOUT: Duration = Duration::from_secs(300);

/// What a terminal UI says when it runs over SSH: the browser's redirect
/// goes to the computer the browser runs on, not to this one.
pub const REMOTE_LOOPBACK_NOTE: &str = "This terminal is connected over SSH. Your browser sends the sign-in back to 127.0.0.1 on the computer the browser runs on, so it can't reach Zmail on this machine. Use an app password instead, or add the account on the computer you're sitting at.";

/// An OAuth2 browser sign-in under way: its authorization request, made
/// once, the client it is for, and the loopback listener the redirect
/// comes back to.
pub struct BrowserSignIn {
    client: OAuth2Client,
    request: AuthorizationRequest,
    cancelled: Arc<AtomicBool>,
    /// Bound when the sign-in starts; `None` when the port was still
    /// taken then, so [`Self::wait`] tries again.
    listener: Option<TcpListener>,
}

/// How long [`BrowserSignIn::wait`] keeps trying to bind a redirect port
/// that was taken when the sign-in started: long enough for the wait of
/// a sign-in just cancelled (Back, then trying again) to notice and free
/// it, which takes it at most a poll interval.
const REBIND_FOR: Duration = Duration::from_secs(2);

/// Stops a [`BrowserSignIn::wait`] from another thread, freeing the
/// loopback port at once rather than when the wait times out.
#[derive(Debug, Clone, Default)]
pub struct CancelSignIn(Arc<AtomicBool>);

impl CancelSignIn {
    /// Stops the wait; it returns an error within a moment.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether [`Self::cancel`] was called, on this handle or a clone.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl std::fmt::Debug for BrowserSignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserSignIn")
            .field("url", &self.request.url)
            .finish_non_exhaustive()
    }
}

impl BrowserSignIn {
    /// Starts a sign-in for `client`: a fresh state and PKCE pair, and the
    /// loopback listener bound on its redirect port.
    pub fn new(client: OAuth2Client) -> Self {
        let listener = client.bind_redirect_listener().ok();
        Self::start(client, listener)
    }

    /// Starts a sign-in whose redirect listener the caller has already
    /// bound, on the client's redirect port (a test binds port 0 and
    /// builds the client for the port it got).
    pub fn with_listener(client: OAuth2Client, listener: TcpListener) -> Self {
        Self::start(client, Some(listener))
    }

    fn start(client: OAuth2Client, listener: Option<TcpListener>) -> Self {
        let request = client.authorization_request();
        Self {
            client,
            request,
            cancelled: Arc::new(AtomicBool::new(false)),
            listener,
        }
    }

    /// A handle that stops [`Self::wait`] from another thread.
    pub fn canceller(&self) -> CancelSignIn {
        CancelSignIn(self.cancelled.clone())
    }

    /// The URL the user opens in a browser. It carries the client ID, the
    /// redirect address, the scopes and the PKCE challenge, never the
    /// client secret.
    pub fn url(&self) -> &str {
        &self.request.url
    }

    /// The loopback address the provider redirects to.
    pub fn redirect_uri(&self) -> String {
        self.client.redirect_uri()
    }

    /// Waits for the redirect (up to `timeout`, or until cancelled), checks
    /// its state and exchanges the code for tokens. Blocks; run it off the
    /// UI thread.
    pub fn wait(mut self, timeout: Duration) -> Result<(OAuth2Client, TokenSet)> {
        let cancelled = self.cancelled.clone();
        let listener = match self.listener.take() {
            Some(listener) => listener,
            None => self.rebind().context("the browser sign-in didn't finish")?,
        };
        let code = self
            .client
            .listen_for_redirect_on(listener, &self.request.state, timeout, || {
                cancelled.load(Ordering::Relaxed)
            })
            .context("the browser sign-in didn't finish")?;
        let tokens = self
            .client
            .exchange_code(&code, &self.request.pkce)
            .context("the provider didn't accept the sign-in")?;
        Ok((self.client, tokens))
    }
}

impl BrowserSignIn {
    /// Binds the redirect port that was taken when the sign-in started,
    /// trying for [`REBIND_FOR`].
    fn rebind(&self) -> Result<TcpListener> {
        let until = Instant::now() + REBIND_FOR;
        loop {
            match self.client.bind_redirect_listener() {
                Ok(listener) => return Ok(listener),
                Err(_) if Instant::now() < until && !self.cancelled.load(Ordering::Relaxed) => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => return Err(error),
            }
        }
    }
}

/// Whether this process runs in an SSH session (`SSH_CONNECTION` or
/// `SSH_TTY` is set), where the browser redirect can't reach it.
pub fn over_ssh() -> bool {
    ["SSH_CONNECTION", "SSH_TTY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    use zmail_auth::OAuth2Client;

    use super::BrowserSignIn;

    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .map(|address| address.port())
            .expect("a free port")
    }

    fn client(port: u16) -> OAuth2Client {
        OAuth2Client {
            client_id: "client-1".to_owned(),
            client_secret: Some("not-in-the-url".to_owned()),
            authorization_endpoint: "https://provider.test/authorize".to_owned(),
            token_endpoint: "http://127.0.0.1:9/token".to_owned(),
            scopes: vec!["email".to_owned()],
            redirect_port: port,
            extra_authorize_params: Vec::new(),
        }
    }

    #[test]
    fn the_url_carries_pkce_and_state_but_never_the_secret() {
        let sign_in = BrowserSignIn::new(client(8357));
        let url = sign_in.url();
        assert!(url.starts_with("https://provider.test/authorize?"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state="));
        assert!(!url.contains("not-in-the-url"));
        assert_eq!(sign_in.redirect_uri(), "http://127.0.0.1:8357/callback");
        assert!(!format!("{sign_in:?}").contains("not-in-the-url"));
    }

    #[test]
    fn a_redirect_with_the_wrong_state_is_refused() {
        // Bound before the sign-in starts (#649), so the forged redirect
        // below connects at once, whenever the wait gets going.
        let listener = TcpListener::bind("127.0.0.1:0").expect("a listener binds");
        let port = listener.local_addr().expect("its address").port();
        let sign_in = BrowserSignIn::with_listener(client(port), listener);
        let cancel = sign_in.canceller();
        // A forged state is answered with a 400 and the wait goes on; the
        // test ends it by cancelling, so the deadline never matters.
        let waiting = std::thread::spawn(move || sign_in.wait(Duration::from_secs(30)));
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("the listener is bound");
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .expect("the read timeout is set");
        stream
            .write_all(b"GET /callback?code=abc&state=forged HTTP/1.1\r\n\r\n")
            .expect("the redirect is sent");
        let mut answer = String::new();
        let read = stream.read_to_string(&mut answer);
        assert!(
            answer.starts_with("HTTP/1.1 400"),
            "read: {read:?}, answer: {answer}"
        );
        if waiting.is_finished() {
            let ended = waiting.join().expect("the wait ends");
            panic!("a forged state must not end the wait: {ended:?}");
        }
        cancel.cancel();
        let error = waiting
            .join()
            .expect("the wait ends")
            .expect_err("a forged state never signs in");
        assert!(format!("{error:#}").contains("cancelled"), "{error:#}");
    }

    /// The sign-in binds its listener when it starts, before the URL is
    /// shown or the browser opened, so the browser's redirect can never
    /// arrive before Zmail listens (#649).
    #[test]
    fn a_sign_in_listens_from_the_start() {
        let port = free_port();
        let sign_in = BrowserSignIn::new(client(port));
        assert!(
            TcpListener::bind(("127.0.0.1", port)).is_err(),
            "the redirect port is taken as soon as the sign-in starts"
        );
        drop(sign_in);
        assert!(
            TcpListener::bind(("127.0.0.1", port)).is_ok(),
            "and freed with it"
        );
    }

    #[test]
    fn a_cancelled_wait_frees_the_port() {
        let port = free_port();
        let sign_in = BrowserSignIn::new(client(port));
        let cancel = sign_in.canceller();
        let waiting = std::thread::spawn(move || sign_in.wait(Duration::from_secs(60)));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!cancel.is_cancelled());
        cancel.clone().cancel();
        assert!(cancel.is_cancelled(), "every clone sees it");
        let error = waiting
            .join()
            .expect("the wait ends")
            .expect_err("cancelled");
        assert!(format!("{error:#}").contains("cancelled"), "{error:#}");
        assert!(
            TcpListener::bind(("127.0.0.1", port)).is_ok(),
            "the port is free again"
        );
    }
}
