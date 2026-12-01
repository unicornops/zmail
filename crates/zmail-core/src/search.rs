//! The mail search query language.
//!
//! A query is a list of whitespace-separated clauses that must all match:
//!
//! | Clause | Matches |
//! |---|---|
//! | `word` | any indexed text starting with `word` |
//! | `"exact phrase"` | the words in that order |
//! | `from:alice`, `from:"Alice Smith"` | the sender |
//! | `to:bob` | the recipients |
//! | `subject:report` | the subject line |
//! | `has:attachment` | threads with an attachment |
//! | `is:unread`, `is:read`, `is:flagged` (`is:starred`) | thread state |
//! | `in:inbox`, `in:"Project X"`, `in:Clients/Invoices` | a mailbox, by full name, last path segment or role |
//! | `after:2026-01-31`, `before:2026-02-01` | message dates (`YYYY-MM-DD`) |
//! | `after:7d`, `before:2w` | relative dates: days, weeks, months, years ago |
//!
//! `in:` matches a nested mailbox by its full path (`in:Clients/Invoices`)
//! or by the name the folder tree shows for it, the last segment of its
//! path (`in:Invoices`, which also finds `Suppliers/Invoices`); see
//! [`mailbox_matches`].
//!
//! A leading `-` negates any clause (`-word`, `-from:alice`, `-is:unread`).
//! Operator names are case-insensitive. A clause that does not parse as an
//! operator (an unknown name like `foo:bar`, an unknown `is:` value or an
//! invalid date) is kept as plain text, so nothing the user typed is
//! silently dropped.
//!
//! [`SearchQuery::parse`] is pure: it never touches SQL or a server. The
//! local store compiles the parsed clauses into parameterised SQL and an
//! escaped FTS5 expression, and the protocol adapters map them onto IMAP
//! `SEARCH` keys and JMAP `Email/query` filters.

use std::{ops::Range, time::Duration};

use crate::time::{Date, TimeZone};

/// A parsed search query: every clause must match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchQuery {
    /// Clauses in the order they were typed.
    pub clauses: Vec<SearchClause>,
}

/// One clause of a query, optionally negated with a leading `-`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchClause {
    /// Whether the clause was written with a leading `-`.
    pub negated: bool,
    /// What the clause matches.
    pub term: SearchTerm,
}

/// What a single clause matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchTerm {
    /// Free text matched against every indexed field.
    Text(SearchText),
    /// Text matched against the sender.
    From(SearchText),
    /// Text matched against the recipients.
    To(SearchText),
    /// Text matched against the subject line.
    Subject(SearchText),
    /// The thread has at least one attachment.
    HasAttachment,
    /// The thread has unread messages.
    Unread,
    /// Every message in the thread is read.
    Read,
    /// The thread is flagged.
    Flagged,
    /// The thread is in a mailbox with this full name, last path segment
    /// or role (see [`mailbox_matches`]).
    Mailbox(String),
    /// A message in the thread arrived before the start of this day.
    Before(DateSpec),
    /// A message in the thread arrived on or after the start of this day.
    After(DateSpec),
}

impl SearchTerm {
    /// Whether matching the term needs message text, which only the
    /// full-text index (or a server search) can answer.
    pub fn is_text(&self) -> bool {
        matches!(
            self,
            Self::Text(_) | Self::From(_) | Self::To(_) | Self::Subject(_)
        )
    }
}

/// The text of a word or phrase clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchText {
    /// The text as typed, without surrounding quotes.
    pub value: String,
    /// Whether the text was quoted. Quoted text matches as an exact phrase;
    /// an unquoted word also matches longer words it is a prefix of.
    pub phrase: bool,
}

impl SearchText {
    fn word(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            phrase: false,
        }
    }

    /// Whether the text contains anything a search index can match on:
    /// at least one letter or digit. Punctuation-only text tokenizes to
    /// nothing, so callers skip it rather than match everything.
    pub fn is_searchable(&self) -> bool {
        self.value.chars().any(char::is_alphanumeric)
    }
}

/// A day boundary for `before:` and `after:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateSpec {
    /// A calendar day, written `YYYY-MM-DD`.
    Day(Date),
    /// A day relative to today, written `7d`, `2w`, `3m` or `1y`.
    Ago {
        /// How many units back.
        amount: u32,
        /// The unit.
        unit: DateUnit,
    },
}

/// Unit of a relative [`DateSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateUnit {
    /// `d`
    Days,
    /// `w`
    Weeks,
    /// `m`
    Months,
    /// `y`
    Years,
}

impl DateSpec {
    /// Resolves the boundary to a calendar day, given today's date in the
    /// viewer's time zone. Returns `None` when the result falls outside
    /// the calendar's range (see [`Date`]).
    pub fn resolve(self, today: Date) -> Option<Date> {
        match self {
            Self::Day(day) => Some(day),
            Self::Ago { amount, unit } => match unit {
                DateUnit::Days => today.checked_sub_days(u64::from(amount)),
                DateUnit::Weeks => today.checked_sub_days(u64::from(amount) * 7),
                DateUnit::Months => today.checked_sub_months(amount),
                DateUnit::Years => today.checked_sub_months(amount.checked_mul(12)?),
            },
        }
    }

    fn parse(value: &str) -> Option<Self> {
        if let Some(day) = Date::parse(value) {
            return Some(Self::Day(day));
        }
        let unit = match value.chars().last()?.to_ascii_lowercase() {
            'd' => DateUnit::Days,
            'w' => DateUnit::Weeks,
            'm' => DateUnit::Months,
            'y' => DateUnit::Years,
            _ => return None,
        };
        let digits = &value[..value.len() - 1];
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        Some(Self::Ago {
            amount: digits.parse().ok()?,
            unit,
        })
    }
}

