//! When a message written now is sent (Send Later, #138).
//!
//! Send Later holds a message in the local outbox until a time the user
//! picks; the outbox sends it once that time has come. This module is
//! what both frontends offer for the time: the presets, each worked out
//! from the clock in the user's time zone, and a date and time typed in.
//! Holding the message is the store's (`schedule_draft`), and sending it
//! is the outbox's, so Zmail has to be running for it to go: the
//! wording for that is [`RUNNING_NOTE`].
//!
//! The presets follow the snooze picker's hours (#613): mornings at 08:00.
//! A typed time is read as the snooze picker reads one,
//! [`crate::snooze::parse_custom_time`]: the same forms, a date alone at
//! 08:00, and only a time still ahead.

use crate::time::{Stamp, ZonedDateTime};

/// The hour the morning presets send at.
const MORNING_HOUR: u8 = 8;
/// The hour "Tomorrow afternoon" sends at.
const AFTERNOON_HOUR: u8 = 13;

/// What Send Later says wherever a time is picked or shown: the message
/// waits on this device, not on the server.
pub const RUNNING_NOTE: &str = "Zmail must be open at that time to send it. If Zmail is closed then, the message goes the next time you open it.";

/// A send time offered with one click or key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SendLaterPreset {
    /// 08:00 tomorrow.
    TomorrowMorning,
    /// 13:00 tomorrow.
    TomorrowAfternoon,
    /// 08:00 next Monday.
    MondayMorning,
}

impl SendLaterPreset {
    /// Every preset, in the order the picker lists them.
    pub const ALL: [Self; 3] = [
        Self::TomorrowMorning,
        Self::TomorrowAfternoon,
        Self::MondayMorning,
    ];

    /// What the picker calls it.
    pub fn label(self) -> &'static str {
        match self {
            Self::TomorrowMorning => "Tomorrow morning",
            Self::TomorrowAfternoon => "Tomorrow afternoon",
            Self::MondayMorning => "Monday morning",
        }
    }

    /// When a message scheduled now with this preset goes, in `now`'s
    /// time zone; `None` when clocks skip that time (a daylight-saving
    /// jump) or the calendar runs out.
    pub fn send_time(self, now: &ZonedDateTime) -> Option<Stamp> {
        let zone = now.time_zone();
        let today = Stamp::from(now).local_minute(zone).date;
        match self {
            Self::TomorrowMorning => today.checked_add_days(1)?.at(MORNING_HOUR, 0, zone),
            Self::TomorrowAfternoon => today.checked_add_days(1)?.at(AFTERNOON_HOUR, 0, zone),
            Self::MondayMorning => {
                // Monday is 0: from a Monday this is the Monday after.
                let weekday = today.weekday_from_monday();
                today
                    .checked_add_days(u64::from(7 - weekday))?
                    .at(MORNING_HOUR, 0, zone)
            }
        }
    }
}

/// The presets at `now`, each with its send time, in picker order. A
/// preset that comes to the same time as one before it is left out: on a
/// Sunday "Monday morning" is "Tomorrow morning".
pub fn presets(now: &ZonedDateTime) -> Vec<(SendLaterPreset, Stamp)> {
    let mut offered: Vec<(SendLaterPreset, Stamp)> = Vec::new();
    for preset in SendLaterPreset::ALL {
        if let Some(at) = preset.send_time(now)
            && !offered.iter().any(|(_, earlier)| *earlier == at)
        {
            offered.push((preset, at));
        }
    }
    offered
}

#[cfg(test)]
mod tests;
