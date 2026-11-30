//! Zmail's own Sieve script (#138): what it writes for each automatic
//! reply, that the subject and the message can't leave their strings
//! whatever they hold, and that only a script with Zmail's marker is
//! read back.

use zmail_core::auto_reply::AutoReply;

use super::script::{
    MARKER, Token, VacationScript, is_zmail_script, normalize_body, normalize_subject,
    read_vacation, tokens, write_vacation,
};

fn away() -> AutoReply {
    AutoReply {
        enabled: true,
        from_date: None,
        to_date: None,
        subject: Some("Away".to_owned()),
        text_body: Some("Back on Monday.\nRob".to_owned()),
        html_body: None,
    }
}

/// The identifiers of a script, in order: its commands and tests.
fn identifiers(script: &str) -> Vec<String> {
    tokens(script)
        .expect("Zmail's script lexes")
        .into_iter()
        .filter_map(|token| match token {
            Token::Identifier(name) => Some(name),
            _ => None,
        })
        .collect()
}

#[test]
fn an_undated_reply_is_one_vacation_action() {
    let script = write_vacation(&away()).expect("written");
    assert_eq!(
        script,
        concat!(
            "# Zmail automatic reply (zmail-vacation 1)\r\n",
            "# Zmail rewrites this script when automatic replies change in Zmail.\r\n",
            "require \"vacation\";\r\n",
            "vacation :subject \"Away\" text:\r\n",
            "Back on Monday.\r\n",
            "Rob\r\n",
            ".\r\n",
            ";\r\n",
        )
    );
    assert!(script.starts_with(MARKER));
    assert!(is_zmail_script(&script));
    assert_eq!(identifiers(&script), ["require", "vacation"]);
    assert_eq!(
        read_vacation(&script),
        Some(VacationScript {
            subject: Some("Away".to_owned()),
            body: Some("Back on Monday.\nRob".to_owned()),
            from_date: None,
            to_date: None,
        })
    );
    assert_eq!(
        read_vacation(&script).expect("ours").reply(true),
        away(),
        "read back as it was written"
    );
}

#[test]
fn days_are_currentdate_tests_in_utc() {
    let reply = AutoReply {
        from_date: Some("2026-12-19T23:00:00Z".to_owned()),
        to_date: Some("2027-01-04T23:00:00Z".to_owned()),
        subject: None,
        ..away()
    };
    let script = write_vacation(&reply).expect("written");
    assert_eq!(
        script,
        concat!(
            "# Zmail automatic reply (zmail-vacation 1)\r\n",
            "# Zmail rewrites this script when automatic replies change in Zmail.\r\n",
            "require [\"vacation\", \"date\", \"relational\"];\r\n",
            "if allof (currentdate :zone \"+0000\" :value \"ge\" \"iso8601\" \"2026-12-19T23:00:00\",\r\n",
            "          currentdate :zone \"+0000\" :value \"lt\" \"iso8601\" \"2027-01-04T23:00:00\") {\r\n",
            "vacation text:\r\n",
            "Back on Monday.\r\n",
            "Rob\r\n",
            ".\r\n",
            ";\r\n",
            "}\r\n",
        )
    );
    assert_eq!(read_vacation(&script).expect("ours").reply(true), reply);

    // Only a start, or only an end: one test.
    for (from, to, comparison) in [
        (Some("2026-12-19T23:00:00Z"), None, "\"ge\""),
        (None, Some("2027-01-04T23:00:00Z"), "\"lt\""),
    ] {
        let reply = AutoReply {
            from_date: from.map(str::to_owned),
            to_date: to.map(str::to_owned),
            ..away()
        };
        let script = write_vacation(&reply).expect("written");
        assert!(script.contains("\r\nif currentdate :zone \"+0000\" :value "));
        assert!(script.contains(comparison));
        assert_eq!(
            identifiers(&script),
            ["require", "if", "currentdate", "vacation"]
        );
        assert_eq!(read_vacation(&script).expect("ours").reply(false), {
            AutoReply {
                enabled: false,
                ..reply
            }
        });
    }

    // A date that isn't an instant is never written.
    let unreadable = AutoReply {
        from_date: Some("next week".to_owned()),
        ..away()
    };
    assert!(write_vacation(&unreadable).is_err());
}

#[test]
fn the_subject_and_message_stay_inside_their_strings() {
    let reply = AutoReply {
        subject: Some("He said \"hi\" \\ bye\r\nBcc: someone@example.test".to_owned()),
        text_body: Some(
            [
                ".",
                "..",
                ".hidden",
                "keep;",
                "}",
                "discard;",
                "# not a comment",
                "/* nor this */",
                "text:",
                "\"quoted\" \\ back",
                "${hex:41} ${1}",
                "Grüße, 日本",
            ]
            .join("\n"),
        ),
        ..away()
    };
    let script = write_vacation(&reply).expect("written");
    assert!(
        script.contains(":subject \"He said \\\"hi\\\" \\\\ bye  Bcc: someone@example.test\""),
        "{script}"
    );
    assert!(
        script.contains("\r\n..\r\n...\r\n..hidden\r\nkeep;\r\n"),
        "{script}"
    );
    assert_eq!(identifiers(&script), ["require", "vacation"]);
    let read = read_vacation(&script).expect("ours");
    assert_eq!(
        read.subject.as_deref(),
        Some("He said \"hi\" \\ bye  Bcc: someone@example.test")
    );
    assert_eq!(read.body, reply.text_body);
}

