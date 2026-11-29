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
//! carry it ([`trusted`]); a field without one does not match.
//!
//! Microsoft 365 and Outlook.com write their field without an authserv-id
//! (`spf=pass (sender IP is …) smtp.mailfrom=…; dkim=…;dmarc=pass
//! action=none header.from=…`), which RFC 8601 does not allow. Zmail reads
//! it anyway: trust here comes from the field's position, not its name,
//! and no account has a known authserv-id yet, so refusing it would only
//! take the checks away from everyone on those services.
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
//! where real servers are: a field that starts with a result has no
//! authserv-id (Microsoft's), a `key=value` without a property type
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
    /// written (unquoted); `None` for a field that starts with its first
    /// result, as Microsoft's do.
    pub authserv_id: Option<String>,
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
    /// The server that did the checks (the authserv-id), when the field
    /// names one.
    pub checked_by: Option<String>,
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
        let checks: Vec<String> = [
            ("SPF", &self.spf),
            ("DKIM", &self.dkim),
            ("DMARC", &self.dmarc),
        ]
        .into_iter()
        .filter(|(_, results)| !results.is_empty())
        .map(|(label, results)| format!("{label} {}", results.join("/")))
        .collect();
        (!checks.is_empty()).then(|| checks.join(", "))
    }
}

/// Parses one `Authentication-Results` value (what follows the colon).
pub fn parse(value: &str) -> Result<AuthenticationResults, ParseError> {
    if value.len() > MAX_AUTHENTICATION_RESULTS_LEN {
        return Err(ParseError::TooLong);
    }
    if value
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\r' | '\n'))
    {
        return Err(ParseError::ControlCharacter);
    }
    let mut cursor = Cursor { text: value, at: 0 };
    cursor.skip_cfws()?;
    let authserv_id = if cursor.starts_with_result() {
        // Microsoft's shape: no authserv-id, straight to the first result.
        None
    } else {
        let authserv_id = if cursor.peek() == Some(b'"') {
            cursor.quoted()?
        } else {
            cursor.token().to_owned()
        };
        if authserv_id.trim().is_empty() {
            return Err(ParseError::MissingAuthservId);
        }
        cursor.skip_cfws()?;
        if cursor.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            let version = cursor.take_while(|byte| byte.is_ascii_digit());
            if version != "1" {
                return Err(ParseError::UnsupportedVersion);
            }
        }
        Some(authserv_id)
    };

    let mut results = Vec::new();
    let mut no_result = false;
    // Without an authserv-id the first result has no `;` before it.
    let mut separated = authserv_id.is_none();
    loop {
        cursor.skip_cfws()?;
        if separated {
            separated = false;
        } else {
            match cursor.peek() {
                None => break,
                Some(b';') => cursor.at += 1,
                Some(_) => return Err(ParseError::Malformed),
            }
            cursor.skip_cfws()?;
            if cursor.peek().is_none() {
                // A trailing `;`.
                break;
            }
        }
        if no_result {
            return Err(ParseError::Malformed);
        }
        let method = cursor.keyword()?;
        cursor.skip_cfws()?;
        if method == "none" && !matches!(cursor.peek(), Some(b'=' | b'/')) {
            // `none` stands alone: no checks were done.
            if !results.is_empty() {
                return Err(ParseError::Malformed);
            }
            no_result = true;
            continue;
        }
        if cursor.peek() == Some(b'/') {
            cursor.at += 1;
            cursor.skip_cfws()?;
            if cursor.take_while(|byte| byte.is_ascii_digit()).is_empty() {
                return Err(ParseError::Malformed);
            }
            cursor.skip_cfws()?;
        }
        cursor.expect(b'=')?;
        cursor.skip_cfws()?;
        let result = cursor.keyword()?;
        let mut reason = None;
        let mut properties = Vec::new();
        loop {
            cursor.skip_cfws()?;
            if matches!(cursor.peek(), None | Some(b';')) {
                break;
            }
            let key = cursor.keyword()?;
            cursor.skip_cfws()?;
            match cursor.peek() {
                Some(b'.') => {
                    cursor.at += 1;
                    cursor.skip_cfws()?;
                    let name = cursor.keyword()?;
                    cursor.skip_cfws()?;
                    cursor.expect(b'=')?;
                    let value = cursor.property_value()?;
                    if properties.len() == MAX_PROPERTIES {
                        return Err(ParseError::TooMany);
                    }
                    properties.push(Property {
                        ptype: key,
                        name,
                        value,
                    });
                }
                Some(b'=') => {
                    // `reason=`, or a key without a property type
                    // (`action=none`), which is skipped.
                    cursor.at += 1;
                    let value = cursor.property_value()?;
                    if key == "reason" && reason.is_none() {
                        reason = Some(value);
                    }
                }
                _ => return Err(ParseError::Malformed),
            }
        }
        if results.len() == MAX_RESULTS {
            return Err(ParseError::TooMany);
        }
        results.push(MethodResult {
            method,
            result,
            reason,
            properties,
        });
    }
    if results.is_empty() && !no_result {
        return Err(ParseError::Malformed);
    }
    Ok(AuthenticationResults {
        authserv_id,
        results,
    })
}

