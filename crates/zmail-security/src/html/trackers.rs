//! Which remote images look like trackers (#139).
//!
//! A tracker (a "tracking pixel" or "web beacon") is a remote image whose
//! only job is to be fetched: the address carries who the message went
//! to, so loading it tells the sender the message was opened, when, and
//! from which network. Remote content is blocked by default, so a tracker
//! in an unopened message reveals nothing; the reader's remote-content
//! notice says how many images look like trackers so the choice to load
//! remote content is an informed one.
//!
//! The judgement is made from the markup alone, while the sanitiser's
//! pre-pass reads each `<img>` start tag: nothing is loaded, resolved or
//! looked up. An image with a remote (`http:` or `https:`) address looks
//! like a tracker when any of these holds:
//!
//! 1. **It is tiny.** At least one side is given and every given side is
//!    at most 2 pixels, or a side is 0. A side comes from the inline
//!    style's last `width` or `height` declaration when there is one
//!    (pixels, or a plain number as mail clients in quirks mode read it;
//!    any other unit means "not tiny"), otherwise from the `width` or
//!    `height` attribute as HTML parses it (a percentage is not tiny, an
//!    unreadable value is not given). A 600 by 1 divider line or a 1 by 40
//!    spacer column is drawn and common in newsletters, so it does not
//!    count; a 1 by 1 spacer GIF does, as loading it says the same as a
//!    tracker would.
//! 2. **It is hidden** by its own markup: the inline style's last
//!    `display` is `none` or its last `visibility` is `hidden`, or it has
//!    the `hidden` attribute. Hiding by a parent element or a stylesheet
//!    is not followed.
//! 3. **Its address is a well-known open-tracking address** in
//!    [`KNOWN_OPEN_TRACKERS`]: a short list of email services' documented
//!    or widely recognised open-tracking endpoints, each a host (and its
//!    subdomains) with the exact path or path prefix the service uses for
//!    opens, so the same services' ordinary images and click links never
//!    match.
//!
//! False positives are kept low on purpose: an image that only looks
//! unusual (an odd size, an analytics-looking query string, a sender's
//! own image host) is not counted. The count is advice in a notice, not a
//! security boundary; it never changes what loads.
//!
//! Each address counts once, and only addresses the sanitiser records as
//! remote resources of the message: an image it drops (inside
//! `<noscript>` or `<template>`, say) is not counted, and mail too complex
//! to sanitise has none. The work is one pass over each tag's attributes,
//! in time linear in the markup the pre-pass already reads under the
//! sanitiser's caps.

use url::Url;

use super::policy::remote_address;

/// The largest side, in pixels, of an image that looks like a tracker.
const MAX_TRACKER_SIDE: f64 = 2.0;

/// Well-known open-tracking addresses: (host, path). The host matches
/// itself and its subdomains; an empty host matches any (for a service
/// that tracks on the sender's own branded domain). A path ending in `/`
/// is a prefix; any other must match exactly.
const KNOWN_OPEN_TRACKERS: &[(&str, &str)] = &[
    // Mailchimp: https://<account>.<dc>.list-manage.com/track/open.php?u=…
    ("list-manage.com", "/track/open.php"),
    // Twilio SendGrid, on sendgrid.net and on senders' branded link
    // domains: https://u<id>.ct.sendgrid.net/wf/open?upn=…
    ("", "/wf/open"),
    // Salesforce Marketing Cloud (ExactTarget): https://cl.exct.net/open.aspx?…
    ("exct.net", "/open.aspx"),
    // Constant Contact: https://r20.rs6.net/on.jsp?…
    ("rs6.net", "/on.jsp"),
    // Amazon SES open tracking: https://<id>.r.<region>.awstrack.me/I0/…
    ("awstrack.me", "/I0/"),
    // Mailtrack, a Gmail extension: https://mailtrack.io/trace/mail/…
    ("mailtrack.io", "/trace/mail/"),
    // Streak, a Gmail extension, whose tracking host serves nothing else.
    ("mailfoogae.appspot.com", "/"),
    // Yesware, whose tracking host serves nothing else.
    ("t.yesware.com", "/"),
];

