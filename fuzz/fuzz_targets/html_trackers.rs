#![no_main]
//! Fuzzes the HTML sanitiser's tracker judgement (#139,
//! `zmail_security::html`, its `trackers` module): every `<img>` tag of a
//! hostile message is read for its size, visibility and address to count
//! the images that look like trackers in the reader's remote-content
//! notice.
//!
//! The input is the message's HTML. It is sanitised with remote content
//! blocked and allowed; besides the sanitizer, it checks that:
//! * no more trackers are counted than remote resources;
//! * which resources look like trackers does not depend on whether remote
//!   content may load;
//! * every tracker is a remote `http:` or `https:` address;
//! * mail too complex to sanitise counts none.

use libfuzzer_sys::fuzz_target;
use zmail_security::html::{SanitizeOptions, SanitizedDocument, sanitize_html};

fn trackers(document: &SanitizedDocument) -> Vec<(&str, bool)> {
    document
        .remote
        .iter()
        .map(|resource| (resource.url.as_str(), resource.tracker))
        .collect()
}

fuzz_target!(|data: &[u8]| {
    let html = String::from_utf8_lossy(data);
    let blocked = sanitize_html(&html, &SanitizeOptions::default());
    let allowed = sanitize_html(
        &html,
        &SanitizeOptions {
            allow_remote: true,
            ..SanitizeOptions::default()
        },
    );
    for document in [&blocked, &allowed] {
        assert!(document.tracker_count() <= document.remote.len());
        if document.too_complex.is_some() {
            assert_eq!(document.tracker_count(), 0);
        }
        for resource in document.remote.iter().filter(|resource| resource.tracker) {
            assert!(
                resource.url.starts_with("http://") || resource.url.starts_with("https://"),
                "{}",
                resource.url
            );
        }
    }
    assert_eq!(trackers(&blocked), trackers(&allowed));
});
