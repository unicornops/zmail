//! When a snoozed conversation comes back (#138).
//!
//! Snoozing hides a conversation in its account's Snoozed folder until a
//! time the user picks, then puts it back in the Inbox, unread. This
//! module is what both frontends offer for that time: the presets, each
//! worked out from the clock in the user's time zone, and a date and time
//! typed in. Where the conversation goes and how it comes back is the
//! store's and the sync service's (ADR 0011).

use crate::time::{Date, Stamp, ZonedDateTime};

/// How long "Later today" is at least from now, in hours.
const LATER_TODAY_HOURS: i64 = 3;
/// The hour "Tomorrow morning" and "Next week" come back at.
const MORNING_HOUR: u8 = 8;
/// The hour "This weekend" comes back at, on Saturday.
const WEEKEND_HOUR: u8 = 9;

/// A snooze time offered with one click or key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SnoozePreset {
    /// The next whole hour at least three hours from now, while that is
    /// still today.
    LaterToday,
    /// 08:00 tomorrow.
    TomorrowMorning,
    /// 09:00 on Saturday, offered from Monday to Friday.
    ThisWeekend,
    /// 08:00 next Monday.
    NextWeek,
}

impl SnoozePreset {
    /// Every preset, in the order the picker lists them.
    pub const ALL: [Self; 4] = [
        Self::LaterToday,
        Self::TomorrowMorning,
        Self::ThisWeekend,
        Self::NextWeek,
    ];

    /// What the picker calls it.
    pub fn label(self) -> &'static str {
        match self {
            Self::LaterToday => "Later today",
            Self::TomorrowMorning => "Tomorrow morning",
            Self::ThisWeekend => "This weekend",
            Self::NextWeek => "Next week",
        }
    }

    /// When a conversation snoozed now with this preset comes back, in
    /// `now`'s time zone; `None` when the preset makes no sense now
    /// ("Later today" late in the evening, "This weekend" at the weekend).
    pub fn wake_time(self, now: &ZonedDateTime) -> Option<Stamp> {
        let zone = now.time_zone();
        let now_stamp = Stamp::from(now);
        let today = now_stamp.local_minute(zone).date;
        match self {
            Self::LaterToday => {
                let soonest = Stamp::from_seconds(now_stamp.seconds() + LATER_TODAY_HOURS * 3_600)?;
                let local = soonest.local_minute(zone);
                let mut wake = local.date.at(local.hour, 0, zone)?;
                if wake < soonest {
                    wake = Stamp::from_seconds(wake.seconds() + 3_600)?;
                }
                (wake.local_minute(zone).date == today).then_some(wake)
            }
            Self::TomorrowMorning => today.checked_add_days(1)?.at(MORNING_HOUR, 0, zone),
            Self::ThisWeekend => {
                let weekday = today.weekday_from_monday();
                if weekday >= 5 {
                    return None;
                }
                today
                    .checked_add_days(u64::from(5 - weekday))?
                    .at(WEEKEND_HOUR, 0, zone)
            }
            Self::NextWeek => {
                let weekday = today.weekday_from_monday();
                today
                    .checked_add_days(u64::from(7 - weekday))?
                    .at(MORNING_HOUR, 0, zone)
            }
        }
    }
}

/// The presets that make sense at `now`, each with its wake time, in
/// picker order. A preset that comes to the same time as one before it
/// is left out: on a Sunday "Next week" is "Tomorrow morning".
pub fn presets(now: &ZonedDateTime) -> Vec<(SnoozePreset, Stamp)> {
    let mut offered: Vec<(SnoozePreset, Stamp)> = Vec::new();
    for preset in SnoozePreset::ALL {
        if let Some(wake) = preset.wake_time(now)
            && !offered.iter().any(|(_, earlier)| *earlier == wake)
        {
            offered.push((preset, wake));
        }
    }
    offered
}

/// Why a typed snooze time was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomTimeError {
    /// It is not a date and time Zmail reads.
    Unreadable,
    /// Clocks skip that time (a daylight-saving jump).
    Skipped,
    /// It has already passed.
    InThePast,
}