/// The address an `<img>` start tag would load, normalised as the URL
/// policy records remote resources, when the image looks like a tracker
/// (see the module documentation). `attributes` are the tag's (name,
/// value) pairs as the tokenizer gives them; the first of a name counts.
pub(crate) fn tracker_address(attributes: &[(&str, &str)]) -> Option<String> {
    let attribute = |name: &str| {
        attributes
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
            .map(|(_, value)| *value)
    };
    let url = remote_address(attribute("src")?)?;
    let style = attribute("style")
        .map(InlineStyle::read)
        .unwrap_or_default();
    let width = style
        .width
        .or_else(|| attribute("width").and_then(attribute_side));
    let height = style
        .height
        .or_else(|| attribute("height").and_then(attribute_side));
    let tracker = attribute("hidden").is_some()
        || style.display_none
        || style.visibility_hidden
        || is_tiny(width, height)
        || is_known_open_tracker(&url);
    tracker.then(|| url.to_string())
}

/// One side of an image.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Side {
    Pixels(f64),
    /// A percentage, another unit or something else that is not a plain
    /// pixel size.
    Other,
}

/// What an inline style says about an image's size and visibility: the
/// last declaration of each property.
#[derive(Debug, Default)]
struct InlineStyle {
    width: Option<Side>,
    height: Option<Side>,
    display_none: bool,
    visibility_hidden: bool,
}

impl InlineStyle {
    /// Reads `style`'s declarations in one pass, without allocating.
    fn read(style: &str) -> Self {
        let mut found = Self::default();
        for declaration in style.split(';') {
            let Some((name, value)) = declaration.split_once(':') else {
                continue;
            };
            let name = name.trim();
            let value = value.trim();
            let value = strip_suffix_ignore_case(value, "!important").map_or(value, str::trim_end);
            if name.eq_ignore_ascii_case("width") {
                found.width = Some(css_side(value));
            } else if name.eq_ignore_ascii_case("height") {
                found.height = Some(css_side(value));
            } else if name.eq_ignore_ascii_case("display") {
                found.display_none = value.eq_ignore_ascii_case("none");
            } else if name.eq_ignore_ascii_case("visibility") {
                found.visibility_hidden = value.eq_ignore_ascii_case("hidden");
            }
        }
        found
    }
}

/// Whether sides `width` and `height` (`None` when not given) make an
/// image tiny: a side of 0, or at least one given and every given one at
/// most [`MAX_TRACKER_SIDE`] pixels.
fn is_tiny(width: Option<Side>, height: Option<Side>) -> bool {
    let sides = [width, height];
    if sides.contains(&Some(Side::Pixels(0.0))) {
        return true;
    }
    let mut given = sides.into_iter().flatten().peekable();
    given.peek().is_some()
        && given.all(|side| matches!(side, Side::Pixels(pixels) if pixels <= MAX_TRACKER_SIDE))
}

/// A `width` or `height` attribute as HTML's rules for dimension values
/// read it: leading digits (and a fraction), then `%` for a percentage;
/// anything after the number is ignored. `None` when there is no number.
fn attribute_side(value: &str) -> Option<Side> {
    let value = value.trim_start_matches(|ch: char| ch.is_ascii_whitespace());
    let number = leading_number(value)?;
    Some(if value[number.len()..].starts_with('%') {
        Side::Other
    } else {
        number.parse().map_or(Side::Other, Side::Pixels)
    })
}

/// A CSS `width` or `height` value: pixels, `0`, or a plain number (read
/// as pixels, as quirks mode does); anything else is [`Side::Other`].
fn css_side(value: &str) -> Side {
    let number = strip_suffix_ignore_case(value, "px").unwrap_or(value);
    if leading_number(number).is_some_and(|leading| leading.len() == number.len()) {
        number.parse().map_or(Side::Other, Side::Pixels)
    } else {
        Side::Other
    }
}

