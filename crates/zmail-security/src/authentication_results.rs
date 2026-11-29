//! Reading `Authentication-Results` (RFC 8601): what the user's own mail
//! server found when it checked a message's sender with SPF, DKIM and
//! DMARC, for the sender-safety banner (#139).
//!
//! # Which header is trusted
//!
//! A receiving server adds its `Authentication-Results` field at the top
//! of the message when it accepts it. Anyone can write fields with that
//! name into a message before sending it, and a sender who wants their
//! mail to look checked will; theirs sit lower in the header, below the
//! receiving server's. So Zmail keeps only the topmost field
//! (`zmail_core::threading::topmost_authentication_results`, applied by
//! the IMAP and JMAP adapters) and never looks at another one, even when
//! the topmost cannot be read. When the account's authserv-id (the name
//! the server writes first in its fields) is known, the topmost must also
//! carry it ([`trusted`]).
//!
//! A server that adds no field leaves the sender's own on top. That is why
//! a result may only lower trust or show a status, never raise trust above
//! what Zmail gives a message with no result:
//!
//! - a missing, unreadable (bad syntax, an unknown version, control
//!   characters, over [`MAX_AUTHENTICATION_RESULTS_LEN`]) or untrusted
//!   field gives no result at all, never a pass;
//! - a DMARC fail ([`FromDomainCheck::Failed`]) raises the sender-safety
//!   banner to Caution;
//! - a pass ([`FromDomainCheck::Confirmed`]) shows as evidence in a banner
//!   that is already there, and is what "Always load remote content for
//!   this sender" needs before it applies (before #139 that choice needed
//!   nothing, so a forged pass gets no more than every message got then).
//!
//! # Parsing
//!
//! The parser follows RFC 8601's grammar with comments (nested, with
//! quoted pairs), quoted strings and folded lines, and is lenient only
//! where real servers are: a `key=value` without a property type
//! (Microsoft's `action=none`) is skipped, and a property value runs to
//! the next space, `;` or comment, so `header.b=AbC+/1==` reads whole.
//! Anything else it cannot read rejects the whole field. It runs in one
//! pass over at most [`MAX_AUTHENTICATION_RESULTS_LEN`] bytes, with no
//! recursion, and caps the results and properties it keeps.
//!
//! When the same method appears more than once (a server bug can let a
//! sender's text close a comment and add a result), the worst DMARC result
//! wins: one fail is a fail, and a pass needs every DMARC result to pass.

pub use zmail_core::threading::MAX_AUTHENTICATION_RESULTS_LEN;

/// The most results one field may hold (64); more rejects it.
pub const MAX_RESULTS: usize = 64;
/// The most properties one result may hold (32); more rejects the field.
pub const MAX_PROPERTIES: usize = 32;
/// The deepest comments may nest (16); deeper rejects the field.
pub const MAX_COMMENT_DEPTH: usize = 16;

/// One `Authentication-Results` field, as parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticationResults {
    /// The authserv-id: the name of the server that did the checks, as
    /// written (unquoted).
    pub authserv_id: String,
    /// The results, in the order the field has them; empty for `none`.
    pub results: Vec<MethodResult>,
}

/// One method's result (`dkim=pass header.d=example.com`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodResult {
    /// The method, lowercase (`spf`, `dkim`, `dmarc`).
    pub method: String,
    /// The result, lowercase (`pass`, `fail`, `none`, `softfail`).
    pub result: String,
    /// The `reason=` value, unquoted, when there is one.
    pub reason: Option<String>,
    /// The properties (`header.from=example.com`), in order.
    pub properties: Vec<Property>,
}

/// One property of a result (`smtp.mailfrom=bounce@example.com`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Property {
    /// The property type, lowercase (`smtp`, `header`, `body`, `policy`).
    pub ptype: String,
    /// The property, lowercase (`mailfrom`, `from`, `d`, `i`).
    pub name: String,
    /// The value, as written (a quoted string unquoted).
    pub value: String,
}

impl MethodResult {
    /// The value of the first `ptype.name` property.
    pub fn property(&self, ptype: &str, name: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|property| property.ptype == ptype && property.name == name)
            .map(|property| property.value.as_str())
    }
}

