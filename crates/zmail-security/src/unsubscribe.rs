//! Unsubscribing from a mailing list (#138), for both frontends: reading
//! a message's `List-Unsubscribe` field (RFC 2369) and its
//! `List-Unsubscribe-Post` field (RFC 8058), deciding what Zmail offers,
//! the words the confirmation and the result use, and which addresses a
//! one-click request may go to.
//!
//! What is offered, from the most to the least automatic:
//!
//! | The message has | Zmail offers |
//! |---|---|
//! | `List-Unsubscribe-Post: List-Unsubscribe=One-Click`, an `https:` address, and a From domain the user's mail server confirmed (`authentication_results::sender_confirmed`) | A one-click request ([`UnsubscribeMethod::OneClick`]), sent after the user confirms |
//! | A `mailto:` address | A new message to it, which the user sends ([`UnsubscribeMethod::Email`]) |
//! | Only an `https:` address | The address, to copy; nothing opens it ([`UnsubscribeMethod::WebPage`]) |
//!
//! RFC 8058 asks for a DKIM signature covering both fields before a
//! one-click request is sent. Zmail does not check DKIM itself: it
//! needs the confirmed From domain instead, the closest check it has, so
//! Proton mail (which keeps no `Authentication-Results`) and mail stored
//! before Zmail kept these fields never get the one-click request. A
//! plain `http:` address is never used, and no address is ever opened in
//! a browser.
//!
//! Every value here comes from the sender: parsing refuses a field it
//! cannot read whole rather than guess at part of it.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::Url;
use zmail_core::threading::MessageHeaders;

use crate::mailto::MailtoDraft;

/// The body of a one-click unsubscribe request (RFC 8058 section 3.1),
/// exactly.
pub const ONE_CLICK_BODY: &str = "List-Unsubscribe=One-Click";

/// The content type of a one-click unsubscribe request.
pub const ONE_CLICK_CONTENT_TYPE: &str = "application/x-www-form-urlencoded";

/// The most addresses a `List-Unsubscribe` field may list. Lists give one
/// or two (a `mailto:` and an `https:`); more is refused whole.
pub const MAX_URIS: usize = 8;

/// The longest address read from a `List-Unsubscribe` field, in bytes.
pub const MAX_URI_LEN: usize = 2048;

/// Why a `List-Unsubscribe` value was not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ListUnsubscribeError {
    /// Something other than an address in angle brackets, a comma, a
    /// comment or white space.
    #[error("text outside angle brackets")]
    Unbracketed,
    /// An angle bracket or a comment that is never closed, or a `<`
    /// inside an address.
    #[error("an unclosed angle bracket or comment")]
    Unclosed,
    /// A control or non-ASCII character inside an address.
    #[error("a character an address can't hold")]
    BadCharacter,
    /// More than [`MAX_URIS`] addresses.
    #[error("too many addresses")]
    TooMany,
    /// An address longer than [`MAX_URI_LEN`].
    #[error("an address that is too long")]
    TooLong,
}

/// The addresses of a `List-Unsubscribe` value (RFC 2369 section 2), in
/// order: each `<...>`, with the white space inside it removed. Commas,
/// white space and comments in parentheses may sit between them.
/// Anything else, or an address with a control or non-ASCII character,
/// refuses the whole value. An empty `<>` is skipped.
pub fn parse_list_unsubscribe(value: &str) -> Result<Vec<String>, ListUnsubscribeError> {
    let mut uris = Vec::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        match ch {
            ' ' | '\t' | '\r' | '\n' | ',' => {}
            '(' => skip_comment(&mut chars)?,
            '<' => {
                let uri = read_uri(&mut chars)?;
                if uri.is_empty() {
                    continue;
                }
                if uris.len() == MAX_URIS {
                    return Err(ListUnsubscribeError::TooMany);
                }
                uris.push(uri);
            }
            _ => return Err(ListUnsubscribeError::Unbracketed),
        }
    }
    Ok(uris)
}

/// Skips a comment whose `(` was just read: nested comments and quoted
/// pairs (`\)`) included (RFC 5322 section 3.2.2).
fn skip_comment(chars: &mut std::str::Chars<'_>) -> Result<(), ListUnsubscribeError> {
    let mut depth = 1_usize;
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                chars.next();
            }
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            }
            _ => {}
        }
    }
    Err(ListUnsubscribeError::Unclosed)
}