#[test]
fn line_ends_and_control_characters_are_made_safe() {
    assert_eq!(
        normalize_body("one\r\ntwo\rthree\nfour"),
        "one\ntwo\nthree\nfour"
    );
    assert_eq!(
        normalize_body("tab\tkept, nul\0 and bell\x07 not"),
        "tab\tkept, nul and bell not"
    );
    assert_eq!(
        normalize_subject("  Away\r\n\tnow  ").as_deref(),
        Some("Away   now")
    );
    assert_eq!(normalize_subject(" \r\n "), None);

    let reply = AutoReply {
        subject: Some("\r\n".to_owned()),
        text_body: Some("carriage\rreturn\0".to_owned()),
        ..away()
    };
    let script = write_vacation(&reply).expect("written");
    assert!(
        !script.contains(":subject"),
        "an empty subject is the server's own"
    );
    assert!(!script.contains('\0'));
    let read = read_vacation(&script).expect("ours");
    assert_eq!(read.subject, None);
    assert_eq!(read.body.as_deref(), Some("carriage\nreturn"));
    // An empty message is an empty reason, and a trailing empty line
    // survives.
    for body in ["", "trailing\n", "\n\n"] {
        let reply = AutoReply {
            text_body: Some(body.to_owned()),
            ..away()
        };
        let read = read_vacation(&write_vacation(&reply).expect("written")).expect("ours");
        assert_eq!(read.body.as_deref(), Some(body));
    }
}

/// A small deterministic generator, so the property test needs no
/// dependency and fails the same way every time.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn text(&mut self, pieces: &[&str]) -> String {
        let length = self.next() % 24;
        (0..length)
            .map(|_| pieces[(self.next() % pieces.len() as u64) as usize])
            .collect()
    }
}

/// Every shape the escaping has to survive, glued together at random.
const PIECES: &[&str] = &[
    "a", "Z", " ", "\t", "\r", "\n", "\r\n", ".", "..", "\"", "\\", ";", "{", "}", "[", "]", "(",
    ")", ",", "#", "/*", "*/", ":", "text:", "keep", "discard", "vacation", "${", "hex:", "}",
    "\0", "\x07", "\x1b", "\u{7f}", "\u{85}", "\u{2028}", "é", "日", "🙂", "\u{feff}",
];

#[test]
fn any_subject_and_message_round_trip_and_stay_one_action() {
    let mut random = XorShift(0x5eed_0138);
    for round in 0..3000 {
        let subject = random.text(PIECES);
        let body = random.text(PIECES);
        let dated = round % 3 == 0;
        let reply = AutoReply {
            enabled: true,
            from_date: dated.then(|| "2026-12-19T23:00:00Z".to_owned()),
            to_date: None,
            subject: Some(subject.clone()),
            text_body: Some(body.clone()),
            html_body: None,
        };
        let script = write_vacation(&reply).expect("written");
        // Nothing but CRLF line ends, and no NUL.
        assert!(!script.contains('\0'), "{script:?}");
        assert!(
            !script.replace("\r\n", "").contains(['\r', '\n']),
            "{script:?}"
        );
        let expected = if dated {
            vec!["require", "if", "currentdate", "vacation"]
        } else {
            vec!["require", "vacation"]
        };
        assert_eq!(
            identifiers(&script),
            expected,
            "{subject:?} {body:?}\n{script}"
        );
        let read = read_vacation(&script).expect("ours");
        assert_eq!(read.subject, normalize_subject(&subject), "{subject:?}");
        assert_eq!(read.body, Some(normalize_body(&body)), "{body:?}");
        assert_eq!(read.from_date, reply.from_date);
    }
}

#[test]
fn only_zmails_own_script_is_read() {
    // Someone's own filters, even with a vacation action, are not read.
    for script in [
        "require \"vacation\";\r\nvacation \"I'm away\";\r\n",
        "require [\"fileinto\"];\r\nif header :contains \"subject\" \"x\" { fileinto \"X\"; }\r\n",
        "",
        // The marker anywhere but the first line is someone else's text.
        "keep;\r\n# Zmail automatic reply (zmail-vacation 1)\r\n",
    ] {
        assert!(!is_zmail_script(script), "{script}");
        assert_eq!(read_vacation(script), None, "{script}");
    }
    // Zmail's script, edited past reading elsewhere: still Zmail's, with
    // nothing to show.
    let edited = format!("{MARKER}\r\nthis is {{ not sieve \"\r\n");
    assert!(is_zmail_script(&edited));
    assert_eq!(read_vacation(&edited), Some(VacationScript::default()));
}

#[test]
fn the_lexer_reads_comments_strings_and_multiline_text() {
    let script = concat!(
        "# a comment\r\n",
        "/* a\r\n block */ require [\"a\", \"b\\\"c\"];\r\n",
        "vacation :days 7 :subject \"x\" text: # trailing comment\r\n",
        "..one\r\n",
        "two\r\n",
        ".\r\n",
        ";\r\n",
    );
    assert_eq!(
        tokens(script).expect("lexes"),
        [
            Token::Identifier("require".to_owned()),
            Token::Punctuation('['),
            Token::String("a".to_owned()),
            Token::Punctuation(','),
            Token::String("b\"c".to_owned()),
            Token::Punctuation(']'),
            Token::Punctuation(';'),
            Token::Identifier("vacation".to_owned()),
            Token::Tag("days".to_owned()),
            Token::Number(7),
            Token::Tag("subject".to_owned()),
            Token::String("x".to_owned()),
            Token::String(".one\r\ntwo\r\n".to_owned()),
            Token::Punctuation(';'),
        ]
    );
    // Unterminated strings, text and comments don't lex.
    for broken in ["\"open", "text:\r\nno end\r\n", "/* open", "vacation \u{1}"] {
        assert_eq!(tokens(broken), None, "{broken:?}");
    }
}