impl SearchQuery {
    /// Parses a query typed by the user. Never fails: anything that is not
    /// a recognised operator becomes plain text.
    pub fn parse(input: &str) -> Self {
        Self {
            clauses: Self::parse_spans(input)
                .into_iter()
                .map(|(_, clause)| clause)
                .collect(),
        }
    }

    /// Parses like [`Self::parse`], keeping the byte range of `input` each
    /// clause was typed in (its `-`, operator name and quotes included),
    /// so the text can be edited clause by clause ([`without_clauses`]).
    pub fn parse_spans(input: &str) -> Vec<(Range<usize>, SearchClause)> {
        let mut clauses = Vec::new();
        let mut rest = input;
        loop {
            rest = rest.trim_start();
            if rest.is_empty() {
                break;
            }
            let start = input.len() - rest.len();
            let (clause, remaining) = parse_clause(rest);
            rest = remaining;
            if let Some(clause) = clause {
                clauses.push((start..input.len() - rest.len(), clause));
            }
        }
        clauses
    }

    /// Whether the query has no clauses at all.
    pub fn is_empty(&self) -> bool {
        self.clauses.is_empty()
    }

    /// The value of the first positive `in:` clause, if the query names a
    /// mailbox. Such a clause chooses the folder, so it takes precedence
    /// over the folder a search would otherwise start in.
    pub fn mailbox_clause(&self) -> Option<&str> {
        self.clauses.iter().find_map(|clause| match &clause.term {
            SearchTerm::Mailbox(value) if !clause.negated => Some(value.as_str()),
            _ => None,
        })
    }

    /// Whether any clause needs message text (see [`SearchTerm::is_text`]).
    pub fn has_text_terms(&self) -> bool {
        self.clauses.iter().any(|clause| clause.term.is_text())
    }

    /// Whether answering the query fully needs message bodies: it has a
    /// positive free-text word or phrase. Header fields (`from:`, `to:`,
    /// `subject:`) and state are always stored locally, so only these
    /// queries can miss mail whose body is not indexed yet.
    pub fn needs_message_bodies(&self) -> bool {
        self.clauses.iter().any(|clause| {
            !clause.negated
                && matches!(&clause.term, SearchTerm::Text(text) if text.is_searchable())
        })
    }
}

/// The longest last word, in characters, that live search leaves out
/// while the user is typing ([`live_query`]).
pub const SHORT_PREFIX_CHARS: usize = 2;

/// How long typing must pause, counted from the last edit, before live
/// search runs a query whose last word it left out ([`live_query`]): long
/// enough that typing at a steady pace never waits for it, short enough
/// that a deliberate one- or two-letter search answers soon after.
pub const SHORT_PREFIX_SETTLE: Duration = Duration::from_millis(600);

impl SearchClause {
    /// Whether the clause asks the full-text index for a prefix of one or
    /// two characters ([`SHORT_PREFIX_CHARS`]): an unquoted word, or the
    /// unquoted value of `from:`, `to:` or `subject:`, negated or not,
    /// whose last token is that short. The index matches the last token
    /// of an unquoted word as a prefix (`o'n` is `o` then a prefix `n`),
    /// and a prefix that short has to merge the entries of every indexed
    /// term starting with it: about 90 ms over 100,000 conversations and
    /// a second over a million (#670), where a longer one takes 20 ms.
    ///
    /// Tokens are split on characters that are not letters or digits, as
    /// the index's tokenizer splits them. Quoted text matches whole words,
    /// not a prefix, and the other operators never read the text index,
    /// so neither is ever a short prefix.
    pub fn is_short_prefix(&self) -> bool {
        let text = match &self.term {
            SearchTerm::Text(text)
            | SearchTerm::From(text)
            | SearchTerm::To(text)
            | SearchTerm::Subject(text) => text,
            _ => return false,
        };
        if text.phrase {
            return false;
        }
        text.value
            .split(|ch: char| !ch.is_alphanumeric())
            .rfind(|token| !token.is_empty())
            .is_some_and(|token| token.chars().count() <= SHORT_PREFIX_CHARS)
    }
}

/// What live search runs while the user is still typing `input`: the text
/// without its last clause when that is a short prefix
/// ([`SearchClause::is_short_prefix`]), so `budget r` runs as `budget`;
/// otherwise the whole text. Surrounding whitespace is trimmed, and a
/// space after the short word does not complete it (`budget r ` also runs
/// as `budget`). Only the last clause is left out: an earlier short word
/// was finished, and runs as typed. Empty when the short word is all
/// there is.
///
/// The whole text still runs once typing pauses for
/// [`SHORT_PREFIX_SETTLE`], or at once on Enter; the frontends do that.
pub fn live_query(input: &str) -> &str {
    let trimmed = input.trim();
    match SearchQuery::parse_spans(trimmed).pop() {
        Some((span, clause)) if clause.is_short_prefix() => trimmed[..span.start].trim_end(),
        _ => trimmed,
    }
}

/// `input` without the clauses `remove` picks, each taken out with the
/// whitespace after it. Everything else stays as typed, including text
/// that is not a clause yet (such as a `from:` still waiting for its
/// value). Search filter chips edit the query this way, so the query text
/// stays the one source of truth.
pub fn without_clauses(input: &str, remove: impl Fn(&SearchClause) -> bool) -> String {
    let mut output = String::with_capacity(input.len());
    let mut kept_from = 0;
    let mut removed = false;
    for (span, clause) in SearchQuery::parse_spans(input) {
        if !remove(&clause) {
            continue;
        }
        output.push_str(&input[kept_from..span.start]);
        let after = &input[span.end..];
        kept_from = span.end + (after.len() - after.trim_start().len());
        removed = true;
    }
    output.push_str(&input[kept_from..]);
    if removed {
        output.truncate(output.trim_end().len());
    }
    output
}

