//! The one-click unsubscribe request (RFC 8058, #138): a `POST` of
//! exactly `List-Unsubscribe=One-Click` to a list's `https:` address,
//! sent only after the user confirms it in either frontend. What is
//! offered and how it is worded is `zmail_security::unsubscribe`.
//!
//! The request carries nothing about the user beyond what the address
//! itself does:
//!
//! - no cookies (there is no cookie store), no credentials (an address
//!   with a user name or password in it is refused), no `Referer`, a
//!   generic `User-Agent` ([`USER_AGENT`]), and no compression;
//! - `https:` only, checked with the operating system's verifier (ADR
//!   0009, `zmail_security::tls::client_config`);
//! - never through a proxy: the proxy would resolve the name, and the
//!   address check below would not apply;
//! - no redirect is followed, to any scheme or host: RFC 8058 section 3.2
//!   says a list must not redirect a one-click request, and a followed
//!   redirect would leave the address check behind. A redirect is
//!   reported as such ([`OneClickOutcome::Redirected`]);
//! - a time limit for the name lookup, the connection and the whole
//!   request ([`ONE_CLICK_TIMEOUT`]), and at most [`MAX_RESPONSE_BYTES`]
//!   of the answer read, then dropped unread: only its status is used.
//!
//! The host's addresses are looked up once, before connecting, and every
//! one must pass `zmail_security::unsubscribe::is_public_address`; the
//! connection is then made to those addresses only, so a name that
//! answers differently the second time (DNS rebinding) cannot point the
//! request into the user's own network. A host written as an address is
//! checked the same way.