/// The ASCII digits at the start of `value`, with a fraction after them.
fn leading_number(value: &str) -> Option<&str> {
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let rest = &value.as_bytes()[digits..];
    let fraction = match rest.split_first() {
        Some((b'.', after)) => {
            let more = after
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if more == 0 { 0 } else { 1 + more }
        }
        _ => 0,
    };
    Some(&value[..digits + fraction])
}

fn strip_suffix_ignore_case<'a>(value: &'a str, suffix: &str) -> Option<&'a str> {
    let start = value.len().checked_sub(suffix.len())?;
    value
        .get(start..)
        .filter(|end| end.eq_ignore_ascii_case(suffix))
        .map(|_| &value[..start])
}

/// Whether `url` is one of [`KNOWN_OPEN_TRACKERS`].
fn is_known_open_tracker(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    let path = url.path();
    KNOWN_OPEN_TRACKERS.iter().any(|(known_host, known_path)| {
        let host_matches = known_host.is_empty()
            || host == *known_host
            || host
                .strip_suffix(known_host)
                .is_some_and(|rest| rest.ends_with('.'));
        let path_matches = if known_path.ends_with('/') {
            path.starts_with(known_path)
        } else {
            path == *known_path
        };
        host_matches && path_matches
    })
}

#[cfg(test)]
mod tests {
    use super::super::{SanitizeOptions, SanitizedDocument, sanitize_html};
    use super::tracker_address;

    fn sanitize(html: &str) -> SanitizedDocument {
        sanitize_html(html, &SanitizeOptions::default())
    }

    /// Whether `<img src=… {attributes}>` looks like a tracker.
    fn looks_like_tracker(src: &str, attributes: &[(&str, &str)]) -> bool {
        let mut all = vec![("src", src)];
        all.extend_from_slice(attributes);
        tracker_address(&all).is_some()
    }

    const PIXEL: &str = "https://news.example.com/p.gif";

    #[test]
    fn tiny_images_look_like_trackers() {
        for attributes in [
            &[("width", "1"), ("height", "1")][..],
            &[("width", "0"), ("height", "0")],
            &[("width", "2"), ("height", "2")],
            &[("width", " 1px "), ("height", "1PX")],
            &[("width", "1.5"), ("height", "1")],
            // One side given renders that side tiny.
            &[("width", "1")],
            &[("height", "0")],
            // Nothing is drawn with a side of 0, whatever the other.
            &[("width", "600"), ("height", "0")],
            &[("style", "width:1px;height:1px")],
            &[("style", "WIDTH: 1PX !important; height: 1px !important")],
            &[("style", "width:0;height:0")],
            &[("style", "max-width:600px;width:1px;height:1px;border:0")],
            // The style decides over the attributes, last declaration
            // first.
            &[
                ("width", "600"),
                ("height", "200"),
                ("style", "width:1px;height:1px"),
            ],
            &[("style", "width:300px;height:1px;width:1px")],
        ] {
            assert!(looks_like_tracker(PIXEL, attributes), "{attributes:?}");
        }
    }

    #[test]
    fn images_of_a_visible_size_do_not() {
        for attributes in [
            &[][..],
            &[("width", "600"), ("height", "200")],
            &[("width", "3"), ("height", "3")],
            &[("width", "120")],
            // A divider line or a spacer column is drawn, and is common.
            &[("width", "600"), ("height", "1")],
            &[("width", "1"), ("height", "40")],
            &[("width", "1%"), ("height", "1%")],
            &[("width", "x"), ("height", "y")],
            &[("width", ""), ("height", "")],
            &[("style", "width:1em;height:1em")],
            &[("style", "width:100%;height:auto")],
            // The style decides over the attributes.
            &[
                ("width", "1"),
                ("height", "1"),
                ("style", "width:600px;height:200px"),
            ],
            &[("style", "width:1px;height:1px;width:600px;height:200px")],
            &[
                ("alt", "1"),
                ("border", "0"),
                ("hspace", "1"),
                ("vspace", "1"),
            ],
        ] {
            assert!(!looks_like_tracker(PIXEL, attributes), "{attributes:?}");
        }
    }