/// `input` with `clause` (query text such as `is:unread`) added at the
/// end, after a space.
pub fn with_clause(input: &str, clause: &str) -> String {
    let input = input.trim_end();
    if input.is_empty() {
        clause.to_owned()
    } else {
        format!("{input} {clause}")
    }
}

/// The mailbox role an `in:` value also matches, for the common names that
/// differ from the stored role (`in:spam` finds the `junk` mailbox).
pub fn mailbox_role_alias(value: &str) -> &str {
    if value.eq_ignore_ascii_case("spam") {
        "junk"
    } else if value.eq_ignore_ascii_case("bin") {
        "trash"
    } else {
        value
    }
}

/// A mailbox as an `in:` clause sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMailbox<'a> {
    /// Server name: the full path (`Clients/Invoices`, `Folders/Work`,
    /// `INBOX.Archive`).
    pub name: &'a str,
    /// Server name of the parent mailbox, if nested.
    pub parent: Option<&'a str>,
    /// The hierarchy delimiter of `name`, if it has one.
    pub delimiter: Option<&'a str>,
    /// The stored role (`inbox`, `junk`), if known.
    pub role: Option<&'a str>,
}

impl SearchMailbox<'_> {
    /// The last segment of the mailbox's path: the name the folder tree
    /// shows for it ([`crate::mailbox_leaf_name`]).
    pub fn leaf_name(&self) -> &str {
        crate::mailbox_leaf_name(self.name, self.parent, self.delimiter)
    }
}

/// Whether an `in:` value names a mailbox, ignoring ASCII case: by its
/// full name (`in:Clients/Invoices`), by the last segment of its path
/// (`in:Invoices`, the name the folder tree shows, so every mailbox of
/// that name is searched, whatever folder it is in) or by role
/// (`in:inbox`, `in:spam`, see [`mailbox_role_alias`]).
///
/// The local search and every server search match `in:` through this
/// one function, so they agree on which mailboxes a query covers.
pub fn mailbox_matches(value: &str, mailbox: &SearchMailbox<'_>) -> bool {
    mailbox.name.eq_ignore_ascii_case(value)
        || mailbox.leaf_name().eq_ignore_ascii_case(value)
        || mailbox
            .role
            .is_some_and(|role| role.eq_ignore_ascii_case(mailbox_role_alias(value)))
}

/// The Unix time at which `day` starts in `zone`. Days that skip midnight
/// (a daylight-saving jump) start at the first valid local time after it.
pub fn day_start_unix(day: Date, zone: &TimeZone) -> Option<i64> {
    day.start_in(zone)
}

/// Parses one clause from the start of `input` (which has no leading
/// whitespace) and returns it with the unparsed remainder.
fn parse_clause(input: &str) -> (Option<SearchClause>, &str) {
    let (negated, body) = match input.strip_prefix('-') {
        Some(body) if body.starts_with(|ch: char| !ch.is_whitespace()) => (true, body),
        // A lone `-` is not a clause.
        Some(body) => return (None, body),
        None => (false, input),
    };

    if body.starts_with('"') {
        let (text, rest) = take_quoted(body);
        if text.is_empty() {
            return (None, rest);
        }
        let clause = SearchClause {
            negated,
            term: SearchTerm::Text(SearchText {
                value: text,
                phrase: true,
            }),
        };
        return (Some(clause), rest);
    }

    // `name:value`, where the value may be quoted (`from:"Alice Smith"`).
    if let Some(colon) = body.find(':') {
        let name = &body[..colon];
        let after = &body[colon + 1..];
        if !name.is_empty()
            && !name.contains(char::is_whitespace)
            && is_operator(name)
            && !after.starts_with(char::is_whitespace)
        {
            let (value, phrase, rest) = if after.starts_with('"') {
                let (value, rest) = take_quoted(after);
                (value, true, rest)
            } else {
                let (word, rest) = take_word(after);
                (word.to_owned(), false, rest)
            };
            if value.is_empty() {
                // `from:` with nothing after it narrows nothing.
                return (None, rest);
            }
            let term = operator_term(name, &value, phrase).unwrap_or_else(|| {
                SearchTerm::Text(SearchText {
                    value: format!("{name}:{value}"),
                    phrase,
                })
            });
            return (Some(SearchClause { negated, term }), rest);
        }
    }

    let (word, rest) = take_word(body);
    (
        Some(SearchClause {
            negated,
            term: SearchTerm::Text(SearchText::word(word)),
        }),
        rest,
    )
}

fn is_operator(name: &str) -> bool {
    [
        "from", "to", "subject", "has", "is", "in", "before", "after",
    ]
    .iter()
    .any(|operator| operator.eq_ignore_ascii_case(name))
}

