//! What a server search may narrow its `Email/query` with, and what each
//! server is known to refuse (#642).
//!
//! RFC 8621 lets a filter hold any condition anywhere, but servers differ:
//! Apache James 3.9 takes a mailbox condition (`inMailbox`,
//! `inMailboxOtherThan`) only in the filter itself or alone directly
//! under a top-level `AND`, and refuses the thread keyword conditions
//! (`someInThreadHaveKeyword`) outright. A search tries the narrowest
//! filter the server is not known to refuse; when the server answers
//! `unsupportedFilter`, it blames one filter feature, remembers that for
//! the server, and asks again with less. So each refused feature costs one
//! wasted request per server and session, and a server whose answers are
//! known is sent one query per mailbox searched, as before.

use std::collections::HashMap;
use std::sync::Mutex;

/// Where a server search looks ([`crate::search_emails`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFolder<'a> {
    /// The whole account.
    Account,
    /// These mailboxes, by the names the mirror stores them under.
    Mailboxes(&'a [String]),
    /// The Flagged virtual folder: conversations with a flagged email,
    /// in any mailbox.
    Flagged,
}

/// The ways a search can narrow its `Email/query` beyond the query's own
/// conditions. A set of them, as a bit set.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Features(u8);

impl Features {
    /// None: the account's query.
    pub(crate) const NONE: Self = Self(0);
    /// `inMailbox` in a *FilterCondition* that is the whole filter.
    pub(crate) const MAILBOX: Self = Self(1);
    /// A mailbox condition (`inMailbox`, `inMailboxOtherThan`) alone
    /// under the top-level `AND`, beside the query's conditions.
    pub(crate) const NESTED_MAILBOX: Self = Self(1 << 1);
    /// `inMailboxOtherThan`, for a negated `in:`.
    pub(crate) const OTHER_THAN: Self = Self(1 << 2);
    /// `someInThreadHaveKeyword`, for Flagged.
    pub(crate) const THREAD_KEYWORD: Self = Self(1 << 3);
    /// Every feature.
    pub(crate) const ALL: Self = Self(0b1111);

    /// The order in which a refusal is blamed on a feature: the one a
    /// server most likely refuses first (James refuses the thread
    /// keyword; nesting is what servers differ on most).
    const BLAME_ORDER: [Self; 4] = [
        Self::THREAD_KEYWORD,
        Self::NESTED_MAILBOX,
        Self::OTHER_THAN,
        Self::MAILBOX,
    ];

    /// Whether every feature of `other` is in the set.
    pub(crate) fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// The set and `other`'s features.
    pub(crate) fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// The set less `other`'s features.
    pub(crate) fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

impl std::fmt::Debug for Features {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = [
            (Self::MAILBOX, "inMailbox"),
            (Self::NESTED_MAILBOX, "nested mailbox"),
            (Self::OTHER_THAN, "inMailboxOtherThan"),
            (Self::THREAD_KEYWORD, "someInThreadHaveKeyword"),
        ];
        formatter
            .debug_set()
            .entries(
                names
                    .iter()
                    .filter(|(feature, _)| self.contains(*feature))
                    .map(|(_, name)| name),
            )
            .finish()
    }
}

/// What one server is known to take and refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Support {
    taken: Features,
    refused: Features,
}

impl Default for Support {
    fn default() -> Self {
        Self {
            taken: Features::NONE,
            refused: Features::NONE,
        }
    }
}

impl Support {
    /// The features a search may use: those not known to be refused.
    pub(crate) fn allowed(self) -> Features {
        Features::ALL.without(self.refused)
    }

    /// The server answered a query that used `used`.
    pub(crate) fn took(&mut self, used: Features) {
        self.taken = self.taken.with(used);
    }

