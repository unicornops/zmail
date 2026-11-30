//! Automatic replies ("out of office", #138): the reply an account's
//! server sends to incoming mail while the user is away.
//!
//! Zmail sets them where the server keeps one: a JMAP server's
//! `VacationResponse` (RFC 8621 section 8), or on an IMAP account a Sieve
//! `vacation` script (RFC 5230) of Zmail's own on the account's
//! ManageSieve server (RFC 5804). The server does the replying, so it
//! happens whether Zmail runs or not. [`AutoReply`] holds the server's
//! values as it last gave them, which the store keeps per account;
//! [`AutoReplyChange`] is what the user changed, sent as a patch so a
//! change made elsewhere to another property survives. A Sieve server
//! can also limit what Zmail may do ([`AutoReplyLimits`]).
//!
//! Dates are the server's text, RFC 3339 instants in UTC. The start is
//! included and the end is not: replies go to mail that arrives at or
//! after `from_date` and before `to_date` (RFC 8621 section 8).

use crate::time::{Stamp, parse_timestamp};

/// An account's automatic reply, as its server holds it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoReply {
    /// Whether the server sends it at all.
    pub enabled: bool,
    /// The first moment it goes out, if it waits for one.
    pub from_date: Option<String>,
    /// The moment it stops, if it does.
    pub to_date: Option<String>,
    /// Its subject; without one the server picks its own.
    pub subject: Option<String>,
    /// The message, as plain text.
    pub text_body: Option<String>,
    /// A formatted version, as HTML, set by another client. Zmail writes
    /// only plain text.
    pub html_body: Option<String>,
}

/// What a Sieve server lets Zmail do with an account's automatic reply,
/// beside the reply itself. A JMAP server has no limits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AutoReplyLimits {
    /// The server can't keep replies to set days: its Sieve has no
    /// `date` (RFC 5260) or `relational` (RFC 5231) extension.
    pub no_days: bool,
    /// Another Sieve script, the user's own mail filters, is active (or
    /// a script of Zmail's name that Zmail didn't write is there), and
    /// Zmail won't change it.
    pub own_filters: bool,
}

/// Why Zmail won't switch automatic replies on beside the user's own
/// active Sieve filters.
pub const OWN_FILTERS_REFUSAL: &str = "Your server already runs its own mail filters. Zmail \
    won't change them, so set automatic replies where you manage those filters, such as your \
    provider's webmail.";

/// Why Zmail won't send days to a server whose Sieve can't keep them.
pub const NO_DAYS_REFUSAL: &str = "This server can't keep automatic replies to set days. Leave \
    the days empty, and switch them off when you are back.";

/// Where an automatic reply stands at some moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoReplyPhase {
    /// Switched off.
    Off,
    /// Switched on, from a start still to come.
    Scheduled,
    /// Going out now.
    On,
    /// Switched on, but its end has passed.
    Ended,
}

impl AutoReplyPhase {
    /// Whether replies go out now.
    pub fn is_on(self) -> bool {
        self == Self::On
    }

    /// Whether replies go out now or will: on, or scheduled.
    pub fn is_pending(self) -> bool {
        matches!(self, Self::On | Self::Scheduled)
    }
}

impl AutoReply {
    /// Where the reply stands at `now`. A date that doesn't read as an
    /// RFC 3339 instant limits nothing.
    pub fn phase_at(&self, now: Stamp) -> AutoReplyPhase {
        if !self.enabled {
            return AutoReplyPhase::Off;
        }
        let instant = |date: &Option<String>| date.as_deref().and_then(parse_timestamp);
        if instant(&self.from_date).is_some_and(|from| now < from) {
            return AutoReplyPhase::Scheduled;
        }
        if instant(&self.to_date).is_some_and(|to| now >= to) {
            return AutoReplyPhase::Ended;
        }
        AutoReplyPhase::On
    }
}

/// What the user changed: each `Some` is a property to set, `Some(None)`
/// one to clear; `None` leaves the server's value alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoReplyChange {
    /// Switch it on or off.
    pub enabled: Option<bool>,
    /// A new start, or none.
    pub from_date: Option<Option<String>>,
    /// A new end, or none.
    pub to_date: Option<Option<String>>,
    /// A new subject, or the server's own.
    pub subject: Option<Option<String>>,
    /// A new message.
    pub text_body: Option<Option<String>>,
    /// A new formatted version, or none (Zmail only clears it).
    pub html_body: Option<Option<String>>,
}

impl AutoReplyChange {
    /// Whether it changes nothing.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// `reply` with this change made to it.
    pub fn applied_to(&self, reply: &AutoReply) -> AutoReply {
        let pick = |change: &Option<Option<String>>, value: &Option<String>| {
            change.clone().unwrap_or_else(|| value.clone())
        };
        AutoReply {
            enabled: self.enabled.unwrap_or(reply.enabled),
            from_date: pick(&self.from_date, &reply.from_date),
            to_date: pick(&self.to_date, &reply.to_date),
            subject: pick(&self.subject, &reply.subject),
            text_body: pick(&self.text_body, &reply.text_body),
            html_body: pick(&self.html_body, &reply.html_body),
        }
    }
}

#[cfg(test)]
mod tests;