    #[test]
    fn hidden_images_look_like_trackers() {
        for attributes in [
            &[("style", "display:none")][..],
            &[("style", "DISPLAY : NONE !important")],
            &[("style", "visibility:hidden")],
            &[("style", "display:block;visibility:hidden")],
            &[
                ("width", "600"),
                ("height", "200"),
                ("style", "display:none"),
            ],
            &[("hidden", "")],
        ] {
            assert!(looks_like_tracker(PIXEL, attributes), "{attributes:?}");
        }
        for attributes in [
            &[("style", "display:block")][..],
            &[("style", "display:none;display:inline")],
            &[("style", "visibility:visible")],
            &[("style", "visibility:hidden;visibility:visible")],
            &[("style", "font-family:none")],
            &[("style", "x-display:none")],
        ] {
            assert!(!looks_like_tracker(PIXEL, attributes), "{attributes:?}");
        }
    }

    #[test]
    fn well_known_open_tracking_addresses_look_like_trackers() {
        // Real images at a visible size: the address alone says.
        let size = &[("width", "600"), ("height", "200")][..];
        for src in [
            "https://example.us21.list-manage.com/track/open.php?u=1&id=2&e=3",
            "https://u123.ct.sendgrid.net/wf/open?upn=abc",
            "https://links.example.com/wf/open?upn=abc",
            "https://cl.exct.net/open.aspx?ffcb10-abc",
            "https://r20.rs6.net/on.jsp?a=1&o=2",
            "https://abc.r.eu-west-1.awstrack.me/I0/0102-abc/xyz=",
            "https://mailtrack.io/trace/mail/abc.png?u=1",
            "https://mailfoogae.appspot.com/t?sender=abc",
            "https://t.yesware.com/t/abc/def/spacer.gif",
            "HTTPS://Example.US21.List-Manage.COM/track/open.php?u=1",
        ] {
            assert!(looks_like_tracker(src, size), "{src}");
        }
        for src in [
            // The same services' ordinary images and links.
            "https://mcusercontent.com/abc/images/logo.png",
            "https://example.us21.list-manage.com/track/click?u=1",
            "https://u123.ct.sendgrid.net/ls/click?upn=abc",
            "https://abc.r.eu-west-1.awstrack.me/L0/https:%2F%2Fexample.com/1/x",
            "https://image.exct.net/lib/logo.png",
            "https://mailtrack.io/images/logo.png",
            // A host that only ends in a service's name.
            "https://notlist-manage.com/track/open.php",
            "https://example.com/track/open.php",
            "https://example.com/wf/opener.png",
            "https://example.com/news/wf/open",
            "https://example.com/i0/x.png",
        ] {
            assert!(!looks_like_tracker(src, size), "{src}");
        }
    }

    #[test]
    fn only_remote_images_count() {
        let tiny = &[("width", "1"), ("height", "1")][..];
        for src in [
            "cid:pixel@example.com",
            "data:image/gif;base64,R0lGODlhAQABAAAAACw=",
            "//news.example.com/p.gif",
            "/p.gif",
            "p.gif",
            "file:///C:/p.gif",
            "javascript:alert(1)",
            "",
        ] {
            assert!(!looks_like_tracker(src, tiny), "{src}");
        }
        assert!(!looks_like_tracker("", &[("style", "display:none")]));
        assert!(tracker_address(&[("width", "1"), ("height", "1")]).is_none());
        // A plain http pixel is remote too (it never loads, but it is what
        // the sender meant).
        assert!(looks_like_tracker("http://news.example.com/p.gif", tiny));
    }

    #[test]
    fn the_address_is_the_one_the_policy_records() {
        assert_eq!(
            tracker_address(&[
                ("src", " HTTPS://News.Example.COM/p.gif?u=1 "),
                ("width", "1"),
                ("height", "1"),
            ])
            .as_deref(),
            Some("https://news.example.com/p.gif?u=1")
        );
    }