/// Builds the term for a known operator, or `None` when the value is not
/// one the operator understands (the clause then stays plain text).
fn operator_term(name: &str, value: &str, phrase: bool) -> Option<SearchTerm> {
    let text = SearchText {
        value: value.to_owned(),
        phrase,
    };
    match name.to_ascii_lowercase().as_str() {
        "from" => Some(SearchTerm::From(text)),
        "to" => Some(SearchTerm::To(text)),
        "subject" => Some(SearchTerm::Subject(text)),
        "in" => Some(SearchTerm::Mailbox(text.value)),
        "has" => match text.value.to_ascii_lowercase().as_str() {
            "attachment" | "attachments" => Some(SearchTerm::HasAttachment),
            _ => None,
        },
        "is" => match text.value.to_ascii_lowercase().as_str() {
            "unread" => Some(SearchTerm::Unread),
            "read" => Some(SearchTerm::Read),
            "flagged" | "starred" => Some(SearchTerm::Flagged),
            _ => None,
        },
        "before" => DateSpec::parse(&text.value).map(SearchTerm::Before),
        "after" => DateSpec::parse(&text.value).map(SearchTerm::After),
        _ => None,
    }
}

/// Takes a `"quoted"` string from the start of `input`. An unterminated
/// quote runs to the end of the input.
fn take_quoted(input: &str) -> (String, &str) {
    let inner = &input[1..];
    match inner.find('"') {
        Some(end) => (inner[..end].trim().to_owned(), &inner[end + 1..]),
        None => (inner.trim().to_owned(), ""),
    }
}

