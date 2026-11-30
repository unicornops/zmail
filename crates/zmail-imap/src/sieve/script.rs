//! Zmail's own Sieve script (RFC 5228), `zmail-vacation`: one `vacation`
//! action (RFC 5230) with the reply's subject and message, inside
//! `currentdate` tests (RFC 5260, compared with RFC 5231's `:value`) when
//! the reply has days. Its first line is Zmail's marker, and only a
//! script that starts with it is ever read back; anyone else's script is
//! never parsed.
//!
//! The subject is a quoted string with `"` and `\` escaped, and every
//! control character (line ends included) turned into a space, so it
//! can't become a header of its own. The message is a `text:` multi-line
//! string: line ends become CRLF, other control characters go, and a
//! line that starts with `.` gets another (dot-stuffing), so no line of
//! the message can end the string. Neither `variables` nor
//! `encoded-character` is required, so `${...}` in either is plain text.
//!
//! Days go in as instants in UTC, written without their zone and
//! compared as text with the server's `currentdate` in `+0000`. A
//! server may write the zone of `iso8601` as `Z` or `+00:00`; either
//! sorts after the bare time, so the start is included and the end is
//! not, as with JMAP.

use anyhow::{Result, anyhow};
use zmail_core::{auto_reply::AutoReply, time::parse_timestamp};

/// The script's first line, by which Zmail knows its own script.
pub const MARKER: &str = "# Zmail automatic reply (zmail-vacation 1)";
/// The line after it, for whoever reads the script elsewhere.
const NOTE: &str = "# Zmail rewrites this script when automatic replies change in Zmail.";

/// What Zmail's script holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VacationScript {
    /// The replies' subject, when not the server's own.
    pub subject: Option<String>,
    /// The message, with `\n` line ends.
    pub body: Option<String>,
    /// The first moment replies go out, RFC 3339 in UTC.
    pub from_date: Option<String>,
    /// The moment they stop.
    pub to_date: Option<String>,
}

impl VacationScript {
    /// The automatic reply this script is, on (`enabled`, the script is
    /// active) or off.
    pub fn reply(self, enabled: bool) -> AutoReply {
        AutoReply {
            enabled,
            from_date: self.from_date,
            to_date: self.to_date,
            subject: self.subject,
            text_body: self.body,
            html_body: None,
        }
    }
}

/// A subject as Zmail writes it: control characters as spaces, trimmed;
/// `None` when nothing is left.
pub fn normalize_subject(subject: &str) -> Option<String> {
    let subject = subject
        .chars()
        .map(|char| if char.is_control() { ' ' } else { char })
        .collect::<String>();
    let subject = subject.trim();
    (!subject.is_empty()).then(|| subject.to_owned())
}

/// A message as Zmail writes it: `\n` line ends, tabs kept and other
/// control characters gone.
pub fn normalize_body(body: &str) -> String {
    body.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|char| !char.is_control() || matches!(char, '\n' | '\t'))
        .collect()
}

/// `text` as a Sieve quoted string.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A reply's date as the script compares it: the UTC time without zone.
fn bound(date: &Option<String>) -> Result<Option<String>> {
    date.as_deref()
        .map(|date| {
            let stamp = parse_timestamp(date)
                .ok_or_else(|| anyhow!("the automatic reply's date {date:?} isn't a time"))?;
            let utc = stamp.format_utc();
            Ok(utc.trim_end_matches('Z').to_owned())
        })
        .transpose()
}

/// Zmail's script for `reply` (its switch is the script being active,
/// not part of the script). Fails only on a date that isn't a time.
pub fn write_vacation(reply: &AutoReply) -> Result<String> {
    let from = bound(&reply.from_date)?;
    let to = bound(&reply.to_date)?;
    let mut script = format!("{MARKER}\r\n{NOTE}\r\n");
    let tests = from
        .iter()
        .map(|from| ("ge", from))
        .chain(to.iter().map(|to| ("lt", to)))
        .map(|(comparison, date)| {
            format!(
                "currentdate :zone \"+0000\" :value {} \"iso8601\" {}",
                quoted(comparison),
                quoted(date)
            )
        })
        .collect::<Vec<_>>();
    script.push_str(if tests.is_empty() {
        "require \"vacation\";\r\n"
    } else {
        "require [\"vacation\", \"date\", \"relational\"];\r\n"
    });
    let mut action = String::from("vacation");
    if let Some(subject) = reply.subject.as_deref().and_then(normalize_subject) {
        action.push_str(" :subject ");
        action.push_str(&quoted(&subject));
    }
    action.push_str(" text:\r\n");
    let body = normalize_body(reply.text_body.as_deref().unwrap_or_default());
    for line in body.split('\n') {
        if line.starts_with('.') {
            action.push('.');
        }
        action.push_str(line);
        action.push_str("\r\n");
    }
    action.push_str(".\r\n;\r\n");
    match tests.as_slice() {
        [] => script.push_str(&action),
        [test] => script.push_str(&format!("if {test} {{\r\n{action}}}\r\n")),
        tests => script.push_str(&format!(
            "if allof ({}) {{\r\n{action}}}\r\n",
            tests.join(",\r\n          ")
        )),
    }
    Ok(script)
}