/// Reads an address whose `<` was just read, up to its `>`, leaving out
/// the white space folding put inside it.
fn read_uri(chars: &mut std::str::Chars<'_>) -> Result<String, ListUnsubscribeError> {
    let mut uri = String::new();
    for ch in chars.by_ref() {
        match ch {
            '>' => return Ok(uri),
            '<' => return Err(ListUnsubscribeError::Unclosed),
            ' ' | '\t' | '\r' | '\n' => {}
            ch if !ch.is_ascii() || ch.is_ascii_control() => {
                return Err(ListUnsubscribeError::BadCharacter);
            }
            ch => {
                if uri.len() == MAX_URI_LEN {
                    return Err(ListUnsubscribeError::TooLong);
                }
                uri.push(ch);
            }
        }
    }
    Err(ListUnsubscribeError::Unclosed)
}

/// Whether a `List-Unsubscribe-Post` value asks for one-click requests:
/// exactly [`ONE_CLICK_BODY`], with nothing but white space around it.
pub fn is_one_click(post: Option<&str>) -> bool {
    post.is_some_and(|post| post.trim() == ONE_CLICK_BODY)
}

/// The address a one-click request may go to: an `https:` URL with a
/// host and no user name or password in it, without its fragment.
pub fn one_click_url(uri: &str) -> Option<Url> {
    let mut url = Url::parse(uri).ok()?;
    let usable = url.scheme() == "https"
        && url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none();
    usable.then(|| {
        url.set_fragment(None);
        url
    })
}

/// The address and message of a `mailto:` address, read as every mail
/// link is ([`crate::links::link_target`], [`crate::mailto::parse_mailto`]):
/// the first `to` address alone, with its subject and body.
fn email_target(uri: &str) -> Option<(String, MailtoDraft)> {
    let target = crate::links::link_target(uri)?;
    if !target.starts_with("mailto:") {
        return None;
    }
    let draft = crate::mailto::parse_mailto(&target)?;
    let address = draft.to.first()?.trim().to_owned();
    let (local, domain) = address.split_once('@')?;
    if local.is_empty() || domain.is_empty() || address.chars().any(char::is_whitespace) {
        return None;
    }
    let draft = MailtoDraft {
        to: vec![address.clone()],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: draft.subject,
        body: draft.body,
    };
    Some((address, draft))
}

/// Why a list with a web address is not offered the one-click request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoOneClick {
    /// The message has no `List-Unsubscribe-Post: List-Unsubscribe=One-Click`.
    NotOffered,
    /// The user's mail server did not confirm the message is from its
    /// From domain.
    SenderNotConfirmed,
}

/// How a list is left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsubscribeMethod {
    /// Send the one-click request (RFC 8058) to this address.
    OneClick {
        /// The `https:` address ([`one_click_url`]).
        url: Url,
    },
    /// Write to this address: a new message the user sends.
    Email {
        /// The address, as the composer's To.
        address: String,
        /// The message: `to` is `address` alone, with the subject and body
        /// the list asked for; never a Cc or Bcc.
        draft: MailtoDraft,
    },
    /// A web page only: shown, to copy, and never opened.
    WebPage {
        /// The `https:` address.
        url: Url,
        /// Why it is not a one-click request.
        why: NoOneClick,
    },
}

/// What Zmail offers to unsubscribe from a message's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsubscribe {
    /// The From domain, which names the list in the wording.
    pub list: String,
    /// How it is left.
    pub method: UnsubscribeMethod,
    /// The user's mail server confirmed the message is from `list`.
    pub sender_confirmed: bool,
}

