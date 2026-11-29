use std::net::IpAddr;

use zmail_core::threading::MessageHeaders;

use super::*;

const CONFIRMED: &str =
    "mx.work.example; dkim=pass header.d=news.example.com; dmarc=pass header.from=news.example.com";
const FAILED: &str = "mx.work.example; dmarc=fail header.from=news.example.com";
const SENDER: &str = "Example News <news@news.example.com>";

fn headers(
    list_unsubscribe: Option<&str>,
    post: Option<&str>,
    authentication_results: Option<&str>,
) -> MessageHeaders {
    MessageHeaders {
        captured: true,
        list_unsubscribe: list_unsubscribe.map(str::to_owned),
        list_unsubscribe_post: post.map(str::to_owned),
        authentication_results: authentication_results.map(str::to_owned),
        ..MessageHeaders::default()
    }
}

fn offer(
    list_unsubscribe: Option<&str>,
    post: Option<&str>,
    authentication_results: Option<&str>,
) -> Option<Unsubscribe> {
    unsubscribe_offer(
        SENDER,
        &headers(list_unsubscribe, post, authentication_results),
    )
}

// ---- Reading List-Unsubscribe ----------------------------------------------

#[test]
fn reads_the_addresses_in_angle_brackets() {
    assert_eq!(
        parse_list_unsubscribe(
            "<mailto:leave@lists.example?subject=unsubscribe>, <https://lists.example/u/abc?x=1>"
        ),
        Ok(vec![
            "mailto:leave@lists.example?subject=unsubscribe".to_owned(),
            "https://lists.example/u/abc?x=1".to_owned(),
        ])
    );
    // One address, no comma.
    assert_eq!(
        parse_list_unsubscribe("<https://lists.example/u>"),
        Ok(vec!["https://lists.example/u".to_owned()])
    );
}

#[test]
fn folding_comments_and_white_space_are_read_past() {
    assert_eq!(
        parse_list_unsubscribe(
            " (Use this to leave)\r\n <https://lists.example/\r\n u/abc>,\t(or (nested) mail)\r\n\t<mailto:leave@lists.example> "
        ),
        Ok(vec![
            "https://lists.example/u/abc".to_owned(),
            "mailto:leave@lists.example".to_owned(),
        ])
    );
    // A comment may hold an escaped parenthesis and angle brackets.
    assert_eq!(
        parse_list_unsubscribe(r"(a \) b <https://evil.example/>) <https://lists.example/u>"),
        Ok(vec!["https://lists.example/u".to_owned()])
    );
    // Empty brackets and stray commas are skipped.
    assert_eq!(
        parse_list_unsubscribe(",<>, ,<https://lists.example/u>,"),
        Ok(vec!["https://lists.example/u".to_owned()])
    );
    assert_eq!(parse_list_unsubscribe("  "), Ok(Vec::new()));
}

#[test]
fn a_value_that_cannot_be_read_whole_is_refused() {
    for (value, error) in [
        ("https://lists.example/u", ListUnsubscribeError::Unbracketed),
        (
            "<https://lists.example/u> NO",
            ListUnsubscribeError::Unbracketed,
        ),
        (
            "<https://lists.example/u> <https://lists.example/v",
            ListUnsubscribeError::Unclosed,
        ),
        ("<https://lists.example/<u>", ListUnsubscribeError::Unclosed),
        (
            "(comment <https://lists.example/u>",
            ListUnsubscribeError::Unclosed,
        ),
        (
            "<https://lists.example/u\u{0}x>",
            ListUnsubscribeError::BadCharacter,
        ),
        (
            "<https://lists.example/u\u{7f}>",
            ListUnsubscribeError::BadCharacter,
        ),
        (
            "<https://lists.example/\u{202e}u>",
            ListUnsubscribeError::BadCharacter,
        ),
        (
            "<https://lists.éxample/u>",
            ListUnsubscribeError::BadCharacter,
        ),
        (
            "<mailto:leave@lists.example\u{1b}[2J>",
            ListUnsubscribeError::BadCharacter,
        ),
        (
            "<a>,<b>,<c>,<d>,<e>,<f>,<g>,<h>,<i>",
            ListUnsubscribeError::TooMany,
        ),
    ] {
        assert_eq!(parse_list_unsubscribe(value), Err(error), "{value:?}");
    }
    let long = format!("<https://lists.example/{}>", "a".repeat(MAX_URI_LEN));
    assert_eq!(
        parse_list_unsubscribe(&long),
        Err(ListUnsubscribeError::TooLong)
    );
    let longest = format!("https://lists.example/{}", "a".repeat(MAX_URI_LEN - 22));
    assert_eq!(longest.len(), MAX_URI_LEN);
    assert_eq!(
        parse_list_unsubscribe(&format!("<{longest}>")),
        Ok(vec![longest.clone()])
    );
    let eight = "<a>,".repeat(MAX_URIS);
    assert_eq!(
        parse_list_unsubscribe(&eight).map(|uris| uris.len()),
        Ok(MAX_URIS)
    );
}