/// Whether `script` is Zmail's own: its first line is [`MARKER`].
pub fn is_zmail_script(script: &str) -> bool {
    script
        .split('\n')
        .next()
        .map(|line| line.trim_end_matches('\r'))
        == Some(MARKER)
}

/// What Zmail's own script holds; `None` for anyone else's script, which
/// is not read further. Zmail's script edited past reading elsewhere
/// holds nothing.
pub fn read_vacation(script: &str) -> Option<VacationScript> {
    if !is_zmail_script(script) {
        return None;
    }
    Some(
        tokens(script)
            .map(|tokens| parse(&tokens))
            .unwrap_or_default(),
    )
}

/// A string from the script as a value: CRLF as `\n`, and a multi-line
/// string's final line end dropped.
fn value_text(text: &str, multiline: bool) -> String {
    let text = text.replace("\r\n", "\n");
    match (multiline, text.strip_suffix('\n')) {
        (true, Some(text)) => text.to_owned(),
        _ => text,
    }
}

fn parse(tokens: &[Token]) -> VacationScript {
    let mut script = VacationScript::default();
    // The vacation action: its tagged arguments, then the reason.
    if let Some(start) = tokens
        .iter()
        .position(|token| *token == Token::Identifier("vacation".to_owned()))
    {
        let mut index = start + 1;
        while let Some(token) = tokens.get(index) {
            match token {
                Token::Tag(tag) if tag == "subject" => {
                    if let Some(Token::String(subject)) = tokens.get(index + 1) {
                        script.subject = Some(value_text(subject, false));
                    }
                    index += 2;
                }
                Token::Tag(tag)
                    if matches!(tag.as_str(), "days" | "seconds" | "from" | "handle") =>
                {
                    index += 2;
                }
                Token::Tag(tag) if tag == "addresses" => {
                    index += 1;
                    if tokens.get(index) == Some(&Token::Punctuation('[')) {
                        while tokens
                            .get(index)
                            .is_some_and(|token| *token != Token::Punctuation(']'))
                        {
                            index += 1;
                        }
                    }
                    index += 1;
                }
                Token::Tag(_) => index += 1,
                Token::String(body) => {
                    script.body = Some(value_text(body, true));
                    break;
                }
                _ => break,
            }
        }
    }
    // The days: `currentdate ... :value "ge"|"lt" "iso8601" "<time>"`.
    for (index, token) in tokens.iter().enumerate() {
        if *token != Token::Identifier("currentdate".to_owned()) {
            continue;
        }
        let test = tokens[index + 1..]
            .iter()
            .take_while(|token| matches!(token, Token::Tag(_) | Token::String(_)))
            .collect::<Vec<_>>();
        let comparison = test
            .iter()
            .position(|token| **token == Token::Tag("value".to_owned()))
            .and_then(|at| match test.get(at + 1) {
                Some(Token::String(comparison)) => Some(comparison.as_str()),
                _ => None,
            });
        let date = match test.last() {
            Some(Token::String(date)) => format!("{date}Z"),
            _ => continue,
        };
        let Some(stamp) = parse_timestamp(&date) else {
            continue;
        };
        match comparison {
            Some("ge") => script.from_date = Some(stamp.format_utc()),
            Some("lt") => script.to_date = Some(stamp.format_utc()),
            _ => {}
        }
    }
    script
}

/// One piece of a Sieve script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// A command or test name: `require`, `if`, `vacation`.
    Identifier(String),
    /// A tagged argument, without its colon: `subject`.
    Tag(String),
    /// A number, with its quantifier applied.
    Number(u64),
    /// A quoted or multi-line string, as its value.
    String(String),
    /// `[`, `]`, `(`, `)`, `{`, `}`, `,` or `;`.
    Punctuation(char),
}