/// What to offer for a message from `sender` (as stored, `Name
/// <address>`) with `headers`, or `None` when it has no address Zmail
/// will use (no `List-Unsubscribe`, one it cannot read, only `http:` or
/// unusable addresses), or its sender has no domain.
pub fn unsubscribe_offer(sender: &str, headers: &MessageHeaders) -> Option<Unsubscribe> {
    let list = crate::sender_safety::from_domain(sender)?;
    let uris = parse_list_unsubscribe(headers.list_unsubscribe.as_deref()?).ok()?;
    let web = uris.iter().find_map(|uri| one_click_url(uri));
    let email = uris.iter().find_map(|uri| email_target(uri));
    let sender_confirmed = crate::authentication_results::sender_confirmed(
        sender,
        headers.authentication_results.as_deref(),
    );
    let one_click = is_one_click(headers.list_unsubscribe_post.as_deref());
    let method = match (web, email) {
        (Some(url), _) if one_click && sender_confirmed => UnsubscribeMethod::OneClick { url },
        (_, Some((address, draft))) => UnsubscribeMethod::Email { address, draft },
        (Some(url), None) => UnsubscribeMethod::WebPage {
            url,
            why: if one_click {
                NoOneClick::SenderNotConfirmed
            } else {
                NoOneClick::NotOffered
            },
        },
        (None, None) => return None,
    };
    Some(Unsubscribe {
        list,
        method,
        sender_confirmed,
    })
}

impl Unsubscribe {
    /// The confirmation's title.
    pub fn title(&self) -> String {
        format!("Unsubscribe from {}?", self.list)
    }

    /// What confirming does, and how the request goes.
    pub fn explanation(&self) -> String {
        match &self.method {
            UnsubscribeMethod::OneClick { url } => format!(
                "Zmail will send an unsubscribe request to {} as a web request. Nothing opens in \
                 your browser.",
                host(url)
            ),
            UnsubscribeMethod::Email { address, .. } => format!(
                "Zmail will open a new email to {address} for you to send. Nothing is sent until \
                 you send it."
            ),
            UnsubscribeMethod::WebPage { url, why } => {
                let reason = match why {
                    NoOneClick::NotOffered => {
                        "This list doesn't take one-click unsubscribe requests.".to_owned()
                    }
                    NoOneClick::SenderNotConfirmed => format!(
                        "Zmail can't confirm this message is from {}, so it won't send an \
                         unsubscribe request for you.",
                        self.list
                    ),
                };
                format!(
                    "{reason} The list's unsubscribe page is on {}. Zmail doesn't open it: copy \
                     the link if you want to open it in your browser.",
                    host(url)
                )
            }
        }
    }

    /// A word of caution when the sender is not confirmed: answering spam
    /// tells its sender the address is read.
    pub fn caution(&self) -> Option<String> {
        (!self.sender_confirmed).then(|| {
            format!(
                "Zmail can't confirm this message is from {}. If you never signed up for it, \
                 unsubscribing tells the sender your address works; deleting it may be safer.",
                self.list
            )
        })
    }

    /// The confirming button, or `None` for a web page, which has none.
    pub fn confirm_label(&self) -> Option<&'static str> {
        match self.method {
            UnsubscribeMethod::OneClick { .. } => Some("Unsubscribe"),
            UnsubscribeMethod::Email { .. } => Some("Write Email"),
            UnsubscribeMethod::WebPage { .. } => None,
        }
    }

    /// The address shown in full under the explanation: the web address,
    /// or the email address.
    pub fn target(&self) -> String {
        match &self.method {
            UnsubscribeMethod::OneClick { url } | UnsubscribeMethod::WebPage { url, .. } => {
                url.to_string()
            }
            UnsubscribeMethod::Email { address, .. } => address.clone(),
        }
    }
}

/// A URL's host, for the wording.
fn host(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_owned()
}

/// Whether a one-click request may connect to `address`: a public unicast
/// address. Loopback, private, link-local, shared (carrier-grade NAT),
/// unique local, documentation, benchmarking, reserved, multicast and
/// broadcast addresses are refused, so a hostile message cannot make
/// Zmail send a request into the user's own network. An IPv6 address
/// that carries an IPv4 one (mapped, compatible, NAT64, 6to4) is judged
/// by the IPv4 address; Teredo addresses are refused.
pub fn is_public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    let refused = a == 0 // "this network"
        || a == 10
        || a == 127
        || (a == 100 && (64..128).contains(&b)) // shared, carrier-grade NAT
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && c == 0) // IETF protocol assignments
        || (a == 192 && b == 0 && c == 2) // documentation
        || (a == 192 && b == 88 && c == 99) // 6to4 relay anycast
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19)) // benchmarking
        || (a == 198 && b == 51 && c == 100) // documentation
        || (a == 203 && b == 0 && c == 113) // documentation
        || a >= 224; // multicast, reserved, broadcast
    !refused
}