#[test]
fn one_click_needs_the_exact_value() {
    assert!(is_one_click(Some("List-Unsubscribe=One-Click")));
    assert!(is_one_click(Some(" List-Unsubscribe=One-Click\r\n")));
    for value in [
        None,
        Some(""),
        Some("List-Unsubscribe=One-Click&evil=1"),
        Some("list-unsubscribe=one-click"),
        Some("List-Unsubscribe = One-Click"),
        Some("List-Unsubscribe=One-Click, List-Unsubscribe=One-Click"),
    ] {
        assert!(!is_one_click(value), "{value:?}");
    }
}

#[test]
fn only_https_addresses_without_credentials_take_a_request() {
    assert_eq!(
        one_click_url("https://lists.example/u/abc?x=1#frag").map(String::from),
        Some("https://lists.example/u/abc?x=1".to_owned())
    );
    assert_eq!(
        one_click_url("HTTPS://Lists.Example:8443/u").map(String::from),
        Some("https://lists.example:8443/u".to_owned())
    );
    for uri in [
        "http://lists.example/u",
        "https://user:pass@lists.example/u",
        "https://user@lists.example/u",
        "mailto:leave@lists.example",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "https://",
        "not a url",
    ] {
        assert_eq!(one_click_url(uri), None, "{uri}");
    }
}

// ---- What is offered -------------------------------------------------------

#[test]
fn one_click_needs_the_post_field_an_https_address_and_a_confirmed_sender() {
    let both = "<mailto:leave@news.example.com?subject=unsubscribe>, <https://lists.example/u/abc>";
    let unsubscribe = offer(
        Some(both),
        Some("List-Unsubscribe=One-Click"),
        Some(CONFIRMED),
    )
    .expect("an offer");
    assert_eq!(unsubscribe.list, "news.example.com");
    assert!(unsubscribe.sender_confirmed);
    assert_eq!(
        unsubscribe.method,
        UnsubscribeMethod::OneClick {
            url: url::Url::parse("https://lists.example/u/abc").expect("a URL"),
        }
    );

    // Without the post field, without a confirmed sender, or with a
    // failed one, the list's email address is used instead.
    for (post, results) in [
        (None, Some(CONFIRMED)),
        (Some("List-Unsubscribe=One-Click"), None),
        (Some("List-Unsubscribe=One-Click"), Some(FAILED)),
    ] {
        let unsubscribe = offer(Some(both), post, results).expect("an offer");
        assert!(
            matches!(
                &unsubscribe.method,
                UnsubscribeMethod::Email { address, draft }
                    if address == "leave@news.example.com"
                        && draft.to == ["leave@news.example.com"]
                        && draft.subject == "unsubscribe"
            ),
            "{post:?} {results:?}: {unsubscribe:?}"
        );
    }
}

#[test]
fn a_web_page_alone_is_shown_and_says_why() {
    let web = Some("<https://lists.example/u/abc>");
    let page = |post, results| offer(web, post, results).expect("an offer").method;
    assert_eq!(
        page(None, Some(CONFIRMED)),
        UnsubscribeMethod::WebPage {
            url: url::Url::parse("https://lists.example/u/abc").expect("a URL"),
            why: NoOneClick::NotOffered,
        }
    );
    assert_eq!(
        page(Some("List-Unsubscribe=One-Click"), None),
        UnsubscribeMethod::WebPage {
            url: url::Url::parse("https://lists.example/u/abc").expect("a URL"),
            why: NoOneClick::SenderNotConfirmed,
        }
    );
}

#[test]
fn the_email_keeps_only_one_to_address_with_its_subject_and_body() {
    let unsubscribe = offer(
        Some("<mailto:leave@news.example.com,other@victim.example?cc=boss@victim.example&bcc=x@y.example&subject=Leave%20me&body=Please%0Aremove&attach=/etc/passwd>"),
        None,
        Some(CONFIRMED),
    )
    .expect("an offer");
    let UnsubscribeMethod::Email { address, draft } = unsubscribe.method else {
        panic!("an email: {unsubscribe:?}");
    };
    assert_eq!(address, "leave@news.example.com");
    assert_eq!(draft.to, ["leave@news.example.com"]);
    assert!(draft.cc.is_empty() && draft.bcc.is_empty());
    assert_eq!(draft.subject, "Leave me");
    assert_eq!(draft.body, "Please\nremove");
}

#[test]
fn nothing_is_offered_without_a_usable_address() {
    for value in [
        None,
        Some(""),
        Some("<http://lists.example/u>"),
        Some("<https://user:pass@lists.example/u>"),
        Some("<ftp://lists.example/u>"),
        Some("<mailto:>"),
        Some("<mailto:not-an-address>"),
        Some("<mailto:leave%0D%0ABcc:x@y.example@lists.example>"),
        // Unreadable whole, even with a good address in it.
        Some("<https://lists.example/u> junk"),
    ] {
        assert_eq!(
            offer(value, Some("List-Unsubscribe=One-Click"), Some(CONFIRMED)),
            None,
            "{value:?}"
        );
    }
    // A sender without a domain names no list.
    assert_eq!(
        unsubscribe_offer(
            "Example News",
            &headers(Some("<https://lists.example/u>"), None, None)
        ),
        None
    );
}