/// The tokens of a Sieve script (RFC 5228 section 8.1), comments
/// dropped; `None` when it doesn't lex.
pub fn tokens(script: &str) -> Option<Vec<Token>> {
    let chars = script.chars().collect::<Vec<_>>();
    let mut tokens = Vec::new();
    let mut index = 0;
    let identifier_start = |char: char| char.is_ascii_alphabetic() || char == '_';
    let identifier_char = |char: char| char.is_ascii_alphanumeric() || char == '_';
    while index < chars.len() {
        let char = chars[index];
        match char {
            ' ' | '\t' | '\r' | '\n' => index += 1,
            '#' => {
                while index < chars.len() && chars[index] != '\n' {
                    index += 1;
                }
            }
            '/' if chars.get(index + 1) == Some(&'*') => {
                index += 2;
                loop {
                    if index + 1 >= chars.len() {
                        return None;
                    }
                    if chars[index] == '*' && chars[index + 1] == '/' {
                        index += 2;
                        break;
                    }
                    index += 1;
                }
            }
            '"' => {
                index += 1;
                let mut value = String::new();
                loop {
                    match chars.get(index)? {
                        '\\' => {
                            value.push(*chars.get(index + 1)?);
                            index += 2;
                        }
                        '"' => {
                            index += 1;
                            break;
                        }
                        other => {
                            value.push(*other);
                            index += 1;
                        }
                    }
                }
                tokens.push(Token::String(value));
            }
            ':' if chars
                .get(index + 1)
                .is_some_and(|next| identifier_start(*next)) =>
            {
                let start = index + 1;
                index = start;
                while index < chars.len() && identifier_char(chars[index]) {
                    index += 1;
                }
                tokens.push(Token::Tag(
                    chars[start..index]
                        .iter()
                        .collect::<String>()
                        .to_ascii_lowercase(),
                ));
            }
            '0'..='9' => {
                let start = index;
                while index < chars.len() && chars[index].is_ascii_digit() {
                    index += 1;
                }
                let mut number = chars[start..index]
                    .iter()
                    .collect::<String>()
                    .parse::<u64>()
                    .ok()?;
                let quantifier = match chars.get(index).map(char::to_ascii_uppercase) {
                    Some('K') => Some(1 << 10),
                    Some('M') => Some(1 << 20),
                    Some('G') => Some(1 << 30),
                    _ => None,
                };
                if let Some(quantifier) = quantifier {
                    number = number.checked_mul(quantifier)?;
                    index += 1;
                }
                tokens.push(Token::Number(number));
            }
            '[' | ']' | '(' | ')' | '{' | '}' | ',' | ';' => {
                tokens.push(Token::Punctuation(char));
                index += 1;
            }
            char if identifier_start(char) => {
                let start = index;
                while index < chars.len() && identifier_char(chars[index]) {
                    index += 1;
                }
                let name = chars[start..index]
                    .iter()
                    .collect::<String>()
                    .to_ascii_lowercase();
                if name == "text" && chars.get(index) == Some(&':') {
                    index += 1;
                    let (value, next) = multiline(&chars, index)?;
                    tokens.push(Token::String(value));
                    index = next;
                } else {
                    tokens.push(Token::Identifier(name));
                }
            }
            _ => return None,
        }
    }
    Some(tokens)
}

/// A `text:` string from just after its colon: spaces, then a comment or
/// the line end, then lines up to one that is only `.`, each with a
/// leading `.` removed. Returns the value and where the script goes on.
fn multiline(chars: &[char], mut index: usize) -> Option<(String, usize)> {
    while matches!(chars.get(index), Some(' ' | '\t')) {
        index += 1;
    }
    // The rest of the `text:` line: a comment, or nothing.
    if chars.get(index) == Some(&'#') {
        while chars.get(index).is_some_and(|char| *char != '\n') {
            index += 1;
        }
    } else if chars.get(index) == Some(&'\r') {
        index += 1;
    }
    if chars.get(index) != Some(&'\n') {
        return None;
    }
    index += 1;
    let mut value = String::new();
    loop {
        let end = chars[index..].iter().position(|char| *char == '\n')? + index;
        let line = &chars[index..end];
        let line = line.strip_suffix(&['\r']).unwrap_or(line);
        index = end + 1;
        if line == ['.'] {
            return Some((value, index));
        }
        let line = line.strip_prefix(&['.']).unwrap_or(line);
        value.extend(line);
        value.push_str("\r\n");
    }
}
