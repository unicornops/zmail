//! The Send Later presets and the typed-time reader.

use super::*;
use crate::snooze::{CustomTimeError, parse_custom_time};
use crate::time::{HourCycle, TimeZone, clock_at, format_wake_time};

fn at(rfc3339: &str) -> ZonedDateTime {
    clock_at(rfc3339).expect("valid test time")
}

fn send(preset: SendLaterPreset, now: &str) -> Option<String> {
    let now = at(now);
    preset
        .send_time(&now)
        .map(|send| format_wake_time(send, &now, HourCycle::H24))
}

#[test]
fn the_presets_are_tomorrow_morning_and_afternoon_and_monday_morning() {
    // Wednesday 2 December 2026.
    let wednesday = "2026-12-02T21:30:00+00:00";
    assert_eq!(
        send(SendLaterPreset::TomorrowMorning, wednesday).as_deref(),
        Some("Tomorrow, 08:00")
    );
    assert_eq!(
        send(SendLaterPreset::TomorrowAfternoon, wednesday).as_deref(),
        Some("Tomorrow, 13:00")
    );
    assert_eq!(
        send(SendLaterPreset::MondayMorning, wednesday).as_deref(),
        Some("Mon, 08:00")
    );
    let monday = "2026-12-07T07:00:00+00:00";
    assert_eq!(
        send(SendLaterPreset::MondayMorning, monday).as_deref(),
        Some("Mon 14 Dec, 08:00"),
        "Monday morning from a Monday is the Monday after"
    );
}

#[test]
fn a_preset_that_comes_to_an_earlier_ones_time_is_left_out() {
    let sunday = at("2026-12-06T10:00:00+00:00");
    let offered: Vec<SendLaterPreset> = presets(&sunday)
        .into_iter()
        .map(|(preset, _)| preset)
        .collect();
    assert_eq!(
        offered,
        [
            SendLaterPreset::TomorrowMorning,
            SendLaterPreset::TomorrowAfternoon
        ],
        "on a Sunday Monday morning is tomorrow morning"
    );
    let wednesday = at("2026-12-02T10:00:00+00:00");
    assert_eq!(presets(&wednesday).len(), 3);
}

#[test]
fn presets_use_the_users_time_zone() {
    // 23:30 UTC on Wednesday is 08:30 on Thursday in Tokyo, where
    // tomorrow morning is Friday 08:00 local time.
    let now =
        at("2026-12-02T23:30:00+00:00").with_time_zone(TimeZone::get("Asia/Tokyo").unwrap_or_else(
            |_| TimeZone::fixed(jiff::tz::Offset::from_seconds(9 * 3_600).expect("offset")),
        ));
    let morning = SendLaterPreset::TomorrowMorning
        .send_time(&now)
        .expect("a time");
    assert_eq!(morning.format_utc(), "2026-12-03T23:00:00Z");
}

#[test]
fn a_typed_time_is_read_in_local_time_and_must_be_ahead() {
    let now = at("2026-12-02T10:00:00+01:00");
    assert_eq!(
        parse_custom_time("2026-12-05 09:30", &now).map(Stamp::format_utc),
        Ok("2026-12-05T08:30:00Z".to_owned())
    );
    assert_eq!(
        parse_custom_time(" 2026-12-05T09:30 ", &now).map(Stamp::format_utc),
        Ok("2026-12-05T08:30:00Z".to_owned())
    );
    assert_eq!(
        parse_custom_time("2026-12-05", &now).map(Stamp::format_utc),
        Ok("2026-12-05T07:00:00Z".to_owned()),
        "a date alone is 08:00 that day"
    );
    assert_eq!(
        parse_custom_time("2026-12-02 09:59", &now),
        Err(CustomTimeError::InThePast)
    );
    assert_eq!(
        parse_custom_time("2026-12-02 10:00", &now),
        Err(CustomTimeError::InThePast),
        "now is not later"
    );
    for unreadable in ["", "tomorrow", "2026-12-05 9", "2026-12-05 24:00", "5/12"] {
        assert_eq!(
            parse_custom_time(unreadable, &now),
            Err(CustomTimeError::Unreadable),
            "{unreadable:?}"
        );
    }
}

#[test]
fn the_wording_is_plain() {
    for text in [
        RUNNING_NOTE,
        CustomTimeError::Unreadable.message(),
        CustomTimeError::Skipped.message(),
        CustomTimeError::InThePast.message(),
    ]
    .into_iter()
    .chain(SendLaterPreset::ALL.map(SendLaterPreset::label))
    {
        assert!(!text.contains('\u{2014}'), "no em dashes: {text}");
        assert!(!text.contains("zmail"), "the product is Zmail: {text}");
    }
}