fn is_public_v6(address: Ipv6Addr) -> bool {
    let segments = address.segments();
    let v4 = |high: u16, low: u16| {
        let [a, b] = high.to_be_bytes();
        let [c, d] = low.to_be_bytes();
        Ipv4Addr::new(a, b, c, d)
    };
    match segments {
        // IPv4-mapped: judged as the IPv4 address.
        [0, 0, 0, 0, 0, 0xffff, high, low] => is_public_v4(v4(high, low)),
        // Unspecified, loopback and the deprecated IPv4-compatible block.
        [0, 0, 0, 0, 0, 0, _, _] => false,
        // NAT64 (RFC 6052): judged as the IPv4 address it reaches.
        [0x64, 0xff9b, 0, 0, 0, 0, high, low] => is_public_v4(v4(high, low)),
        // 6to4: judged as the IPv4 address it carries.
        [0x2002, high, low, ..] => is_public_v4(v4(high, low)),
        // Teredo, then the rest of the IETF protocol block.
        [0x2001, 0, ..] => false,
        [0x2001, second, ..] if second < 0x0200 => false,
        // Documentation.
        [0x2001, 0x0db8, ..] => false,
        // Discard-only.
        [0x0100, 0, 0, 0, ..] => false,
        [first, ..] => {
            // Global unicast is 2000::/3; everything else (unique local
            // fc00::/7, link-local fe80::/10, site-local fec0::/10,
            // multicast ff00::/8, unassigned) is refused.
            (0x2000..0x4000).contains(&first)
        }
    }
}

/// What became of a one-click request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OneClickOutcome {
    /// The list answered with a 2xx status: it took the request.
    Accepted {
        /// The list's host.
        host: String,
    },
    /// The list answered with an error status.
    Refused {
        /// The list's host.
        host: String,
        /// The HTTP status.
        status: u16,
    },
    /// The list answered with a redirect, which Zmail does not follow
    /// (RFC 8058 section 3.2: the list must not redirect).
    Redirected {
        /// The list's host.
        host: String,
        /// The HTTP status.
        status: u16,
    },
    /// The host is, or resolves to, an address [`is_public_address`]
    /// refuses: nothing was sent.
    LocalAddress {
        /// The list's host.
        host: String,
    },
    /// The address is not one [`one_click_url`] accepts: nothing was
    /// sent.
    NotAllowed,
    /// The host's name could not be resolved.
    NotFound {
        /// The list's host.
        host: String,
    },
    /// No secure connection could be made (refused, reset, or a
    /// certificate the system does not trust).
    NoConnection {
        /// The list's host.
        host: String,
    },
    /// The list did not answer in time.
    TimedOut {
        /// The list's host.
        host: String,
    },
}

impl OneClickOutcome {
    /// Whether the list took the request.
    pub fn succeeded(&self) -> bool {
        matches!(self, Self::Accepted { .. })
    }

    /// The result, in a sentence or two.
    pub fn message(&self) -> String {
        match self {
            Self::Accepted { host } => {
                format!("Unsubscribe request sent. {host} accepted it.")
            }
            Self::Refused { host, status } => format!(
                "{host} turned the unsubscribe request down (HTTP {status}). You may still be \
                 subscribed."
            ),
            Self::Redirected { host, status } => format!(
                "{host} answered with a redirect (HTTP {status}), which Zmail doesn't follow. \
                 You may still be subscribed."
            ),
            Self::LocalAddress { host } => format!(
                "Not sent: {host} is on a local or private network, and Zmail never sends \
                 unsubscribe requests there."
            ),
            Self::NotAllowed => {
                "Not sent: Zmail only sends unsubscribe requests to secure (https) addresses."
                    .to_owned()
            }
            Self::NotFound { host } => {
                format!("Not sent: {host} couldn't be found. Check your connection.")
            }
            Self::NoConnection { host } => format!(
                "Not sent: Zmail couldn't make a secure connection to {host}. You may still be \
                 subscribed."
            ),
            Self::TimedOut { host } => format!(
                "{host} didn't answer in time. The request may not have arrived, so you may \
                 still be subscribed."
            ),
        }
    }
}

#[cfg(test)]
mod tests;