/// Why a field could not be read. Any of these means no result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// Longer than [`MAX_AUTHENTICATION_RESULTS_LEN`].
    #[error("the field is too long")]
    TooLong,
    /// A control character other than a tab or a line break.
    #[error("the field has a control character")]
    ControlCharacter,
    /// A comment that does not end.
    #[error("a comment does not end")]
    UnclosedComment,
    /// Comments nested deeper than [`MAX_COMMENT_DEPTH`].
    #[error("comments nest too deeply")]
    CommentTooDeep,
    /// A quoted string that does not end.
    #[error("a quoted string does not end")]
    UnclosedQuote,
    /// No authserv-id.
    #[error("the field names no server")]
    MissingAuthservId,
    /// A version other than 1 (RFC 8601 section 2.2: ignore it).
    #[error("the field has an unknown version")]
    UnsupportedVersion,
    /// More than [`MAX_RESULTS`] results or [`MAX_PROPERTIES`] properties.
    #[error("the field has too many results")]
    TooMany,
    /// Something else the grammar does not allow.
    #[error("the field is not well formed")]
    Malformed,
}

/// What the trusted field says about a message's sender: the three
/// checks the banner shows, and what they mean for the From domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SenderChecks {
    /// The server that did the checks (the authserv-id).
    pub checked_by: String,
    /// The SPF results, distinct, in order.
    pub spf: Vec<String>,
    /// The DKIM results, distinct, in order.
    pub dkim: Vec<String>,
    /// The DMARC results, distinct, in order.
    pub dmarc: Vec<String>,
    /// What they say about the From domain.
    pub from_domain: FromDomainCheck,
}

/// What the checks say about the domain in the message's From address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FromDomainCheck {
    /// The server confirmed it: DMARC passed for it (every DMARC result a
    /// pass, for that domain), or, with no DMARC result other than
    /// `none`, an SPF or DKIM pass for that domain or a parent of it.
    Confirmed,
    /// DMARC failed.
    Failed,
    /// Neither: no DMARC result, a temporary error, a pass for another
    /// domain, or nothing aligned with the From domain.
    Unconfirmed,
}

impl SenderChecks {
    /// The checks as the banner's evidence shows them ("SPF pass, DKIM
    /// pass, DMARC fail"), or `None` when the field has none of the three.
    pub fn summary(&self) -> Option<String> {
        let _ = self;
        None
    }
}

/// Parses one `Authentication-Results` value (what follows the colon).
pub fn parse(value: &str) -> Result<AuthenticationResults, ParseError> {
    let _ = value;
    Err(ParseError::Malformed)
}

/// The results Zmail trusts from a message: its topmost
/// `Authentication-Results` value (see the module documentation), parsed,
/// when it names `authserv_id` (compared ignoring case) or no authserv-id
/// is known for the account. `None` for a missing, unreadable or
/// untrusted field.
pub fn trusted(topmost: Option<&str>, authserv_id: Option<&str>) -> Option<AuthenticationResults> {
    let _ = (topmost, authserv_id);
    None
}

/// What `results` say about the sender, whose From domain is
/// `from_domain` (lowercase ASCII, as `sender_safety` reads it).
pub fn sender_checks(results: &AuthenticationResults, from_domain: Option<&str>) -> SenderChecks {
    SenderChecks {
        checked_by: results.authserv_id.clone(),
        spf: Vec::new(),
        dkim: Vec::new(),
        dmarc: Vec::new(),
        from_domain: {
            let _ = from_domain;
            FromDomainCheck::Unconfirmed
        },
    }
}