    #[test]
    fn a_message_counts_each_tracker_address_once() {
        let document = sanitize(concat!(
            r#"<img src="https://news.example.com/logo.png" width="200" alt="News">"#,
            r#"<p>This week</p>"#,
            r#"<img src="https://news.example.com/open/42.gif" width="1" height="1">"#,
            r#"<img src="https://news.example.com/open/42.gif" width="1" height="1">"#,
            r#"<img src="https://t.example.net/p.gif" style="display:none">"#,
            r#"<img src="https://example.us21.list-manage.com/track/open.php?u=1">"#,
            r#"<div style="background:url(https://t.example.net/bg.gif)">x</div>"#,
            r#"<img src="cid:logo@example.com" width="1" height="1">"#,
        ));
        assert_eq!(document.remote.len(), 5);
        assert_eq!(document.tracker_count(), 3);
        let trackers: Vec<&str> = document
            .remote
            .iter()
            .filter(|resource| resource.tracker)
            .map(|resource| resource.url.as_str())
            .collect();
        assert_eq!(
            trackers,
            [
                "https://news.example.com/open/42.gif",
                "https://t.example.net/p.gif",
                "https://example.us21.list-manage.com/track/open.php?u=1",
            ]
        );
    }

    #[test]
    fn allowing_remote_content_still_loads_trackers() {
        // Whether trackers stay blocked after "Load remote content" is
        // Rob's decision; until then they load like any other image.
        let html = r#"<img src="https://news.example.com/open/42.gif" width="1" height="1">"#;
        let document = sanitize_html(
            html,
            &SanitizeOptions {
                allow_remote: true,
                ..SanitizeOptions::default()
            },
        );
        assert_eq!(document.tracker_count(), 1);
        assert!(document.remote[0].loads);
        assert_eq!(
            document.html.as_deref(),
            Some(r#"<img src="https://news.example.com/open/42.gif" width="1" height="1">"#)
        );
    }

    #[test]
    fn images_the_sanitiser_drops_are_not_counted() {
        let document = sanitize(concat!(
            r#"<noscript><img src="https://t.example.net/a.gif" width="1" height="1"></noscript>"#,
            r#"<template><img src="https://t.example.net/b.gif" width="1" height="1"></template>"#,
            r#"<script>document.write('<img src="https://t.example.net/c.gif" width=1 height=1>')</script>"#,
            r#"<!-- <img src="https://t.example.net/d.gif" width="1" height="1"> -->"#,
            r#"<p>Hello</p>"#,
        ));
        assert_eq!(document.tracker_count(), 0);
        assert!(document.remote.is_empty());
    }

    #[test]
    fn mail_too_complex_to_sanitise_counts_none() {
        let deep = format!(
            "{}<img src=\"https://t.example.net/p.gif\" width=\"1\" height=\"1\">{}",
            "<div>".repeat(2_000),
            "</div>".repeat(2_000)
        );
        assert_eq!(sanitize(&deep).tracker_count(), 0);
    }

    #[test]
    fn hostile_attributes_cost_little_and_never_panic() {
        let long_style = format!(
            "{};width:1px;height:1px",
            ";:;:!important;width:;height:".repeat(20_000)
        );
        let long_width = "9".repeat(100_000);
        for attributes in [
            vec![("style", long_style.as_str())],
            vec![("width", long_width.as_str()), ("height", "1")],
            vec![("width", "-1"), ("height", "-1")],
            vec![("width", "1e400"), ("height", "NaN")],
            vec![("width", "\u{0}1"), ("height", "１")],
            vec![("style", "width:\u{FFFD}px;height:1\u{301}px")],
            vec![("style", "display")],
            vec![("style", ":none")],
        ] {
            let _ = looks_like_tracker(PIXEL, &attributes);
        }
        assert!(looks_like_tracker(PIXEL, &[("style", long_style.as_str())]));
        // 50,000 pixels, each its own address.
        let many: String = (0..50_000)
            .map(|index| {
                format!("<img src=\"https://t.example.net/{index}.gif\" width=1 height=1>")
            })
            .collect();
        let started = std::time::Instant::now();
        let document = sanitize(&many);
        assert!(document.tracker_count() <= document.remote.len());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
    }
}