/// Takes everything up to the next whitespace.
fn take_word(input: &str) -> (&str, &str) {
    let end = input.find(char::is_whitespace).unwrap_or(input.len());
    (&input[..end], &input[end..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> SearchTerm {
        SearchTerm::Text(SearchText::word(value))
    }

    fn phrase(value: &str) -> SearchText {
        SearchText {
            value: value.to_owned(),
            phrase: true,
        }
    }

    fn positive(term: SearchTerm) -> SearchClause {
        SearchClause {
            negated: false,
            term,
        }
    }

    fn negative(term: SearchTerm) -> SearchClause {
        SearchClause {
            negated: true,
            term,
        }
    }

    fn day(year: i32, month: u8, day: u8) -> Date {
        Date::new(year, month, day).expect("valid date")
    }

    #[test]
    fn plain_words_become_text_clauses() {
        assert_eq!(
            SearchQuery::parse("  quarterly   report "),
            SearchQuery {
                clauses: vec![positive(text("quarterly")), positive(text("report"))],
            }
        );
        assert!(SearchQuery::parse("   ").is_empty());
    }

    #[test]
    fn quoted_phrases_keep_their_words_together() {
        assert_eq!(
            SearchQuery::parse("\"budget review\" -\"out of office\"").clauses,
            vec![
                positive(SearchTerm::Text(phrase("budget review"))),
                negative(SearchTerm::Text(phrase("out of office"))),
            ]
        );
        // An unterminated quote runs to the end; empty quotes are dropped.
        assert_eq!(
            SearchQuery::parse("\"\" \"open ended").clauses,
            vec![positive(SearchTerm::Text(phrase("open ended")))]
        );
    }

    #[test]
    fn field_operators_take_words_or_quoted_values() {
        assert_eq!(
            SearchQuery::parse("from:alice To:\"Bob Jones\" SUBJECT:invoice").clauses,
            vec![
                positive(SearchTerm::From(SearchText::word("alice"))),
                positive(SearchTerm::To(phrase("Bob Jones"))),
                positive(SearchTerm::Subject(SearchText::word("invoice"))),
            ]
        );
    }

    #[test]
    fn state_and_mailbox_operators() {
        assert_eq!(
            SearchQuery::parse("has:attachment is:unread is:read is:starred in:\"Project X\"")
                .clauses,
            vec![
                positive(SearchTerm::HasAttachment),
                positive(SearchTerm::Unread),
                positive(SearchTerm::Read),
                positive(SearchTerm::Flagged),
                positive(SearchTerm::Mailbox("Project X".to_owned())),
            ]
        );
    }

    #[test]
    fn negation_applies_to_any_clause() {
        assert_eq!(
            SearchQuery::parse("-spam -from:bob -is:flagged - lone").clauses,
            vec![
                negative(text("spam")),
                negative(SearchTerm::From(SearchText::word("bob"))),
                negative(SearchTerm::Flagged),
                positive(text("lone")),
            ]
        );
        // A hyphen inside a word is just part of the word.
        assert_eq!(
            SearchQuery::parse("e-mail").clauses,
            vec![positive(text("e-mail"))]
        );
    }

    #[test]
    fn dates_parse_absolute_and_relative_forms() {
        assert_eq!(
            SearchQuery::parse("after:2026-01-31 before:7d before:2W after:3m after:1y").clauses,
            vec![
                positive(SearchTerm::After(DateSpec::Day(day(2026, 1, 31)))),
                positive(SearchTerm::Before(DateSpec::Ago {
                    amount: 7,
                    unit: DateUnit::Days,
                })),
                positive(SearchTerm::Before(DateSpec::Ago {
                    amount: 2,
                    unit: DateUnit::Weeks,
                })),
                positive(SearchTerm::After(DateSpec::Ago {
                    amount: 3,
                    unit: DateUnit::Months,
                })),
                positive(SearchTerm::After(DateSpec::Ago {
                    amount: 1,
                    unit: DateUnit::Years,
                })),
            ]
        );
    }

    #[test]
    fn relative_dates_resolve_against_today() {
        let today = day(2026, 3, 31);
        let ago = |amount, unit| DateSpec::Ago { amount, unit }.resolve(today);
        assert_eq!(ago(7, DateUnit::Days), Some(day(2026, 3, 24)));
        assert_eq!(ago(2, DateUnit::Weeks), Some(day(2026, 3, 17)));
        // Month arithmetic clamps to the end of shorter months.
        assert_eq!(ago(1, DateUnit::Months), Some(day(2026, 2, 28)));
        assert_eq!(ago(2, DateUnit::Years), Some(day(2024, 3, 31)));
        assert_eq!(ago(0, DateUnit::Days), Some(today));
        assert_eq!(ago(u32::MAX, DateUnit::Years), None);
        assert_eq!(
            DateSpec::Day(day(2020, 5, 1)).resolve(today),
            Some(day(2020, 5, 1))
        );
    }

    #[test]
    fn unrecognised_operators_stay_plain_text() {
        assert_eq!(
            SearchQuery::parse("foo:bar is:important has:link before:soon after:2026-13-01 10:30")
                .clauses,
            vec![
                positive(text("foo:bar")),
                positive(text("is:important")),
                positive(text("has:link")),
                positive(text("before:soon")),
                positive(text("after:2026-13-01")),
                positive(text("10:30")),
            ]
        );
        // `before:d` has no amount, so it is text too.
        assert_eq!(
            SearchQuery::parse("before:d").clauses,
            vec![positive(text("before:d"))]
        );
    }

    #[test]
    fn empty_operator_values_are_dropped() {
        assert_eq!(SearchQuery::parse("from: to:\"\"").clauses.len(), 1);
        assert_eq!(
            SearchQuery::parse("from: alice").clauses,
            // `from:` followed by a space is a word, not an operator.
            vec![positive(text("from:")), positive(text("alice"))]
        );
        assert!(SearchQuery::parse("to:\"\"").is_empty());
    }

    #[test]
    fn only_positive_free_text_needs_bodies() {
        assert!(SearchQuery::parse("is:unread report").needs_message_bodies());
        assert!(SearchQuery::parse("\"exact words\"").needs_message_bodies());
        assert!(!SearchQuery::parse("from:alice subject:x is:unread").needs_message_bodies());
        assert!(!SearchQuery::parse("-report !!").needs_message_bodies());
    }

    fn top<'a>(name: &'a str, role: Option<&'a str>) -> SearchMailbox<'a> {
        SearchMailbox {
            name,
            parent: None,
            delimiter: None,
            role,
        }
    }

    fn nested<'a>(name: &'a str, delimiter: &'a str) -> SearchMailbox<'a> {
        SearchMailbox {
            name,
            parent: name.rsplit_once(delimiter).map(|(parent, _)| parent),
            delimiter: Some(delimiter),
            role: None,
        }
    }

    #[test]
    fn mailboxes_match_by_name_or_role() {
        assert!(mailbox_matches("inbox", &top("INBOX", None)));
        assert!(mailbox_matches("Spam", &top("Bulk", Some("junk"))));
        assert!(mailbox_matches(
            "archive",
            &top("All Mail", Some("archive"))
        ));
        assert!(!mailbox_matches("project", &top("Projects", None)));
    }

    #[test]
    fn nested_mailboxes_match_by_full_path_or_last_segment() {
        let clients = nested("Clients/Invoices", "/");
        let suppliers = nested("Suppliers/Invoices", "/");
        // The bare name finds every mailbox of that name.
        assert!(mailbox_matches("invoices", &clients));
        assert!(mailbox_matches("Invoices", &suppliers));
        // The full path finds only that one.
        assert!(mailbox_matches("clients/invoices", &clients));
        assert!(!mailbox_matches("Clients/Invoices", &suppliers));
        // A parent's name, or part of the path, is not the mailbox.
        assert!(!mailbox_matches("Clients", &clients));
        assert!(!mailbox_matches("Invoice", &clients));
        // Proton (Bridge) paths and IMAP's `.` delimiter alike.
        assert!(mailbox_matches("work", &nested("Folders/Work", "/")));
        assert!(mailbox_matches("Archive", &nested("INBOX.Archive", ".")));
        assert!(mailbox_matches(
            "INBOX.Archive",
            &nested("INBOX.Archive", ".")
        ));
        // The segment splits on the mailbox's own delimiter only.
        assert!(!mailbox_matches("Archive", &nested("INBOX/Archive", ".")));
        // A deeper path's tail is not its full path.
        assert!(!mailbox_matches(
            "Clients/Invoices",
            &nested("Acme/Clients/Invoices", "/")
        ));
        // No delimiter: the name is matched whole, as before.
        assert!(!mailbox_matches("Work", &top("Folders/Work", None)));
        // Roles still match, nested or not.
        let nested_junk = SearchMailbox {
            role: Some("junk"),
            ..nested("Folders/Bulk", "/")
        };
        assert!(mailbox_matches("spam", &nested_junk));
    }

    #[test]
    fn day_starts_follow_the_zone() {
        let day = day(2026, 6, 1);
        assert_eq!(day_start_unix(day, &TimeZone::UTC), Some(1_780_272_000));
        assert_eq!(day_start_unix(day, &fixed(3600)), Some(1_780_268_400));
    }

    // Characterisation (issue #489): what `before:`/`after:` values parsed
    // and resolved to before the workspace moved off chrono. Only `spec`,
    // `resolved` and `day_start` know the time library.

    /// A zone fixed `seconds` east of UTC.
    fn fixed(seconds: i32) -> TimeZone {
        TimeZone::fixed(jiff::tz::Offset::from_seconds(seconds).expect("valid offset"))
    }

    /// A date value as `day YYYY-MM-DD` or `N units ago`.
    fn spec(value: &str) -> Option<String> {
        DateSpec::parse(value).map(|spec| match spec {
            DateSpec::Day(day) => format!("day {day}"),
            DateSpec::Ago { amount, unit } => format!("{amount} {unit:?} ago"),
        })
    }

    /// The day a date value means on `today` (`YYYY-MM-DD`).
    fn resolved(value: &str, today: &str) -> Option<String> {
        let today = Date::parse(today).expect("valid test date");
        DateSpec::parse(value)
            .expect("a date value")
            .resolve(today)
            .map(|day| day.to_string())
    }

    /// When `day` (`YYYY-MM-DD`) starts in a zone `offset_minutes` east of
    /// UTC.
    fn day_start(day: &str, offset_minutes: i32) -> Option<i64> {
        let day = Date::parse(day).expect("valid test date");
        day_start_unix(day, &fixed(offset_minutes * 60))
    }

    #[test]
    fn date_values_parse_as_before() {
        let cases: &[(&str, Option<&str>)] = &[
            ("2026-01-31", Some("day 2026-01-31")),
            ("2024-02-29", Some("day 2024-02-29")),
            ("0001-01-01", Some("day 0001-01-01")),
            ("0000-01-01", Some("day 0000-01-01")),
            ("9999-12-31", Some("day 9999-12-31")),
            // Read loosely: short fields, a signed year, white space
            // before a number (in a quoted value).
            ("2026-1-5", Some("day 2026-01-05")),
            ("2026-01-5", Some("day 2026-01-05")),
            ("26-1-5", Some("day 0026-01-05")),
            ("+2026-01-31", Some("day 2026-01-31")),
            ("-0001-01-31", Some("day -0001-01-31")),
            ("-1-1-1", Some("day -0001-01-01")),
            (" 2026-01-31", Some("day 2026-01-31")),
            ("2026- 1- 5", Some("day 2026-01-05")),
            ("2026 -01-31", None),
            ("2026-01-31 ", None),
            // Not days.
            ("2026-13-01", None),
            ("2026-00-01", None),
            ("2026-02-29", None),
            ("2026-01-32", None),
            ("2026-01-00", None),
            ("2026-01", None),
            ("2026", None),
            ("20260131", None),
            ("2026/01/31", None),
            ("2026-01-31T00:00:00Z", None),
            ("2026-001-31", None),
            ("2026-01-031", None),
            ("02026-01-31", None),
            ("31-01-2026", None),
            ("yesterday", None),
            ("", None),
            // Relative dates.
            ("7d", Some("7 Days ago")),
            ("2W", Some("2 Weeks ago")),
            ("3m", Some("3 Months ago")),
            ("1Y", Some("1 Years ago")),
            ("0d", Some("0 Days ago")),
            ("007d", Some("7 Days ago")),
            ("4294967295d", Some("4294967295 Days ago")),
            ("4294967296d", None),
            ("d", None),
            ("-7d", None),
            ("+7d", None),
            ("7 d", None),
            ("1.5d", None),
            ("7h", None),
            ("7dd", None),
        ];
        for (value, expected) in cases {
            assert_eq!(spec(value).as_deref(), *expected, "{value:?}");
        }
    }

    #[test]
    fn relative_dates_resolve_as_before() {
        let cases: &[(&str, &str, Option<&str>)] = &[
            ("2026-01-31", "2026-03-31", Some("2026-01-31")),
            ("0d", "2026-03-31", Some("2026-03-31")),
            ("1d", "2026-03-01", Some("2026-02-28")),
            ("1d", "2024-03-01", Some("2024-02-29")),
            ("1d", "2026-01-01", Some("2025-12-31")),
            ("30d", "2026-03-31", Some("2026-03-01")),
            ("365d", "2026-03-31", Some("2025-03-31")),
            ("366d", "2025-01-01", Some("2024-01-01")),
            ("1w", "2026-03-31", Some("2026-03-24")),
            ("52w", "2026-03-31", Some("2025-04-01")),
            // Months and years land on the same day of the month, or its
            // last day when the month is shorter.
            ("1m", "2026-03-31", Some("2026-02-28")),
            ("1m", "2024-03-31", Some("2024-02-29")),
            ("1m", "2026-03-30", Some("2026-02-28")),
            ("1m", "2026-03-28", Some("2026-02-28")),
            ("1m", "2026-05-31", Some("2026-04-30")),
            ("1m", "2026-01-15", Some("2025-12-15")),
            ("3m", "2026-03-31", Some("2025-12-31")),
            ("12m", "2024-02-29", Some("2023-02-28")),
            ("13m", "2026-03-31", Some("2025-02-28")),
            ("1y", "2026-03-31", Some("2025-03-31")),
            ("1y", "2024-02-29", Some("2023-02-28")),
            ("4y", "2024-02-29", Some("2020-02-29")),
            ("100y", "2026-03-31", Some("1926-03-31")),
            ("2026y", "2026-03-31", Some("0000-03-31")),
            ("10000y", "2026-03-31", Some("-7974-03-31")),
            ("24312m", "2026-03-31", Some("0000-03-31")),
            ("740000d", "2026-03-31", Some("0000-03-12")),
            // Too far back to be a date at all.
            ("4294967295d", "2026-03-31", None),
            ("4294967295w", "2026-03-31", None),
            ("4294967295m", "2026-03-31", None),
            ("4294967295y", "2026-03-31", None),
            ("357913942y", "2026-03-31", None),
        ];
        for (value, today, expected) in cases {
            assert_eq!(
                resolved(value, today).as_deref(),
                *expected,
                "{value} on {today}"
            );
        }
    }

    /// Days further back than the replacement time library's calendar
    /// (year -9999).
    #[test]
    fn relative_dates_before_the_year_minus_9999() {
        assert_eq!(
            resolved("12025y", "2026-03-31").as_deref(),
            Some("-9999-03-31")
        );
        assert_eq!(
            resolved("12026y", "2026-03-31").as_deref(),
            Some("-10000-03-31")
        );
        assert_eq!(
            resolved("200000y", "2026-03-31").as_deref(),
            Some("-197974-03-31")
        );
        assert_eq!(
            resolved("5000000d", "2026-03-31").as_deref(),
            Some("-11664-09-17")
        );
        assert_eq!(spec("+12026-01-31").as_deref(), Some("day +12026-01-31"));
        assert_eq!(spec("-12026-01-31").as_deref(), Some("day -12026-01-31"));
    }

    #[test]
    fn days_start_as_before() {
        let cases: &[(&str, i32, Option<i64>)] = &[
            ("2026-06-01", 0, Some(1_780_272_000)),
            ("2026-06-01", 60, Some(1_780_268_400)),
            ("2026-06-01", -300, Some(1_780_290_000)),
            ("2026-06-01", 330, Some(1_780_252_200)),
            ("2026-06-01", 14 * 60, Some(1_780_221_600)),
            ("2026-06-01", -12 * 60, Some(1_780_315_200)),
            ("1970-01-01", 0, Some(0)),
            ("1970-01-01", 60, Some(-3_600)),
            ("1969-12-31", 0, Some(-86_400)),
            ("2024-02-29", 0, Some(1_709_164_800)),
            ("0000-01-01", 0, Some(-62_167_219_200)),
            ("9999-12-30", 0, Some(253_402_128_000)),
        ];
        for (day, offset_minutes, expected) in cases {
            assert_eq!(
                day_start(day, *offset_minutes),
                *expected,
                "{day} at {offset_minutes} min"
            );
        }
    }

    /// Day boundaries in zones with daylight saving. The expected values
    /// are what chrono's `Local` gave under the same `TZ`, measured before
    /// the move off it (issue #489).
    #[test]
    fn days_start_with_daylight_saving_time() {
        // (zone, day, the Unix time it starts)
        let cases = [
            ("Europe/Dublin", "2026-01-15", 1_768_435_200),
            ("Europe/Dublin", "2026-07-01", 1_782_860_400),
            ("Europe/Dublin", "2026-03-29", 1_774_742_400),
            ("Europe/Dublin", "2026-10-25", 1_792_882_800),
            ("America/New_York", "2026-03-08", 1_772_946_000),
            ("America/New_York", "2026-11-01", 1_793_505_600),
            // Midnight is skipped: the day starts when the clocks jump.
            ("America/Havana", "2025-03-09", 1_741_496_400),
            ("America/Sao_Paulo", "2018-11-04", 1_541_300_400),
            ("Asia/Kathmandu", "1986-01-01", 504_901_800),
            // Midnight comes twice: the second time.
            ("America/Havana", "2025-11-02", 1_762_059_600),
            // A day that never happened starts with the next one.
            ("Pacific/Apia", "2011-12-30", 1_325_239_200),
            ("Pacific/Apia", "2011-12-31", 1_325_239_200),
        ];
        for (zone, day, expected) in cases {
            let zone = TimeZone::get(zone).expect("the time zone database has the zone");
            let day = Date::parse(day).expect("valid test date");
            assert_eq!(day_start_unix(day, &zone), Some(expected), "{day}");
        }
    }

    #[test]
    fn text_terms_are_reported() {
        assert!(SearchQuery::parse("is:unread report").has_text_terms());
        assert!(SearchQuery::parse("from:alice").has_text_terms());
        assert!(!SearchQuery::parse("is:unread in:inbox after:7d").has_text_terms());
    }

    #[test]
    fn the_first_positive_in_clause_names_the_folder() {
        let clause = |query: &str| {
            SearchQuery::parse(query)
                .mailbox_clause()
                .map(str::to_owned)
        };
        assert_eq!(clause("report"), None);
        assert_eq!(clause("report -in:spam"), None);
        assert_eq!(
            clause("-in:spam in:\"Project X\" in:inbox"),
            Some("Project X".to_owned())
        );
        assert_eq!(clause("IN:archive"), Some("archive".to_owned()));
    }

    #[test]
    fn punctuation_only_text_is_not_searchable() {
        assert!(!SearchText::word("!!").is_searchable());
        assert!(SearchText::word("ünïcode").is_searchable());
        assert!(SearchText::word("42").is_searchable());
    }

    #[test]
    fn unicode_input_never_splits_inside_a_character() {
        // Byte slicing around quotes, colons and whitespace must stay on
        // character boundaries.
        let query = SearchQuery::parse("from:\"Zoë\u{2003}Ünal\" 日本:語 \u{3000}-é");
        assert_eq!(query.clauses.len(), 3);
        assert_eq!(
            query.clauses[0],
            positive(SearchTerm::From(phrase("Zoë\u{2003}Ünal")))
        );
        assert_eq!(query.clauses[1], positive(text("日本:語")));
        assert_eq!(query.clauses[2], negative(text("é")));
    }

    #[test]
    fn spans_cover_each_clause_as_typed() {
        let input = "  -from:\"Zoë Ünal\" is:unread  budget 日本 from:";
        let spans = SearchQuery::parse_spans(input)
            .into_iter()
            .map(|(span, _)| &input[span])
            .collect::<Vec<_>>();
        // The trailing `from:` has no value yet, so it is not a clause.
        assert_eq!(
            spans,
            vec!["-from:\"Zoë Ünal\"", "is:unread", "budget", "日本"]
        );
    }

    #[test]
    fn clauses_come_out_and_go_in_as_text() {
        let unread = |clause: &SearchClause| clause.term == SearchTerm::Unread;
        assert_eq!(
            without_clauses("budget is:unread  from:alice", unread),
            "budget from:alice"
        );
        assert_eq!(without_clauses("budget is:unread ", unread), "budget");
        assert_eq!(without_clauses("is:unread", unread), "");
        // Text that is not a clause yet stays, as does unrelated spacing.
        assert_eq!(
            without_clauses("is:UNREAD  from: -is:unread x  ", |clause| {
                clause.term == SearchTerm::Unread && !clause.negated
            }),
            "from: -is:unread x"
        );
        assert_eq!(without_clauses("budget  ", unread), "budget  ");

        assert_eq!(with_clause("", "is:unread"), "is:unread");
        assert_eq!(with_clause("budget  ", "is:unread"), "budget is:unread");
        assert_eq!(
            SearchQuery::parse(&with_clause("from:alice", "has:attachment")).clauses,
            vec![
                positive(SearchTerm::From(SearchText::word("alice"))),
                positive(SearchTerm::HasAttachment),
            ]
        );
    }

    #[test]
    fn arbitrary_input_never_panics() {
        // A deterministic generator over the characters the parser treats
        // specially, plus multi-byte and whitespace characters.
        const ALPHABET: &[char] = &[
            '-', '"', ':', ' ', '\t', 'a', 'Z', '1', 'é', '日', '\u{3000}', '*', '(', ')', 'f',
            'r', 'o', 'm', 'i', 's', 'n',
        ];
        let mut state: u64 = 0x5eed;
        for _ in 0..20_000 {
            let mut input = String::new();
            for _ in 0..(state % 24) {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                input.push(ALPHABET[(state >> 33) as usize % ALPHABET.len()]);
            }
            state = state.wrapping_add(1);
            let query = SearchQuery::parse(&input);
            // Removing every clause leaves only what was not a clause.
            assert!(SearchQuery::parse(&without_clauses(&input, |_| true)).is_empty());
            for clause in &query.clauses {
                if let SearchTerm::Text(text) = &clause.term {
                    assert!(!text.value.is_empty(), "{input:?}");
                }
            }
            // The live query is the typed text, less its last clause when
            // that is a short prefix. (An operator name left at the end,
            // `in:`, is then no clause at all, where it was text before
            // the space.)
            let live = live_query(&input);
            assert!(input.trim().starts_with(live), "{input:?}");
            let kept = SearchQuery::parse(live).clauses;
            if live == input.trim() {
                assert_eq!(kept, query.clauses, "{input:?}");
            } else {
                assert!(kept.len() < query.clauses.len(), "{input:?}");
                assert_eq!(kept, query.clauses[..kept.len()], "{input:?}");
                assert!(
                    query
                        .clauses
                        .last()
                        .is_some_and(SearchClause::is_short_prefix),
                    "{input:?}"
                );
            }
        }
    }

    #[test]
    fn typing_holds_back_a_trailing_short_prefix() {
        // A trailing word of one or two characters waits; the completed
        // words run.
        assert_eq!(live_query("budget r"), "budget");
        assert_eq!(live_query("budget re"), "budget");
        assert_eq!(live_query("budget rev"), "budget rev");
        assert_eq!(live_query("budget"), "budget");
        // A space after it does not complete it.
        assert_eq!(live_query("budget r "), "budget");
        // Only a short word: nothing runs yet.
        assert_eq!(live_query("b"), "");
        assert_eq!(live_query("  re  "), "");
        // Only the last word waits: an earlier one was finished.
        assert_eq!(live_query("re budget"), "re budget");
        assert_eq!(live_query("a b"), "a");
        // Letters outside ASCII count as characters, not bytes.
        assert_eq!(live_query("budget \u{e9}t"), "budget");
        assert_eq!(live_query("budget \u{65e5}\u{672c}"), "budget");
        assert_eq!(live_query("budget \u{e9}t\u{e9}"), "budget \u{e9}t\u{e9}");
    }

    #[test]
    fn typing_holds_back_short_prefixes_of_every_text_kind() {
        // A negated word and the text operators expand a prefix the same
        // way, so they wait the same way.
        assert_eq!(live_query("budget -r"), "budget");
        assert_eq!(live_query("budget from:a"), "budget");
        assert_eq!(live_query("budget to:al"), "budget");
        assert_eq!(live_query("budget SUBJECT:q"), "budget");
        assert_eq!(live_query("budget from:ali"), "budget from:ali");
        // The index matches the last token of a word as the prefix.
        assert_eq!(live_query("budget from:bob@ex"), "budget");
        assert_eq!(live_query("budget o'n"), "budget");
        assert_eq!(live_query("budget q3-r"), "budget");
        assert_eq!(live_query("budget x-ray"), "budget x-ray");
        // An operator still being typed is text until it parses.
        assert_eq!(live_query("budget is:u"), "budget");
        assert_eq!(live_query("budget before:2"), "budget");
    }

    #[test]
    fn typing_runs_what_is_not_a_short_prefix_at_once() {
        for query in [
            // A phrase matches whole words, not a prefix.
            "budget \"r",
            "budget \"budget r\"",
            "budget from:\"a\"",
            // Not text: no index lookup at all.
            "budget in:ab",
            "budget is:read",
            "budget has:attachment",
            "budget after:7d",
            // Nothing searchable, or not a clause.
            "budget .",
            "budget -",
            "budget from:",
        ] {
            assert_eq!(live_query(query), query, "{query}");
        }
        let short = |query: &str| {
            SearchQuery::parse(query)
                .clauses
                .last()
                .is_some_and(SearchClause::is_short_prefix)
        };
        assert!(short("r"));
        assert!(short("-re"));
        assert!(short("to:x"));
        assert!(!short("rev"));
        assert!(!short("\"r\""));
        assert!(!short("in:x"));
        assert!(!short("is:read"));
    }
}
