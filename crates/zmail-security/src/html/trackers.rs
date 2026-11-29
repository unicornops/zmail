//! Which remote images look like trackers (#139): judged from the markup
//! alone, never by loading anything.

/// The address an `<img>` start tag would load, normalised as the URL
/// policy records remote resources, when the image looks like a tracker.
pub(crate) fn tracker_address(_attributes: &[(&str, &str)]) -> Option<String> {
    None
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
            "{}width:1px;height:1px",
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
