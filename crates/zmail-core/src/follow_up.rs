//! Follow-up reminders (#138): "remind me if no reply".
//!
//! The user asks to be reminded about a conversation if nobody answers
//! by a time they pick. When the time comes and no message from anyone
//! but the user's own addresses has arrived in it, the conversation comes
//! back to the Inbox, unread, marked "No reply yet"; a reply that arrives
//! first cancels the reminder without a word. This module is what both
//! frontends offer for the time and how they word it. Where the reminder
//! is kept and how it fires is the store's and the sync service's
//! (ADR 0011, "Follow-up reminders").
//!
//! A time typed in is read as a snooze time is
//! ([`crate::snooze::parse_custom_time`]).

use crate::time::{Stamp, ZonedDateTime};

/// The hour a preset reminder comes due, as a snooze's mornings do.
const REMINDER_HOUR: u8 = 8;

/// What a conversation whose reminder came due says, in its list row and
/// in the reader.
pub const NO_REPLY_YET: &str = "No reply yet";

/// A reminder time offered with one click or key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FollowUpPreset {
    /// 08:00 two days from today.
    InTwoDays,
    /// 08:00 a week from today.
    InAWeek,
}

impl FollowUpPreset {
    /// Every preset, in the order the picker lists them.
    pub const ALL: [Self; 2] = [Self::InTwoDays, Self::InAWeek];

    /// What the picker calls it.
    pub fn label(self) -> &'static str {
        match self {
            Self::InTwoDays => "In 2 days",
            Self::InAWeek => "In a week",
        }
    }

    /// How many days on from today it comes due.
    fn days(self) -> u64 {
        match self {
            Self::InTwoDays => 2,
            Self::InAWeek => 7,
        }
    }

    /// When a reminder set now with this preset comes due, in `now`'s
    /// time zone: 08:00 that many days from today. `None` only when the
    /// calendar has no such time (clocks skip it).
    pub fn remind_at(self, now: &ZonedDateTime) -> Option<Stamp> {
        let zone = now.time_zone();
        Stamp::from(now)
            .local_minute(zone)
            .date
            .checked_add_days(self.days())?
            .at(REMINDER_HOUR, 0, zone)
    }
}

/// The presets with their times at `now`, in picker order.
pub fn presets(now: &ZonedDateTime) -> Vec<(FollowUpPreset, Stamp)> {
    FollowUpPreset::ALL
        .into_iter()
        .filter_map(|preset| preset.remind_at(now).map(|at| (preset, at)))
        .collect()
}

/// Where a conversation's reminder stands, as the list and the reader
/// show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowUpState {
    /// Waiting: it comes due at `remind_at` (a UTC timestamp) unless a
    /// reply arrives first.
    Waiting {
        /// When it comes due.
        remind_at: String,
    },
    /// It came due with no reply: the conversation says
    /// [`NO_REPLY_YET`] until a reply arrives or the user dismisses it.
    NoReplyYet,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{HourCycle, TimeZone, clock_at, format_wake_time};

    fn at(rfc3339: &str) -> ZonedDateTime {
        clock_at(rfc3339).expect("valid test time")
    }

    fn due(preset: FollowUpPreset, now: &str) -> Option<String> {
        let now = at(now);
        preset
            .remind_at(&now)
            .map(|due| format_wake_time(due, &now, HourCycle::H24))
    }

    #[test]
    fn presets_come_due_in_the_morning_two_days_or_a_week_on() {
        // Wednesday 2 December 2026, late in the evening.
        let wednesday = "2026-12-02T22:30:00+00:00";
        assert_eq!(
            due(FollowUpPreset::InTwoDays, wednesday).as_deref(),
            Some("Fri, 08:00")
        );
        assert_eq!(
            due(FollowUpPreset::InAWeek, wednesday).as_deref(),
            Some("Wed 9 Dec, 08:00")
        );
        assert_eq!(
            presets(&at(wednesday))
                .into_iter()
                .map(|(preset, _)| preset.label())
                .collect::<Vec<_>>(),
            ["In 2 days", "In a week"]
        );
    }

    #[test]
    fn presets_use_the_users_time_zone() {
        // 23:30 UTC on Wednesday is 08:30 on Thursday in Tokyo, so "In 2
        // days" is Saturday 08:00 there.
        let now = at("2026-12-02T23:30:00+00:00").with_time_zone(
            TimeZone::get("Asia/Tokyo").unwrap_or_else(|_| {
                TimeZone::fixed(jiff::tz::Offset::from_seconds(9 * 3_600).expect("offset"))
            }),
        );
        let due = FollowUpPreset::InTwoDays.remind_at(&now).expect("a time");
        assert_eq!(due.format_utc(), "2026-12-04T23:00:00Z");
    }
}