    /// The server answered `unsupportedFilter` to a query that used
    /// `used`: returns the feature to leave out next, and remembers it as
    /// refused unless the server took it before (then something else was
    /// refused, and the feature is left out of this search only). `None`
    /// when the query used none, so there is nothing left to try.
    pub(crate) fn refused(&mut self, used: Features) -> Option<Features> {
        let unknown = Features::BLAME_ORDER
            .into_iter()
            .find(|feature| used.contains(*feature) && !self.taken.contains(*feature));
        if let Some(feature) = unknown {
            self.refused = self.refused.with(feature);
            return Some(feature);
        }
        Features::BLAME_ORDER
            .into_iter()
            .find(|feature| used.contains(*feature))
    }

    /// What two searches learnt about the same server.
    fn merged(self, other: Self) -> Self {
        Self {
            taken: self.taken.with(other.taken),
            refused: self.refused.with(other.refused),
        }
    }
}

/// What each server searched so far is known to refuse, for the session:
/// keep one for the app's run and pass it to every
/// [`crate::search_emails`]. A server is the account's endpoint and user
/// name, so an account moved to another server starts afresh.
#[derive(Debug, Default)]
pub struct SearchFilterMemory {
    servers: Mutex<HashMap<(String, String), Support>>,
}

impl SearchFilterMemory {
    /// What is known about the server at `endpoint` for `username`.
    pub(crate) fn recall(&self, endpoint: &str, username: &str) -> Support {
        self.servers
            .lock()
            .map(|servers| {
                servers
                    .get(&(endpoint.to_owned(), username.to_owned()))
                    .copied()
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    }

    /// Adds what a search learnt about the server at `endpoint` for
    /// `username`; what another search learnt meanwhile stays.
    pub(crate) fn learn(&self, endpoint: &str, username: &str, learnt: Support) {
        if let Ok(mut servers) = self.servers.lock() {
            let known = servers
                .entry((endpoint.to_owned(), username.to_owned()))
                .or_default();
            *known = known.merged(learnt);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Features, SearchFilterMemory, Support};

    #[test]
    fn a_refusal_is_blamed_on_the_likeliest_unknown_feature() {
        let mut support = Support::default();
        let used = Features::OTHER_THAN
            .with(Features::NESTED_MAILBOX)
            .with(Features::THREAD_KEYWORD);
        assert_eq!(support.refused(used), Some(Features::THREAD_KEYWORD));
        assert_eq!(
            support.allowed(),
            Features::ALL.without(Features::THREAD_KEYWORD)
        );

        // A feature the server took is not blamed while another is
        // unknown.
        support.took(Features::NESTED_MAILBOX.with(Features::MAILBOX));
        let used = Features::MAILBOX
            .with(Features::NESTED_MAILBOX)
            .with(Features::OTHER_THAN);
        assert_eq!(support.refused(used), Some(Features::OTHER_THAN));
        assert!(!support.allowed().contains(Features::OTHER_THAN));

        // Only features it took: one is left out of this search, and the
        // server is not marked as refusing it.
        assert_eq!(
            support.refused(Features::MAILBOX.with(Features::NESTED_MAILBOX)),
            Some(Features::NESTED_MAILBOX)
        );
        assert!(support.allowed().contains(Features::NESTED_MAILBOX));

        // Nothing used: nothing left to try.
        assert_eq!(support.refused(Features::NONE), None);
    }

    #[test]
    fn the_memory_is_per_server_and_keeps_what_each_search_learnt() {
        let memory = SearchFilterMemory::default();
        let mut first = memory.recall("https://jmap.example", "me");
        let mut second = memory.recall("https://jmap.example", "me");
        assert_eq!(first, Support::default());
        first.refused(Features::THREAD_KEYWORD);
        second.took(Features::MAILBOX);
        memory.learn("https://jmap.example", "me", first);
        memory.learn("https://jmap.example", "me", second);

        let known = memory.recall("https://jmap.example", "me");
        assert!(!known.allowed().contains(Features::THREAD_KEYWORD));
        assert!(known.taken.contains(Features::MAILBOX));
        assert_eq!(
            memory.recall("https://jmap.example", "you"),
            Support::default()
        );
        assert_eq!(
            memory.recall("https://other.example", "me"),
            Support::default()
        );
    }
}
