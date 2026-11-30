//! The one-click unsubscribe request (RFC 8058, #138): a `POST` of
//! exactly `List-Unsubscribe=One-Click` to a list's `https:` address,
//! sent only after the user confirms it in either frontend. What is
//! offered and how it is worded is `zmail_security::unsubscribe`.
//!
//! The request carries nothing about the user beyond what the address
//! itself does:
//!
//! - no cookies (there is no cookie store), no credentials (an address
//!   with a user name or password in it is refused), no `Referer`, the
//!   `User-Agent` `Zmail` ([`USER_AGENT`]), and no compression;
//! - `https:` only, checked with the operating system's verifier (ADR
//!   0009, `zmail_security::tls::client_config`);
//! - through the proxy the environment names, when it names one, as
//!   Zmail's other connections go (`HTTPS_PROXY` or `ALL_PROXY`, not for
//!   the hosts in `NO_PROXY`), so a network that only lets traffic out
//!   through a proxy can still unsubscribe (#649). The proxy then looks
//!   the name up and connects itself: the address check below covers the
//!   addresses this computer finds, but not where the proxy connects;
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
//! checked the same way. A name this computer cannot look up (as behind
//! a proxy that does the lookups) is never connected to directly; the
//! request goes only if a proxy takes it.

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

/// The `User-Agent` of the request: Zmail's name, the same for every
/// user and version, so a list sees which program asked (#649).
pub const USER_AGENT: &str = "Zmail";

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

/// Which proxy the request goes through.
#[derive(Debug, Clone)]
enum Proxy {
    /// The one the environment names for `https:` (`HTTPS_PROXY`, else
    /// `ALL_PROXY`), unless the host is in `NO_PROXY`: `reqwest`'s own
    /// rule, as for Zmail's other connections. None when none is named.
    System,
    /// None, whatever the environment says (tests).
    #[cfg(test)]
    Direct,
    /// This one (tests).
    #[cfg(test)]
    Fixed(Url),
}

/// How a request is sent: in the app always [`OneClickOptions::default`];
/// tests swap the resolver, the address rule and the proxy (the seam that
/// lets a loopback test server stand in for a list).
#[derive(Clone)]
pub struct OneClickOptions {
    resolver: Arc<dyn HostResolver>,
    allowed: fn(IpAddr) -> bool,
    timeout: Duration,
    connect_timeout: Duration,
    proxy: Proxy,
}

impl Default for OneClickOptions {
    fn default() -> Self {
        Self {
            resolver: Arc::new(SystemResolver),
            allowed: zmail_security::unsubscribe::is_public_address,
            timeout: ONE_CLICK_TIMEOUT,
            connect_timeout: CONNECT_TIMEOUT,
            proxy: Proxy::System,
        }
    }
}

impl OneClickOptions {
    /// Options with `resolver` for every name and `allowed` deciding
    /// which addresses may be connected to, and no proxy, for tests.
    #[cfg(test)]
    fn for_test(resolver: Arc<dyn HostResolver>, allowed: fn(IpAddr) -> bool) -> Self {
        Self {
            resolver,
            allowed,
            proxy: Proxy::Direct,
            ..Self::default()
        }
    }

    /// The same options, through the proxy at `proxy`, for tests.
    #[cfg(test)]
    fn through_proxy(self, proxy: Url) -> Self {
        Self {
            proxy: Proxy::Fixed(proxy),
            ..self
        }
    }

    /// Whether the request may go through a proxy at all: only then is a
    /// name this computer cannot look up worth trying.
    fn may_use_proxy(&self) -> bool {
        match &self.proxy {
            Proxy::System => true,
            #[cfg(test)]
            Proxy::Direct => false,
            #[cfg(test)]
            Proxy::Fixed(_) => true,
        }
    }
}