/// A position in the value being parsed. It only ever stops on an ASCII
/// byte or at the end, so slicing the text there is always on a character
/// boundary.
#[derive(Clone)]
struct Cursor<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Cursor<'a> {
    /// Whether a method result (`spf=pass`, `dkim/1=pass`) starts here,
    /// rather than an authserv-id: a keyword followed by `=` or `/`. Looks
    /// ahead without moving.
    fn starts_with_result(&self) -> bool {
        let mut ahead = self.clone();
        ahead.keyword().is_ok()
            && ahead.skip_cfws().is_ok()
            && matches!(ahead.peek(), Some(b'=' | b'/'))
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn rest(&self) -> &'a str {
        self.text.get(self.at..).unwrap_or_default()
    }

    fn expect(&mut self, byte: u8) -> Result<(), ParseError> {
        if self.peek() == Some(byte) {
            self.at += 1;
            Ok(())
        } else {
            Err(ParseError::Malformed)
        }
    }

    /// The ASCII bytes from here for which `keep` holds.
    fn take_while(&mut self, keep: impl Fn(u8) -> bool) -> &'a str {
        let start = self.at;
        while self
            .peek()
            .is_some_and(|byte| byte.is_ascii() && keep(byte))
        {
            self.at += 1;
        }
        &self.text[start..self.at]
    }

    /// Spaces, tabs, line breaks (folding) and comments.
    fn skip_cfws(&mut self) -> Result<(), ParseError> {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\r' | b'\n') => self.at += 1,
                Some(b'(') => self.skip_comment()?,
                _ => return Ok(()),
            }
        }
    }

    /// A comment, from its `(`: nested comments and quoted pairs, to
    /// [`MAX_COMMENT_DEPTH`]. A quoted string means nothing in a comment
    /// (RFC 5322), so a `"` does not hide a `)`.
    fn skip_comment(&mut self) -> Result<(), ParseError> {
        let bytes = self.text.as_bytes();
        let mut depth = 0usize;
        while let Some(&byte) = bytes.get(self.at) {
            self.at += 1;
            match byte {
                b'\\' => {
                    // The quoted character, all of it.
                    let Some(ch) = self.rest().chars().next() else {
                        return Err(ParseError::UnclosedComment);
                    };
                    self.at += ch.len_utf8();
                }
                b'(' => {
                    depth += 1;
                    if depth > MAX_COMMENT_DEPTH {
                        return Err(ParseError::CommentTooDeep);
                    }
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        Err(ParseError::UnclosedComment)
    }

    /// A quoted string, from its `"`, unquoted and unfolded.
    fn quoted(&mut self) -> Result<String, ParseError> {
        self.at += 1;
        let mut value = String::new();
        let mut chars = self.rest().char_indices();
        while let Some((index, ch)) = chars.next() {
            match ch {
                '"' => {
                    self.at += index + 1;
                    return Ok(value);
                }
                '\\' => match chars.next() {
                    Some((_, quoted)) => value.push(quoted),
                    None => break,
                },
                '\r' | '\n' => {}
                ch => value.push(ch),
            }
        }
        Err(ParseError::UnclosedQuote)
    }

    /// A token: up to a space, a comment, a quote, `;` or `=`.
    fn token(&mut self) -> &'a str {
        let start = self.at;
        while let Some(byte) = self.peek() {
            if matches!(
                byte,
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'(' | b')' | b'"' | b'='
            ) {
                break;
            }
            // A character outside ASCII is part of the token, whole.
            let len = self.rest().chars().next().map_or(1, char::len_utf8);
            self.at += len;
        }
        &self.text[start..self.at]
    }

    /// A method, result, property type or property name: letters,
    /// digits, `-` and `_`, lowercased. Empty is an error.
    fn keyword(&mut self) -> Result<String, ParseError> {
        let keyword =
            self.take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
        if keyword.is_empty() {
            Err(ParseError::Malformed)
        } else {
            Ok(keyword.to_ascii_lowercase())
        }
    }

    /// A property or `reason` value: up to a space, a comment or `;`,
    /// with any quoted string in it unquoted (`"a b"@example.com`).
    fn property_value(&mut self) -> Result<String, ParseError> {
        self.skip_cfws()?;
        let mut value = String::new();
        while let Some(byte) = self.peek() {
            match byte {
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'(' => break,
                b'"' => value.push_str(&self.quoted()?),
                _ => {
                    let Some(ch) = self.rest().chars().next() else {
                        break;
                    };
                    value.push(ch);
                    self.at += ch.len_utf8();
                }
            }
        }
        Ok(value)
    }
}

/// The results Zmail trusts from a message: its topmost
/// `Authentication-Results` value (see the module documentation), parsed,
/// when it names `authserv_id` (compared ignoring case) or no authserv-id
/// is known for the account. `None` for a missing, unreadable or
/// untrusted field.
pub fn trusted(topmost: Option<&str>, authserv_id: Option<&str>) -> Option<AuthenticationResults> {
    let results = parse(topmost?).ok()?;
    match authserv_id {
        // A field naming no server never matches a known one.
        Some(expected)
            if !results
                .authserv_id
                .as_deref()
                .is_some_and(|named| named.eq_ignore_ascii_case(expected.trim())) =>
        {
            None
        }
        _ => Some(results),
    }
}

/// What `results` say about the sender, whose From domain is
/// `from_domain` (lowercase ASCII, as `sender_safety` reads it).
pub fn sender_checks(results: &AuthenticationResults, from_domain: Option<&str>) -> SenderChecks {
    let distinct = |method: &str| {
        results
            .results
            .iter()
            .filter(|result| result.method == method)
            .fold(Vec::<String>::new(), |mut seen, result| {
                if !seen.contains(&result.result) {
                    seen.push(result.result.clone());
                }
                seen
            })
    };
    let from = from_domain.and_then(ascii_domain);
    let dmarc: Vec<&MethodResult> = results
        .results
        .iter()
        .filter(|result| result.method == "dmarc")
        .collect();
    let from_domain = if dmarc.iter().any(|result| result.result == "fail") {
        FromDomainCheck::Failed
    } else if let Some(from) = from.as_deref() {
        let dmarc_passed = !dmarc.is_empty()
            && dmarc.iter().all(|result| {
                result.result == "pass"
                    && result
                        .property("header", "from")
                        .and_then(value_domain)
                        .as_deref()
                        == Some(from)
            });
        let no_dmarc_policy = dmarc.iter().all(|result| result.result == "none");
        if dmarc_passed || (no_dmarc_policy && aligned_pass(results, from)) {
            FromDomainCheck::Confirmed
        } else {
            FromDomainCheck::Unconfirmed
        }
    } else {
        FromDomainCheck::Unconfirmed
    };
    SenderChecks {
        checked_by: results.authserv_id.clone(),
        spf: distinct("spf"),
        dkim: distinct("dkim"),
        dmarc: distinct("dmarc"),
        from_domain,
    }
}

/// Whether an SPF pass for the envelope sender's domain
/// (`smtp.mailfrom`) or a DKIM pass for the signing domain (`header.d`,
/// else the domain of `header.i`) is aligned with `from`: the same
/// domain, or a parent of it. A subdomain does not vouch for its parent
/// (stricter than DMARC's relaxed alignment, which needs the public
/// suffix list), so `news.example.com` signing for `example.com` does not
/// count.
fn aligned_pass(results: &AuthenticationResults, from: &str) -> bool {
    let aligned = |domain: &str| {
        from == domain
            || from
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    };
    results.results.iter().any(|result| {
        let domain = match (result.method.as_str(), result.result.as_str()) {
            ("dkim", "pass") => result
                .property("header", "d")
                .or_else(|| result.property("header", "i"))
                .and_then(value_domain),
            ("spf", "pass") => result.property("smtp", "mailfrom").and_then(value_domain),
            _ => None,
        };
        domain.is_some_and(|domain| aligned(&domain))
    })
}

/// The domain a property value names: what follows its last `@` (an
/// address, or `@example.com` for `header.i`), or the whole value.
fn value_domain(value: &str) -> Option<String> {
    let value = value.trim().trim_matches(|ch| matches!(ch, '<' | '>'));
    let domain = value.rsplit_once('@').map_or(value, |(_, domain)| domain);
    ascii_domain(domain)
}

/// A domain as the checks compare it: lowercase ASCII (`xn--` labels for
/// international ones), without a trailing dot; `None` when it is not a
/// domain name.
fn ascii_domain(domain: &str) -> Option<String> {
    let domain = domain.trim().trim_end_matches('.');
    if domain.is_empty() {
        return None;
    }
    match url::Host::parse(&domain.to_lowercase()) {
        Ok(url::Host::Domain(domain)) => Some(domain.trim_end_matches('.').to_ascii_lowercase()),
        _ => None,
    }
}

/// Whether the trusted field confirms that a message from `sender` (as
/// stored, `Name <address>`) comes from its From domain
/// ([`FromDomainCheck::Confirmed`]); `topmost` is its stored
/// `Authentication-Results` value. What "Always load remote content for
/// this sender" needs.
pub fn sender_confirmed(sender: &str, topmost: Option<&str>) -> bool {
    let Some(results) = trusted(topmost, None) else {
        return false;
    };
    let from = crate::sender_safety::from_domain(sender);
    sender_checks(&results, from.as_deref()).from_domain == FromDomainCheck::Confirmed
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
        assert_eq!(results.authserv_id.as_deref(), Some("mx.google.com"));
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

    /// Microsoft 365 and Outlook.com's field, on one line as they write it.
    const MICROSOFT_ONE_LINE: &str = "spf=pass (sender IP is 1.2.3.4) smtp.mailfrom=example.com; dkim=pass (signature was verified) header.d=example.com;dmarc=pass action=none header.from=example.com;compauth=pass reason=100";

    #[test]
    fn reads_a_microsoft_field_without_an_authserv_id() {
        // Microsoft writes no authserv-id: its field starts with the first
        // result. Trust comes from the field being topmost, so it is read.
        for value in [MICROSOFT, MICROSOFT_ONE_LINE] {
            let results = parsed(value);
            assert_eq!(results.authserv_id, None, "{value}");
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
            let checks = sender_checks(&results, Some("example.com"));
            assert_eq!(checks.from_domain, FromDomainCheck::Confirmed);
            assert_eq!(checks.checked_by, None);
            assert_eq!(
                checks.summary().as_deref(),
                Some("SPF pass, DKIM pass, DMARC pass")
            );
        }
        assert!(sender_confirmed(
            "Kai <kai@example.com>",
            Some(MICROSOFT_ONE_LINE)
        ));
        // With an authserv-id in front it reads the same, and names it.
        let named = parsed(&format!("mx.outlook.example; {MICROSOFT}"));
        assert_eq!(named.authserv_id.as_deref(), Some("mx.outlook.example"));
        assert_eq!(named.results, parsed(MICROSOFT).results);
        // A method with a version starts a result too.
        assert_eq!(
            methods(&parsed("dkim/1=pass header.d=example.com")),
            [("dkim", "pass")]
        );
    }

    #[test]
    fn a_microsoft_dmarc_fail_is_a_fail() {
        let failed = "spf=fail (sender IP is 1.2.3.4) smtp.mailfrom=evil.example; dkim=none (message not signed) header.d=none;dmarc=fail action=quarantine header.from=example.com;compauth=fail reason=000";
        let results = parsed(failed);
        assert_eq!(results.authserv_id, None);
        assert_eq!(
            sender_checks(&results, Some("example.com")).from_domain,
            FromDomainCheck::Failed
        );
        assert!(!sender_confirmed("Kai <kai@example.com>", Some(failed)));
    }

    #[test]
    fn a_field_without_an_authserv_id_never_matches_a_known_one() {
        assert!(trusted(Some(MICROSOFT_ONE_LINE), None).is_some());
        assert_eq!(
            trusted(Some(MICROSOFT_ONE_LINE), Some("mx.outlook.example")),
            None
        );
        // Nor does something that only looks like a server's name.
        assert_eq!(parse("spf"), Err(ParseError::Malformed));
        assert_eq!(
            parse("spf=pass smtp.mailfrom=example.com").map(|r| r.authserv_id),
            Ok(None)
        );
    }

    #[test]
    fn comments_quoted_strings_and_folding_are_read() {
        let results = parsed(
            "\"mx.example.net\" (a (nested \\) comment) here)\r\n\t1;\r\n spf = pass\r\n (sender (ok)) smtp . mailfrom = \"a;dmarc=pass b\"@evil.example;\r\n dkim/1=fail reason=\"bad signature; really\" header.d=example.com",
        );
        assert_eq!(results.authserv_id.as_deref(), Some("mx.example.net"));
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
        assert_eq!(results.authserv_id.as_deref(), Some("MX.Example.NET"));
        assert_eq!(methods(&results), [("spf", "pass")]);
        assert_eq!(
            results.results[0].property("smtp", "mailfrom"),
            Some("A@Example.COM")
        );
        assert!(parsed("mx.example.net 1; none").results.is_empty());
        // A trailing `;` is tolerated.
        assert_eq!(
            methods(&parsed("mx.example.net; spf=pass;")),
            [("spf", "pass")]
        );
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
        let too_many = format!("mx.example.net{}", "; spf=pass".repeat(MAX_RESULTS + 1));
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
            (
                "mx.example.net; spf=pass smtp.mailfrom",
                ParseError::Malformed,
            ),
            (
                "mx.example.net; spf=pass (open",
                ParseError::UnclosedComment,
            ),
            (
                "mx.example.net; spf=pass (open \\)",
                ParseError::UnclosedComment,
            ),
            ("\"mx.example.net; spf=pass", ParseError::UnclosedQuote),
            (
                "mx.example.net; spf=pass reason=\"x",
                ParseError::UnclosedQuote,
            ),
            ("mx.example.net 2; spf=pass", ParseError::UnsupportedVersion),
            (
                "mx.example.net 99999999999999999999; spf=pass",
                ParseError::UnsupportedVersion,
            ),
            (
                "mx.example.net; spf=pass\u{1b}]0;x\u{7}",
                ParseError::ControlCharacter,
            ),
            ("mx.example.net; spf=pass\0", ParseError::ControlCharacter),
            (
                "mx.example.net; spf=pass\u{7f}",
                ParseError::ControlCharacter,
            ),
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
            trusted(Some(field), None).and_then(|results| results.authserv_id),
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
        assert_eq!(confirmed.checked_by.as_deref(), Some("mx.example.net"));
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
            assert_eq!(
                checks(value, "example.com").from_domain,
                expected,
                "{value}"
            );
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
            assert_eq!(
                checks(value, from).from_domain,
                expected,
                "{value} for {from}"
            );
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
        assert_eq!(
            checks("mx.example.net; iprev=pass", "example.com").summary(),
            None
        );
        assert_eq!(
            checks("mx.example.net; none", "example.com").summary(),
            None
        );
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
