#![no_main]
//! Fuzzes Zmail's Sieve vacation script (`zmail_imap::sieve::script`,
//! #138): the subject and message a user types, written into the script
//! Zmail uploads to their ManageSieve server, and any script read back.
//!
//! Byte 0 picks whether the reply has days; the rest, split at the first
//! NUL, is the subject and the message. Besides the sanitizer, it checks
//! that:
//! * the script has CRLF line ends only and no NUL;
//! * the subject and message never leave their strings: the script's
//!   commands and tests are always the same ones;
//! * the script reads back as the subject and message Zmail wrote;
//! * reading any text never panics, and someone else's script (one
//!   without Zmail's marker) is never read.

use libfuzzer_sys::fuzz_target;
use zmail_core::auto_reply::AutoReply;
use zmail_imap::sieve::script::{
    Token, normalize_body, normalize_subject, read_vacation, tokens, write_vacation,
};

fuzz_target!(|data: &[u8]| {
    let Some((&control, rest)) = data.split_first() else {
        return;
    };
    let text = String::from_utf8_lossy(rest);

    // Any text as a script.
    let _ = tokens(&text);
    if !text.starts_with("# Zmail automatic reply (zmail-vacation 1)") {
        assert_eq!(read_vacation(&text), None);
    } else {
        let _ = read_vacation(&text);
    }

    let (subject, body) = text.split_once('\0').unwrap_or((&text, ""));
    let dated = control & 1 != 0;
    let reply = AutoReply {
        enabled: true,
        from_date: dated.then(|| "2026-12-19T23:00:00Z".to_owned()),
        to_date: (control & 2 != 0).then(|| "2027-01-04T23:00:00Z".to_owned()),
        subject: Some(subject.to_owned()),
        text_body: Some(body.to_owned()),
        html_body: None,
    };
    let script = write_vacation(&reply).expect("Zmail's script is always written");
    assert!(!script.contains('\0'));
    assert!(!script.replace("\r\n", "").contains(['\r', '\n']));
    let identifiers = tokens(&script)
        .expect("Zmail's script always lexes")
        .into_iter()
        .filter_map(|token| match token {
            Token::Identifier(name) => Some(name),
            _ => None,
        })
        .collect::<Vec<_>>();
    let expected: &[&str] = match (reply.from_date.is_some(), reply.to_date.is_some()) {
        (false, false) => &["require", "vacation"],
        (true, true) => &[
            "require",
            "if",
            "allof",
            "currentdate",
            "currentdate",
            "vacation",
        ],
        _ => &["require", "if", "currentdate", "vacation"],
    };
    assert_eq!(identifiers, expected);
    let read = read_vacation(&script).expect("Zmail's own script is read");
    assert_eq!(read.subject, normalize_subject(subject));
    assert_eq!(read.body, Some(normalize_body(body)));
    assert_eq!(read.from_date, reply.from_date);
    assert_eq!(read.to_date, reply.to_date);
});
