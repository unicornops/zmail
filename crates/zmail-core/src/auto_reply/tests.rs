use super::{AutoReply, AutoReplyChange, AutoReplyPhase};
use crate::time::{Date, Stamp, TimeZone, parse_timestamp};

fn at(rfc3339: &str) -> Stamp {
    parse_timestamp(rfc3339).expect("a test timestamp")
}

fn away() -> AutoReply {
    AutoReply {
        enabled: true,
        from_date: Some("2026-12-20T00:00:00Z".to_owned()),
        to_date: Some("2027-01-05T00:00:00Z".to_owned()),
        subject: Some("Away until January".to_owned()),
        text_body: Some("I'm away until 5 January.".to_owned()),
        html_body: None,
    }
}

#[test]
fn the_phase_follows_the_switch_and_the_dates() {
    let reply = away();
    assert_eq!(
        reply.phase_at(at("2026-12-01T09:00:00Z")),
        AutoReplyPhase::Scheduled
    );
    assert_eq!(
        reply.phase_at(at("2026-12-20T00:00:00Z")),
        AutoReplyPhase::On,
        "the first moment counts"
    );
    assert_eq!(
        reply.phase_at(at("2027-01-04T23:59:59Z")),
        AutoReplyPhase::On
    );
    assert_eq!(
        reply.phase_at(at("2027-01-05T00:00:00Z")),
        AutoReplyPhase::Ended,
        "the end is not included (RFC 8621 section 8)"
    );

    let off = AutoReply {
        enabled: false,
        ..away()
    };
    assert_eq!(
        off.phase_at(at("2026-12-24T12:00:00Z")),
        AutoReplyPhase::Off
    );

    let open_ended = AutoReply {
        from_date: None,
        to_date: None,
        ..away()
    };
    assert_eq!(
        open_ended.phase_at(at("1999-01-01T00:00:00Z")),
        AutoReplyPhase::On
    );

    // A date Zmail can't read doesn't limit anything.
    let unreadable = AutoReply {
        from_date: Some("next Tuesday".to_owned()),
        ..away()
    };
    assert_eq!(
        unreadable.phase_at(at("2026-12-01T09:00:00Z")),
        AutoReplyPhase::On
    );
    assert!(AutoReplyPhase::On.is_on());
    assert!(!AutoReplyPhase::Scheduled.is_on());
    assert!(AutoReplyPhase::Scheduled.is_pending());
    assert!(!AutoReplyPhase::Ended.is_pending());
}

#[test]
fn a_change_sets_only_what_it_names() {
    let change = AutoReplyChange::default();
    assert!(change.is_empty());
    assert_eq!(change.applied_to(&away()), away());

    let change = AutoReplyChange {
        enabled: Some(false),
        to_date: Some(None),
        text_body: Some(Some("Back soon.".to_owned())),
        html_body: Some(None),
        ..AutoReplyChange::default()
    };
    assert!(!change.is_empty());
    assert_eq!(
        change.applied_to(&away()),
        AutoReply {
            enabled: false,
            to_date: None,
            text_body: Some("Back soon.".to_owned()),
            ..away()
        }
    );
}

#[test]
fn days_are_found_in_a_zone_and_labelled_briefly() {
    let stamp = at("2026-12-31T23:30:00Z");
    assert_eq!(stamp.date_in(&TimeZone::UTC).to_string(), "2026-12-31");
    let tokyo = TimeZone::fixed(jiff::tz::Offset::from_seconds(9 * 3600).expect("an offset"));
    assert_eq!(stamp.date_in(&tokyo).to_string(), "2027-01-01");

    let day = Date::new(2026, 12, 31).expect("a day");
    assert_eq!(
        day.next_day().map(|day| day.to_string()).as_deref(),
        Some("2027-01-01")
    );
    assert_eq!(
        Date::new(2028, 2, 28)
            .and_then(Date::next_day)
            .map(|day| day.to_string())
            .as_deref(),
        Some("2028-02-29")
    );
    let today = Date::new(2026, 11, 29).expect("a day");
    assert_eq!(day.label(today), "31 Dec");
    assert_eq!(
        Date::new(2027, 1, 5).expect("a day").label(today),
        "5 Jan 2027"
    );
}