/// Whether the trusted field confirms that a message from `sender` (as
/// stored, `Name <address>`) comes from its From domain
/// ([`FromDomainCheck::Confirmed`]); `topmost` is its stored
/// `Authentication-Results` value. What "Always load remote content for
/// this sender" needs.
pub fn sender_confirmed(sender: &str, topmost: Option<&str>) -> bool {
    let _ = (sender, topmost);
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(value: &str) -> AuthenticationResults {
        parse(value).unwrap_or_else(|error| panic!("{value:?} should parse: {error}"))
    }

    fn methods(results: &AuthenticationResults) -> Vec<(&str, &str)> {
        results
            .results
            .iter()
            .map(|result| (result.method.as_str(), result.result.as_str()))
            .collect()
    }

    const GMAIL: &str = "mx.google.com;\r\n       dkim=pass header.i=@example.com header.s=s1 header.b=AbC+/1==;\r\n       spf=pass (google.com: domain of alice@example.com designates 192.0.2.1 as permitted sender) smtp.mailfrom=alice@example.com;\r\n       dmarc=pass (p=REJECT sp=REJECT dis=NONE) header.from=example.com";

    const MICROSOFT: &str = "spf=pass (sender IP is 192.0.2.1)\r\n smtp.mailfrom=example.com; dkim=pass (signature was verified)\r\n header.d=example.com;dmarc=pass action=none\r\n header.from=example.com;compauth=pass reason=100";

    #[test]
    fn reads_a_gmail_style_field() {
        let results = parsed(GMAIL);
        assert_eq!(results.authserv_id, "mx.google.com");
        assert_eq!(
            methods(&results),
            [("dkim", "pass"), ("spf", "pass"), ("dmarc", "pass")]
        );
        assert_eq!(
            results.results[0].property("header", "i"),
            Some("@example.com")
        );
        assert_eq!(results.results[0].property("header", "b"), Some("AbC+/1=="));
        assert_eq!(
            results.results[1].property("smtp", "mailfrom"),
            Some("alice@example.com")
        );
        assert_eq!(
            results.results[2].property("header", "from"),
            Some("example.com")
        );
    }

    #[test]
    fn reads_a_microsoft_style_field_skipping_bare_keys() {
        // Microsoft writes no authserv-id of its own in front: its field
        // starts with the first result, which RFC 8601 does not allow.
        assert_eq!(parse(MICROSOFT), Err(ParseError::Malformed));
        let results = parsed(&format!("mx.outlook.example; {MICROSOFT}"));
        assert_eq!(
            methods(&results),
            [
                ("spf", "pass"),
                ("dkim", "pass"),
                ("dmarc", "pass"),
                ("compauth", "pass")
            ]
        );
        assert_eq!(
            results.results[2].property("header", "from"),
            Some("example.com")
        );
        assert_eq!(results.results[3].reason.as_deref(), Some("100"));
    }

    #[test]
    fn comments_quoted_strings_and_folding_are_read() {
        let results = parsed(
            "\"mx.example.net\" (a (nested \\) comment) here)\r\n\t1;\r\n spf = pass\r\n (sender (ok)) smtp . mailfrom = \"a;dmarc=pass b\"@evil.example;\r\n dkim/1=fail reason=\"bad signature; really\" header.d=example.com",
        );
        assert_eq!(results.authserv_id, "mx.example.net");
        assert_eq!(methods(&results), [("spf", "pass"), ("dkim", "fail")]);
        assert_eq!(
            results.results[0].property("smtp", "mailfrom"),
            Some("a;dmarc=pass b@evil.example")
        );
        assert_eq!(
            results.results[1].reason.as_deref(),
            Some("bad signature; really")
        );
    }

    #[test]
    fn keywords_are_lowercased_and_none_has_no_results() {
        let results = parsed("MX.Example.NET; SPF=Pass Smtp.MailFrom=A@Example.COM");
        assert_eq!(results.authserv_id, "MX.Example.NET");
        assert_eq!(methods(&results), [("spf", "pass")]);
        assert_eq!(
            results.results[0].property("smtp", "mailfrom"),
            Some("A@Example.COM")
        );
        assert!(parsed("mx.example.net 1; none").results.is_empty());
        // A trailing `;` is tolerated.
        assert_eq!(methods(&parsed("mx.example.net; spf=pass;")), [("spf", "pass")]);
    }

    #[test]
    fn hostile_fields_are_rejected_whole() {
        let deep = format!("mx.example.net; spf=pass {}", "(".repeat(10_000));
        let deep_closed = format!(
            "mx.example.net; spf=pass {}{}",
            "(".repeat(MAX_COMMENT_DEPTH + 1),
            ")".repeat(MAX_COMMENT_DEPTH + 1)
        );
        let too_long = format!(
            "mx.example.net; spf=pass smtp.mailfrom={}",
            "a".repeat(MAX_AUTHENTICATION_RESULTS_LEN)
        );
        let too_many = format!(
            "mx.example.net{}",
            "; spf=pass".repeat(MAX_RESULTS + 1)
        );
        let too_many_properties = format!(
            "mx.example.net; spf=pass{}",
            " smtp.helo=a".repeat(MAX_PROPERTIES + 1)
        );
        for (value, error) in [
            ("", ParseError::MissingAuthservId),
            ("; spf=pass", ParseError::MissingAuthservId),
            ("mx.example.net", ParseError::Malformed),
            ("mx.example.net; spf", ParseError::Malformed),
            ("mx.example.net; =pass", ParseError::Malformed),
            ("mx.example.net; spf=", ParseError::Malformed),
            ("mx.example.net; spf=pass smtp.", ParseError::Malformed),
            ("mx.example.net; spf=pass smtp.mailfrom", ParseError::Malformed),
            ("mx.example.net; spf=pass (open", ParseError::UnclosedComment),
            ("mx.example.net; spf=pass (open \\)", ParseError::UnclosedComment),
            ("\"mx.example.net; spf=pass", ParseError::UnclosedQuote),
            ("mx.example.net; spf=pass reason=\"x", ParseError::UnclosedQuote),
            ("mx.example.net 2; spf=pass", ParseError::UnsupportedVersion),
            (
                "mx.example.net 99999999999999999999; spf=pass",
                ParseError::UnsupportedVersion,
            ),
            ("mx.example.net; spf=pass\u{1b}]0;x\u{7}", ParseError::ControlCharacter),
            ("mx.example.net; spf=pass\0", ParseError::ControlCharacter),
            ("mx.example.net; spf=pass\u{7f}", ParseError::ControlCharacter),
            (deep.as_str(), ParseError::CommentTooDeep),
            (deep_closed.as_str(), ParseError::CommentTooDeep),
            (too_long.as_str(), ParseError::TooLong),
            (too_many.as_str(), ParseError::TooMany),
            (too_many_properties.as_str(), ParseError::TooMany),
        ] {
            assert_eq!(parse(value), Err(error), "{value:?}");
        }
        // Nesting up to the limit is fine.
        let nested = format!(
            "mx.example.net; spf=pass {}x{}",
            "(".repeat(MAX_COMMENT_DEPTH),
            ")".repeat(MAX_COMMENT_DEPTH)
        );
        assert_eq!(methods(&parsed(&nested)), [("spf", "pass")]);
    }

    #[test]
    fn only_a_field_naming_the_known_server_is_trusted() {
        let field = "mx.example.net; dmarc=pass header.from=example.com";
        assert_eq!(trusted(None, None), None);
        assert_eq!(trusted(Some("mx.example.net; spf"), None), None);
        assert_eq!(
            trusted(Some(field), None).map(|results| results.authserv_id),
            Some("mx.example.net".to_owned())
        );
        assert!(trusted(Some(field), Some("MX.Example.Net")).is_some());
        assert_eq!(trusted(Some(field), Some("mx.other.example")), None);
    }

    fn checks(value: &str, from_domain: &str) -> SenderChecks {
        sender_checks(&parsed(value), Some(from_domain))
    }

    #[test]
    fn dmarc_decides_for_the_from_domain() {
        let confirmed = checks(
            "mx.example.net; spf=pass smtp.mailfrom=a@example.com; dkim=pass header.d=example.com; dmarc=pass header.from=Example.COM.",
            "example.com",
        );
        assert_eq!(confirmed.from_domain, FromDomainCheck::Confirmed);
        assert_eq!(confirmed.checked_by, "mx.example.net");
        assert_eq!(
            confirmed.summary().as_deref(),
            Some("SPF pass, DKIM pass, DMARC pass")
        );

        for (value, expected) in [
            // A pass for another domain says nothing about this one.
            (
                "mx.example.net; dmarc=pass header.from=other.example",
                FromDomainCheck::Unconfirmed,
            ),
            // A pass that names no domain.
            ("mx.example.net; dmarc=pass", FromDomainCheck::Unconfirmed),
            // A fail outweighs the passes around it.
            (
                "mx.example.net; dkim=pass header.d=example.com; dmarc=fail header.from=example.com",
                FromDomainCheck::Failed,
            ),
            (
                "mx.example.net; dmarc=pass header.from=example.com; dmarc=fail header.from=example.com",
                FromDomainCheck::Failed,
            ),
            (
                "mx.example.net; dmarc=fail header.from=other.example",
                FromDomainCheck::Failed,
            ),
            (
                "mx.example.net; dmarc=pass header.from=example.com; dmarc=temperror header.from=example.com",
                FromDomainCheck::Unconfirmed,
            ),
            // A DMARC error is not replaced by an aligned DKIM pass.
            (
                "mx.example.net; dkim=pass header.d=example.com; dmarc=permerror header.from=example.com",
                FromDomainCheck::Unconfirmed,
            ),
        ] {
            assert_eq!(checks(value, "example.com").from_domain, expected, "{value}");
        }
    }

    #[test]
    fn without_dmarc_an_aligned_spf_or_dkim_pass_confirms() {
        for (value, from, expected) in [
            // DKIM signed by the From domain or a parent of it.
            (
                "mx.example.net; dkim=pass header.d=example.com",
                "news.example.com",
                FromDomainCheck::Confirmed,
            ),
            (
                "mx.example.net; dkim=pass header.i=@Example.com",
                "example.com",
                FromDomainCheck::Confirmed,
            ),
            (
                "mx.example.net; dkim=fail header.d=example.com; dkim=pass header.d=example.com",
                "example.com",
                FromDomainCheck::Confirmed,
            ),
            // A subdomain's signature does not vouch for its parent.
            (
                "mx.example.net; dkim=pass header.d=mail.example.com",
                "example.com",
                FromDomainCheck::Unconfirmed,
            ),
            (
                "mx.example.net; dkim=pass header.d=example.com.evil.example",
                "example.com",
                FromDomainCheck::Unconfirmed,
            ),
            (
                "mx.example.net; dkim=fail header.d=example.com",
                "example.com",
                FromDomainCheck::Unconfirmed,
            ),
            // SPF for the envelope sender's domain.
            (
                "mx.example.net; dmarc=none header.from=example.com; spf=pass smtp.mailfrom=bounce@example.com",
                "example.com",
                FromDomainCheck::Confirmed,
            ),
            (
                "mx.example.net; spf=pass smtp.mailfrom=bounce@mailer.example",
                "example.com",
                FromDomainCheck::Unconfirmed,
            ),
            (
                "mx.example.net; spf=softfail smtp.mailfrom=example.com",
                "example.com",
                FromDomainCheck::Unconfirmed,
            ),
            // International domains compare in their ASCII form.
            (
                "mx.example.net; dmarc=pass header.from=m\u{00FC}ller.example",
                "xn--mller-kva.example",
                FromDomainCheck::Confirmed,
            ),
        ] {
            assert_eq!(checks(value, from).from_domain, expected, "{value} for {from}");
        }
        // No From domain: nothing is confirmed, but a fail still counts.
        let results = parsed("mx.example.net; dmarc=pass header.from=example.com");
        assert_eq!(
            sender_checks(&results, None).from_domain,
            FromDomainCheck::Unconfirmed
        );
        let results = parsed("mx.example.net; dmarc=fail header.from=example.com");
        assert_eq!(
            sender_checks(&results, None).from_domain,
            FromDomainCheck::Failed
        );
    }

    #[test]
    fn a_comment_closed_early_cannot_outvote_the_real_result() {
        // A server that copies the envelope sender into its comment as
        // written lets the sender end the comment and add a result. The
        // real result still counts, and the worst wins.
        let results = parsed(
            "mx.example.net; spf=pass (domain of \"a) ; dmarc=pass header.from=bank.example (b\"@evil.example designates 192.0.2.1) smtp.mailfrom=x@evil.example; dmarc=fail header.from=bank.example",
        );
        assert_eq!(
            sender_checks(&results, Some("bank.example")).from_domain,
            FromDomainCheck::Failed
        );
    }

    #[test]
    fn the_summary_lists_each_check_once() {
        let summary = checks(
            "mx.example.net; dkim=pass header.d=a.example; dkim=fail header.d=b.example; dkim=pass header.d=c.example; iprev=pass",
            "example.com",
        )
        .summary();
        assert_eq!(summary.as_deref(), Some("DKIM pass/fail"));
        assert_eq!(checks("mx.example.net; iprev=pass", "example.com").summary(), None);
        assert_eq!(checks("mx.example.net; none", "example.com").summary(), None);
    }

    #[test]
    fn a_sender_is_confirmed_only_by_a_trusted_pass_for_its_domain() {
        let pass = "mx.example.net; dmarc=pass header.from=example.com";
        assert!(sender_confirmed("Kai <kai@example.com>", Some(pass)));
        assert!(sender_confirmed("kai@EXAMPLE.com", Some(pass)));
        assert!(!sender_confirmed("Kai <kai@other.example>", Some(pass)));
        assert!(!sender_confirmed("Kai <kai@example.com>", None));
        assert!(!sender_confirmed(
            "Kai <kai@example.com>",
            Some("mx.example.net; dmarc=fail header.from=example.com")
        ));
        assert!(!sender_confirmed("Kai <kai@example.com>", Some("garbage")));
        assert!(!sender_confirmed("Unknown sender", Some(pass)));
    }
}