#[test]
fn the_first_usable_address_of_each_kind_is_used() {
    let unsubscribe = offer(
        Some("<http://plain.example/u>, <https://first.example/u>, <https://second.example/u>"),
        Some("List-Unsubscribe=One-Click"),
        Some(CONFIRMED),
    )
    .expect("an offer");
    assert_eq!(
        unsubscribe.method,
        UnsubscribeMethod::OneClick {
            url: url::Url::parse("https://first.example/u").expect("a URL"),
        }
    );
}

// ---- The words ---------------------------------------------------------------

#[test]
fn the_confirmation_names_the_list_and_how_the_request_goes() {
    let one_click = offer(
        Some("<https://lists.example/u/abc>"),
        Some("List-Unsubscribe=One-Click"),
        Some(CONFIRMED),
    )
    .expect("an offer");
    assert_eq!(one_click.title(), "Unsubscribe from news.example.com?");
    assert_eq!(
        one_click.explanation(),
        "Zmail will send an unsubscribe request to lists.example as a web request. Nothing \
         opens in your browser."
    );
    assert_eq!(one_click.confirm_label(), Some("Unsubscribe"));
    assert_eq!(one_click.caution(), None);
    assert_eq!(one_click.target(), "https://lists.example/u/abc");

    let email = offer(Some("<mailto:leave@news.example.com>"), None, None).expect("an offer");
    assert_eq!(
        email.explanation(),
        "Zmail will open a new email to leave@news.example.com for you to send. Nothing is sent \
         until you send it."
    );
    assert_eq!(email.confirm_label(), Some("Write Email"));
    assert_eq!(
        email.caution().as_deref(),
        Some(
            "Zmail can't confirm this message is from news.example.com. If you never signed up \
             for it, unsubscribing tells the sender your address works; deleting it may be safer."
        )
    );

    let page = offer(
        Some("<https://lists.example/u/abc>"),
        Some("List-Unsubscribe=One-Click"),
        None,
    )
    .expect("an offer");
    assert_eq!(page.confirm_label(), None);
    assert!(
        page.explanation()
            .starts_with("Zmail can't confirm this message is from news.example.com, so it won't")
    );
    assert!(page.explanation().contains("Zmail doesn't open it"));
}

#[test]
fn each_outcome_says_what_happened() {
    let host = || "lists.example".to_owned();
    assert!(OneClickOutcome::Accepted { host: host() }.succeeded());
    for outcome in [
        OneClickOutcome::Refused {
            host: host(),
            status: 500,
        },
        OneClickOutcome::Redirected {
            host: host(),
            status: 302,
        },
        OneClickOutcome::LocalAddress { host: host() },
        OneClickOutcome::NotAllowed,
        OneClickOutcome::NotFound { host: host() },
        OneClickOutcome::NoConnection { host: host() },
        OneClickOutcome::TimedOut { host: host() },
    ] {
        assert!(!outcome.succeeded(), "{outcome:?}");
        assert!(!outcome.message().is_empty());
    }
    assert_eq!(
        OneClickOutcome::Redirected {
            host: host(),
            status: 302
        }
        .message(),
        "lists.example answered with a redirect (HTTP 302), which Zmail doesn't follow. You may \
         still be subscribed."
    );
}

// ---- Where a request may go ----------------------------------------------------

#[test]
fn only_public_addresses_take_a_request() {
    let public = [
        "93.184.215.14",
        "1.1.1.1",
        "8.8.8.8",
        "2606:4700:4700::1111",
        "2a00:1450:4009:81f::200e",
        // A NAT64 or 6to4 address of a public IPv4 address.
        "64:ff9b::5db8:d70e",
        "2002:5db8:d70e::1",
        "::ffff:93.184.215.14",
    ];
    for address in public {
        let ip: IpAddr = address.parse().expect("an address");
        assert!(is_public_address(ip), "{address}");
    }
    let refused = [
        "127.0.0.1",
        "127.255.0.9",
        "0.0.0.0",
        "0.1.2.3",
        "10.0.0.1",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "100.127.255.254",
        "192.0.0.8",
        "192.0.2.1",
        "198.18.0.1",
        "198.19.255.255",
        "198.51.100.7",
        "203.0.113.9",
        "224.0.0.1",
        "239.255.255.250",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "fec0::1",
        "ff02::1",
        "2001:db8::1",
        "100::1",
        // Teredo.
        "2001::1",
        // IPv4 inside IPv6: mapped, compatible, NAT64, 6to4.
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::127.0.0.1",
        "64:ff9b::a00:1",
        "2002:c0a8:101::1",
    ];
    for address in refused {
        let ip: IpAddr = address.parse().expect("an address");
        assert!(!is_public_address(ip), "{address}");
    }
}