impl CustomTimeError {
    /// What the picker says under the field.
    pub fn message(self) -> &'static str {
        match self {
            Self::Unreadable => "Type a date and time, such as 2026-12-05 09:00.",
            Self::Skipped => "Clocks skip that time. Pick another.",
            Self::InThePast => "That time has passed. Pick a later one.",
        }
    }
}

/// Reads a snooze time the user typed, in `now`'s time zone:
/// `2026-12-05 09:00`, `2026-12-05T09:00`, or a date alone (08:00 that
/// day). It must be later than `now`.
pub fn parse_custom_time(text: &str, now: &ZonedDateTime) -> Result<Stamp, CustomTimeError> {
    let text = text.trim();
    let (date, time) = match text.split_once([' ', 'T']) {
        Some((date, time)) => (date.trim(), Some(time.trim())),
        None => (text, None),
    };
    let date = Date::parse(date)
        .filter(|_| date.len() >= 8)
        .ok_or(CustomTimeError::Unreadable)?;
    let (hour, minute) = match time {
        None => (MORNING_HOUR, 0),
        Some(time) => {
            let (hour, minute) = time.split_once(':').ok_or(CustomTimeError::Unreadable)?;
            let number = |part: &str| {
                (!part.is_empty() && part.len() <= 2 && part.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| part.parse::<u8>().ok())
                    .flatten()
                    .ok_or(CustomTimeError::Unreadable)
            };
            let (hour, minute) = (number(hour)?, number(minute)?);
            if hour > 23 || minute > 59 {
                return Err(CustomTimeError::Unreadable);
            }
            (hour, minute)
        }
    };
    let wake = date
        .at(hour, minute, now.time_zone())
        .ok_or(CustomTimeError::Skipped)?;
    if wake <= Stamp::from(now) {
        return Err(CustomTimeError::InThePast);
    }
    Ok(wake)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{HourCycle, TimeZone, clock_at, format_wake_time};

    fn at(rfc3339: &str) -> ZonedDateTime {
        clock_at(rfc3339).expect("valid test time")
    }

    fn wake(preset: SnoozePreset, now: &str) -> Option<String> {
        let now = at(now);
        preset
            .wake_time(&now)
            .map(|wake| format_wake_time(wake, &now, HourCycle::H24))
    }

    #[test]
    fn later_today_is_the_next_whole_hour_three_hours_on_while_it_is_today() {
        // Wednesday 2 December 2026.
        assert_eq!(
            wake(SnoozePreset::LaterToday, "2026-12-02T09:00:00+00:00").as_deref(),
            Some("Today, 12:00")
        );
        assert_eq!(
            wake(SnoozePreset::LaterToday, "2026-12-02T09:20:00+00:00").as_deref(),
            Some("Today, 13:00")
        );
        assert_eq!(
            wake(SnoozePreset::LaterToday, "2026-12-02T20:59:00+00:00").as_deref(),
            None,
            "midnight is not later today"
        );
        assert_eq!(
            wake(SnoozePreset::LaterToday, "2026-12-02T20:00:00+00:00").as_deref(),
            Some("Today, 23:00")
        );
    }

    #[test]
    fn mornings_weekends_and_next_week_follow_the_calendar() {
        let wednesday = "2026-12-02T09:00:00+00:00";
        assert_eq!(
            wake(SnoozePreset::TomorrowMorning, wednesday).as_deref(),
            Some("Tomorrow, 08:00")
        );
        assert_eq!(
            wake(SnoozePreset::ThisWeekend, wednesday).as_deref(),
            Some("Sat, 09:00")
        );
        assert_eq!(
            wake(SnoozePreset::NextWeek, wednesday).as_deref(),
            Some("Mon, 08:00")
        );
        let friday = "2026-12-04T22:00:00+00:00";
        assert_eq!(
            wake(SnoozePreset::ThisWeekend, friday).as_deref(),
            Some("Tomorrow, 09:00")
        );
        let saturday = "2026-12-05T10:00:00+00:00";
        assert_eq!(wake(SnoozePreset::ThisWeekend, saturday), None);
        assert_eq!(
            wake(SnoozePreset::NextWeek, saturday).as_deref(),
            Some("Mon, 08:00")
        );
        let monday = "2026-12-07T10:00:00+00:00";
        assert_eq!(
            wake(SnoozePreset::NextWeek, monday).as_deref(),
            Some("Mon 14 Dec, 08:00"),
            "next week from a Monday is the Monday after"
        );
        let sunday = "2026-12-06T10:00:00+00:00";
        assert_eq!(
            wake(SnoozePreset::NextWeek, sunday).as_deref(),
            Some("Tomorrow, 08:00")
        );
    }

    #[test]
    fn presets_use_the_users_time_zone() {
        // 23:30 UTC on Wednesday is 08:30 on Thursday in Tokyo, where
        // "Tomorrow morning" is Friday 08:00 local time.
        let now = at("2026-12-02T23:30:00+00:00").with_time_zone(
            TimeZone::get("Asia/Tokyo").unwrap_or_else(|_| {
                TimeZone::fixed(jiff::tz::Offset::from_seconds(9 * 3_600).expect("offset"))
            }),
        );
        let tomorrow = SnoozePreset::TomorrowMorning
            .wake_time(&now)
            .expect("tomorrow morning");
        assert_eq!(tomorrow.format_utc(), "2026-12-03T23:00:00Z");
        assert_eq!(
            format_wake_time(tomorrow, &now, HourCycle::H12),
            "Tomorrow, 8:00 AM"
        );
    }

    #[test]
    fn presets_leave_out_the_ones_that_make_no_sense_now() {
        let saturday_night = at("2026-12-05T22:00:00+00:00");
        assert_eq!(
            presets(&saturday_night)
                .into_iter()
                .map(|(preset, _)| preset)
                .collect::<Vec<_>>(),
            [SnoozePreset::TomorrowMorning, SnoozePreset::NextWeek]
        );
        assert_eq!(presets(&at("2026-12-02T09:00:00+00:00")).len(), 4);
        let sunday = at("2026-12-06T10:00:00+00:00");
        assert_eq!(
            presets(&sunday)
                .into_iter()
                .map(|(preset, _)| preset)
                .collect::<Vec<_>>(),
            [SnoozePreset::LaterToday, SnoozePreset::TomorrowMorning],
            "next week is tomorrow morning on a Sunday, so it is offered once"
        );
    }

    #[test]
    fn a_typed_time_is_read_in_the_users_time_zone_and_must_be_ahead() {
        let now = at("2026-12-02T09:00:00+01:00");
        let wake = parse_custom_time("2026-12-05 09:30", &now).expect("a time");
        assert_eq!(wake.format_utc(), "2026-12-05T08:30:00Z");
        assert_eq!(
            parse_custom_time(" 2026-12-05T18:05 ", &now)
                .expect("a time")
                .format_utc(),
            "2026-12-05T17:05:00Z"
        );
        assert_eq!(
            parse_custom_time("2026-12-03", &now)
                .expect("a date alone")
                .format_utc(),
            "2026-12-03T07:00:00Z",
            "a date alone means 08:00"
        );
        assert_eq!(
            parse_custom_time("2026-12-01 09:00", &now),
            Err(CustomTimeError::InThePast)
        );
        assert_eq!(
            parse_custom_time("2026-12-02 09:00", &now),
            Err(CustomTimeError::InThePast)
        );
        for unreadable in [
            "",
            "tomorrow",
            "2026-12-05 25:00",
            "2026-12-05 9",
            "2026-13-01",
            "2026-12-05 09:000",
        ] {
            assert_eq!(
                parse_custom_time(unreadable, &now),
                Err(CustomTimeError::Unreadable),
                "{unreadable:?}"
            );
        }
    }

    #[test]
    fn a_skipped_time_is_named() {
        let Ok(london) = TimeZone::get("Europe/London") else {
            return;
        };
        let now = at("2027-03-01T09:00:00+00:00").with_time_zone(london);
        // Clocks in London go from 01:00 to 02:00 on 28 March 2027.
        assert_eq!(
            parse_custom_time("2027-03-28 01:30", &now),
            Err(CustomTimeError::Skipped)
        );
    }
}