/// Sends the one-click request to `url` and says what became of it. It
/// never fails: every failure is an outcome to show.
pub async fn send_one_click(url: &Url, options: &OneClickOptions) -> OneClickOutcome {
    // The lookup counts towards the whole request's time limit.
    let started = tokio::time::Instant::now();
    // The same rule as what is offered, again: this is the last step
    // before anything leaves the machine.
    let Some(url) = zmail_security::unsubscribe::one_click_url(url.as_str()) else {
        return OneClickOutcome::NotAllowed;
    };
    let (Some(host), Some(port)) = (url.host(), url.port_or_known_default()) else {
        return OneClickOutcome::NotAllowed;
    };
    let shown = url.host_str().unwrap_or_default().to_owned();
    // The addresses found, or why none were.
    let (addresses, unresolved) = match host {
        url::Host::Ipv4(address) => (vec![SocketAddr::new(IpAddr::V4(address), port)], None),
        url::Host::Ipv6(address) => (vec![SocketAddr::new(IpAddr::V6(address), port)], None),
        url::Host::Domain(name) => {
            let lookup = options.resolver.resolve(name.to_owned(), port);
            match tokio::time::timeout(options.connect_timeout, lookup).await {
                Ok(Ok(addresses)) if !addresses.is_empty() => (addresses, None),
                Ok(_) => (
                    Vec::new(),
                    Some(OneClickOutcome::NotFound {
                        host: shown.clone(),
                    }),
                ),
                Err(_) => (
                    Vec::new(),
                    Some(OneClickOutcome::TimedOut {
                        host: shown.clone(),
                    }),
                ),
            }
        }
    };
    // Through a proxy too: an address this computer finds on its own
    // network is never sent to, by either way.
    if !addresses
        .iter()
        .all(|address| (options.allowed)(address.ip()))
    {
        return OneClickOutcome::LocalAddress { host: shown };
    }
    // A name this computer can't look up can still be reached through a
    // proxy, which looks it up itself; without one there is no way to it.
    if let Some(outcome) = &unresolved
        && !options.may_use_proxy()
    {
        return outcome.clone();
    }
    let Some(left) = options
        .timeout
        .checked_sub(started.elapsed())
        .filter(|left| !left.is_zero())
    else {
        return OneClickOutcome::TimedOut { host: shown };
    };
    let client = match client(&url, &addresses, left, options) {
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
        // No proxy took it (none is set for this host), so the name could
        // not be looked up: say that, as before trying.
        Err(_) if let Some(outcome) = unresolved => return outcome,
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

/// A client for one request to `url`, which connects directly to
/// `addresses` only, or through a proxy.
fn client(
    url: &Url,
    addresses: &[SocketAddr],
    timeout: Duration,
    options: &OneClickOptions,
) -> anyhow::Result<reqwest::Client> {
    let tls = zmail_security::tls::client_config()?;
    let target = match url.host() {
        Some(url::Host::Domain(name)) => Some(name.to_ascii_lowercase()),
        _ => None,
    };
    let mut builder = reqwest::Client::builder()
        .use_preconfigured_tls((*tls).clone())
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .user_agent(USER_AGENT)
        .timeout(timeout)
        .connect_timeout(options.connect_timeout)
        .pool_max_idle_per_host(0)
        // The list's name is never looked up again: the addresses already
        // checked are the only ones connected to directly, and a proxy
        // looks the name up itself. Only a proxy's own name is looked up.
        .dns_resolver(Arc::new(ProxyLookupsOnly {
            target: target.clone(),
        }));
    builder = match &options.proxy {
        // `reqwest` reads the environment as it builds the client.
        Proxy::System => builder,
        #[cfg(test)]
        Proxy::Direct => builder.no_proxy(),
        #[cfg(test)]
        Proxy::Fixed(proxy) => builder.proxy(reqwest::Proxy::https(proxy.as_str())?),
    };
    if let Some(name) = &target
        && !addresses.is_empty()
    {
        builder = builder.resolve_to_addrs(name, addresses);
    }
    Ok(builder.build()?)
}

/// The client's resolver: refuses the list's name, so a direct connection
/// only ever goes to the checked addresses given to `resolve_to_addrs`,
/// and looks up any other name, which can only be a proxy's.
struct ProxyLookupsOnly {
    /// The list's host name, in lower case (none for an address).
    target: Option<String>,
}

impl reqwest::dns::Resolve for ProxyLookupsOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let name = name.as_str().to_ascii_lowercase();
        if self.target.as_deref() == Some(name.as_str()) {
            return Box::pin(async {
                Err("no further lookups of the list's name for an unsubscribe request".into())
            });
        }
        Box::pin(async move {
            let addresses: Vec<SocketAddr> = tokio::net::lookup_host((name, 0)).await?.collect();
            let addresses: reqwest::dns::Addrs = Box::new(addresses.into_iter());
            Ok(addresses)
        })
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