use std::{
    future::Future,
    io,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use url::Url;
use zmail_security::unsubscribe::OneClickOutcome;

use crate::SyncService;

/// The `User-Agent` of the request: a browser's generic token, the same
/// for every Zmail user and version.
pub const USER_AGENT: &str = "Mozilla/5.0";

/// How long the whole request may take, answer included.
pub const ONE_CLICK_TIMEOUT: Duration = Duration::from_secs(20);

/// How long the name lookup and the connection may take, each.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The most of the answer that is read before the connection is dropped.
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;

/// A name lookup, in a box so tests can answer with addresses of their
/// own.
pub type Resolving = Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>>;

/// Looks up the addresses of a host for the request.
pub trait HostResolver: Send + Sync {
    /// The addresses of `host`, with `port`.
    fn resolve(&self, host: String, port: u16) -> Resolving;
}

/// The system's resolver.
struct SystemResolver;

impl HostResolver for SystemResolver {
    fn resolve(&self, host: String, port: u16) -> Resolving {
        Box::pin(async move { Ok(tokio::net::lookup_host((host, port)).await?.collect()) })
    }
}

/// How a request is sent: in the app always [`OneClickOptions::default`];
/// tests swap the resolver and the address rule (the seam that lets a
/// loopback test server stand in for a list).
#[derive(Clone)]
pub struct OneClickOptions {
    resolver: Arc<dyn HostResolver>,
    allowed: fn(IpAddr) -> bool,
    timeout: Duration,
    connect_timeout: Duration,
}

impl Default for OneClickOptions {
    fn default() -> Self {
        Self {
            resolver: Arc::new(SystemResolver),
            allowed: zmail_security::unsubscribe::is_public_address,
            timeout: ONE_CLICK_TIMEOUT,
            connect_timeout: CONNECT_TIMEOUT,
        }
    }
}

impl OneClickOptions {
    /// Options with `resolver` for every name and `allowed` deciding
    /// which addresses may be connected to, for tests.
    #[cfg(test)]
    fn for_test(resolver: Arc<dyn HostResolver>, allowed: fn(IpAddr) -> bool) -> Self {
        Self {
            resolver,
            allowed,
            ..Self::default()
        }
    }
}

/// Sends the one-click request to `url` and says what became of it. It
/// never fails: every failure is an outcome to show.
pub async fn send_one_click(url: &Url, options: &OneClickOptions) -> OneClickOutcome {
    // The same rule as what is offered, again: this is the last step
    // before anything leaves the machine.
    let Some(url) = zmail_security::unsubscribe::one_click_url(url.as_str()) else {
        return OneClickOutcome::NotAllowed;
    };
    let (Some(host), Some(port)) = (url.host(), url.port_or_known_default()) else {
        return OneClickOutcome::NotAllowed;
    };
    let shown = url.host_str().unwrap_or_default().to_owned();
    let addresses = match host {
        url::Host::Ipv4(address) => vec![SocketAddr::new(IpAddr::V4(address), port)],
        url::Host::Ipv6(address) => vec![SocketAddr::new(IpAddr::V6(address), port)],
        url::Host::Domain(name) => {
            let lookup = options.resolver.resolve(name.to_owned(), port);
            match tokio::time::timeout(options.connect_timeout, lookup).await {
                Ok(Ok(addresses)) if !addresses.is_empty() => addresses,
                Ok(_) => return OneClickOutcome::NotFound { host: shown },
                Err(_) => return OneClickOutcome::TimedOut { host: shown },
            }
        }
    };
    if !addresses
        .iter()
        .all(|address| (options.allowed)(address.ip()))
    {
        return OneClickOutcome::LocalAddress { host: shown };
    }
    let client = match client(&url, &addresses, options) {
        Ok(client) => client,
        Err(_) => return OneClickOutcome::NoConnection { host: shown },
    };
    let sent = client
        .post(url)
        .header(
            reqwest::header::CONTENT_TYPE,
            zmail_security::unsubscribe::ONE_CLICK_CONTENT_TYPE,
        )
        .body(zmail_security::unsubscribe::ONE_CLICK_BODY)
        .send()
        .await;
    let mut response = match sent {
        Ok(response) => response,
        Err(error) if error.is_timeout() => return OneClickOutcome::TimedOut { host: shown },
        Err(_) => return OneClickOutcome::NoConnection { host: shown },
    };
    let status = response.status();
    // Read a little of the answer, so the list sees the request through,
    // and drop the rest unread. What it says is never shown.
    let mut read = 0;
    while read < MAX_RESPONSE_BYTES {
        match response.chunk().await {
            Ok(Some(chunk)) => read += chunk.len(),
            Ok(None) | Err(_) => break,
        }
    }
    drop(response);
    let code = status.as_u16();
    if status.is_success() {
        OneClickOutcome::Accepted { host: shown }
    } else if status.is_redirection() {
        OneClickOutcome::Redirected {
            host: shown,
            status: code,
        }
    } else {
        OneClickOutcome::Refused {
            host: shown,
            status: code,
        }
    }
}

/// A client for one request to `url`, which connects to `addresses`
/// only.
fn client(
    url: &Url,
    addresses: &[SocketAddr],
    options: &OneClickOptions,
) -> anyhow::Result<reqwest::Client> {
    let tls = zmail_security::tls::client_config()?;
    let mut builder = reqwest::Client::builder()
        .use_preconfigured_tls((*tls).clone())
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .no_proxy()
        .user_agent(USER_AGENT)
        .timeout(options.timeout)
        .connect_timeout(options.connect_timeout)
        .pool_max_idle_per_host(0)
        // A name the overrides below do not answer for is never looked
        // up again: the addresses already checked are the only ones.
        .dns_resolver(Arc::new(NoLookups));
    if let Some(url::Host::Domain(name)) = url.host() {
        builder = builder.resolve_to_addrs(name, addresses);
    }
    Ok(builder.build()?)
}

/// The client's resolver: refuses every name, so only the checked
/// addresses given to `resolve_to_addrs` are ever connected to.
struct NoLookups;

impl reqwest::dns::Resolve for NoLookups {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async { Err("no further name lookups for an unsubscribe request".into()) })
    }
}

impl SyncService {
    /// Sends the one-click unsubscribe request to `url` on the background
    /// runtime ([`send_one_click`] with the app's options), for a
    /// frontend after the user confirmed it.
    pub async fn unsubscribe_one_click_and_wait(&self, url: Url) -> OneClickOutcome {
        let host = url.host_str().unwrap_or_default().to_owned();
        self.inner
            .handle
            .spawn(async move { send_one_click(&url, &OneClickOptions::default()).await })
            .await
            .unwrap_or(OneClickOutcome::NoConnection { host })
    }
}

#[cfg(test)]
mod tests;
