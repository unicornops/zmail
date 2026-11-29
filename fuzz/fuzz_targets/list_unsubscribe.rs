#![no_main]
//! Fuzzes reading `List-Unsubscribe` and `List-Unsubscribe-Post` and
//! deciding what to offer (`zmail_security::unsubscribe`, #138): values
//! the sender writes, read for an unsubscribe request that Zmail may send
//! to an address from them.
//!
//! Byte 0 picks whether the post field asks for one-click requests and
//! whether the user's mail server confirmed the sender; the rest is the
//! `List-Unsubscribe` value. Besides the sanitizer, it checks that:
//! * the parser keeps within its limits and hands back addresses with no
//!   white space, control or non-ASCII character in them;
//! * a one-click request is offered only for an `https:` address with no
//!   credentials, a one-click post field and a confirmed sender;
//! * an email goes to one address, never with a Cc or Bcc;
//! * a value is kept only when the message has exactly one.

use libfuzzer_sys::fuzz_target;
use std::hint::black_box;
use zmail_core::threading::{MAX_LIST_HEADER_LEN, MessageHeaders, single_list_header};
use zmail_security::unsubscribe::{
    MAX_URI_LEN, MAX_URIS, UnsubscribeMethod, is_one_click, parse_list_unsubscribe,
    unsubscribe_offer,
};

const SENDER: &str = "Example News <news@news.example.com>";
const CONFIRMED: &str = "mx.example.net; dmarc=pass header.from=news.example.com";

fuzz_target!(|data: &[u8]| {
    let Some((&control, rest)) = data.split_first() else {
        return;
    };
    let value = String::from_utf8_lossy(rest);

    if let Ok(uris) = parse_list_unsubscribe(&value) {
        assert!(uris.len() <= MAX_URIS);
        for uri in &uris {
            assert!(!uri.is_empty() && uri.len() <= MAX_URI_LEN);
            assert!(
                uri.bytes()
                    .all(|byte| byte.is_ascii_graphic() && byte != b'<' && byte != b'>')
            );
        }
    }

    let post = (control & 1 != 0).then(|| "List-Unsubscribe=One-Click".to_owned());
    let confirmed = control & 2 != 0;
    let headers = MessageHeaders {
        captured: true,
        list_unsubscribe: Some(value.clone().into_owned()),
        list_unsubscribe_post: post.clone(),
        authentication_results: confirmed.then(|| CONFIRMED.to_owned()),
        ..MessageHeaders::default()
    };
    if let Some(offer) = unsubscribe_offer(SENDER, &headers) {
        assert!(parse_list_unsubscribe(&value).is_ok());
        assert_eq!(offer.list, "news.example.com");
        assert_eq!(offer.sender_confirmed, confirmed);
        match &offer.method {
            UnsubscribeMethod::OneClick { url } => {
                assert_eq!(url.scheme(), "https");
                assert!(url.username().is_empty() && url.password().is_none());
                assert!(url.host_str().is_some_and(|host| !host.is_empty()));
                assert!(is_one_click(post.as_deref()) && confirmed);
            }
            UnsubscribeMethod::Email { address, draft } => {
                assert_eq!(draft.to, std::slice::from_ref(address));
                assert!(draft.cc.is_empty() && draft.bcc.is_empty());
                assert!(address.contains('@') && !address.chars().any(char::is_control));
            }
            UnsubscribeMethod::WebPage { url, .. } => {
                assert_eq!(url.scheme(), "https");
                assert!(url.username().is_empty() && url.password().is_none());
            }
        }
        black_box((
            offer.title(),
            offer.explanation(),
            offer.caution(),
            offer.target(),
        ));
    }

    // Split on a line break: one field is kept, two are not.
    let fields: Vec<&str> = value.split('\n').collect();
    let kept = single_list_header(fields.iter().copied());
    if fields.len() > 1 {
        assert_eq!(kept, None);
    } else if let Some(kept) = kept {
        assert!(kept.len() <= MAX_LIST_HEADER_LEN);
        assert_eq!(kept, value.trim());
    }
});
