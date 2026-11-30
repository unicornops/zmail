//! Snooze (#138, ADR 0011): `B` asks when the conversation (or, with
//! Apply, the selected ones) comes back, and Unsnooze in the Snoozed
//! folder or view brings it back now.
//!
//! Everything but the asking is the desktop app's: the presets and their
//! times ([`zmail_core::snooze::presets`]), reading a typed date and time
//! in the user's time zone and the reasons one is refused
//! ([`zmail_core::snooze::parse_custom_time`]), the change itself with
//! its Undo ([`zmail_actions::MailActions::snooze_threads`] and
//! `unsnooze_threads`), and when snoozing is not possible
//! ([`zmail_actions::MailActions::snooze_unavailable`]): a Proton account
//! says so in the desktop app's words, and an account's first snooze
//! makes its Snoozed folder on the server first, in the background
//! (`SyncService::ensure_snoozed_mailbox_and_wait`).
//!
//! Waking is the sync service's: whichever Zmail holds the sync lock,
//! the terminal UI included, runs the snooze timer.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use zmail_actions::SnoozeUnavailable;
use zmail_core::{
    snooze::{SnoozePreset, parse_custom_time, presets},
    text::count_noun,
    time::{HourCycle, Stamp, ZonedDateTime, format_wake_time, parse_timestamp},
};
use zmail_security::terminal::sanitize_line;

use crate::{
    app::{App, Cmd, CommandEntry, Notice, Prompt, entry},
    pane::PaneId,
};

/// What the Snoozed view's rows say for one snoozed on another device,
/// with no time here: that device brings it back.
pub const OTHER_DEVICE: &str = "Other device";

/// The picker: when the conversations come back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnoozePrompt {
    /// The conversations to snooze.
    pub thread_ids: Vec<i64>,
    /// The presets on offer, worked out when it opened.
    pub presets: Vec<(SnoozePreset, Stamp)>,
    /// The preset under the cursor; `None` once a time is typed.
    pub cursor: Option<usize>,
    /// The date and time typed (or pasted).
    pub input: String,
    /// Why the typed time was not taken.
    pub error: Option<&'static str>,
}

impl SnoozePrompt {
    /// The picker over the body names how many it snoozes.
    pub fn title(&self) -> String {
        if self.thread_ids.len() == 1 {
            "SNOOZE UNTIL".to_owned()
        } else {
            format!(
                "SNOOZE {} UNTIL",
                count_noun(self.thread_ids.len(), "conversation", "conversations").to_uppercase()
            )
        }
    }

    /// What it says under its title, as the desktop app's dialog does.
    pub fn description(&self) -> &'static str {
        if self.thread_ids.len() == 1 {
            "It leaves the list and comes back to the Inbox, unread, at the time you pick."
        } else {
            "They leave the list and come back to the Inbox, unread, at the time you pick."
        }
    }

    /// The field on the status line.
    pub fn label(&self) -> String {
        format!("Snooze until: {}", self.input)
    }

    /// A preset's row: its name, and when that is.
    pub fn preset_row(
        preset: SnoozePreset,
        wake: Stamp,
        now: &ZonedDateTime,
        hour_cycle: HourCycle,
    ) -> String {
        format!(
            "{:<18} {}",
            preset.label(),
            format_wake_time(wake, now, hour_cycle)
        )
    }

    fn typed(&mut self) {
        self.cursor = None;
        self.error = None;
    }
}

/// What the Snoozed view's date column says for a conversation snoozed
/// until `wake_at` (the stored UTC timestamp), or for one snoozed on
/// another device.
pub fn wake_label(wake_at: Option<&String>, now: &ZonedDateTime, hour_cycle: HourCycle) -> String {
    match wake_at.and_then(|wake_at| parse_timestamp(wake_at)) {
        Some(wake) => format_wake_time(wake, now, hour_cycle),
        None => OTHER_DEVICE.to_owned(),
    }
}

impl App {
    /// Whether the index lists snoozed conversations: an account's
    /// Snoozed folder, or the Snoozed view.
    pub(crate) fn shows_snoozed(&self) -> bool {
        self.folder.as_ref().is_some_and(|folder| folder.snoozed)
    }

    /// Unsnooze, in the Snoozed folder or view: it has no key of its own
    /// (as in the desktop app); the palette runs it.
    pub(crate) fn unsnooze_entry(&self) -> Option<CommandEntry> {
        self.shows_snoozed()
            .then(|| entry("", "Unsnooze", Cmd::Unsnooze))
    }

    /// B: asks when `thread_ids` come back; says why instead when they
    /// cannot be snoozed (a Proton account).
    pub(crate) fn open_snooze(&mut self, thread_ids: Vec<i64>) {
        match self.actions.snooze_unavailable(&thread_ids) {
            Ok(Some(unavailable)) if unavailable.message().is_some() => {
                self.status = unavailable.message().map(str::to_owned);
                return;
            }
            Ok(_) => {}
            Err(error) => return self.report(error),
        }
        let presets = presets(&self.now());
        let cursor = (!presets.is_empty()).then_some(0);
        self.status = None;
        self.reveal.insert(PaneId::Picker);
        self.prompt = Some(Prompt::Snooze(SnoozePrompt {
            thread_ids,
            presets,
            cursor,
            input: String::new(),
            error: None,
        }));
    }

    /// A key while the picker is open: Up and Down choose a preset,
    /// typing goes to the field, Enter snoozes, Esc or `^C` cancels.
    pub(crate) fn snooze_key(&mut self, mut snooze: SnoozePrompt, key: KeyEvent) {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let last = snooze.presets.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc => return self.cancel_snooze(),
            KeyCode::Char('c' | 'g') if control => return self.cancel_snooze(),
            KeyCode::Enter => return self.snooze_chosen(snooze),
            KeyCode::Up | KeyCode::BackTab => {
                snooze.cursor = Some(snooze.cursor.map_or(last, |at| at.saturating_sub(1)));
                snooze.input.clear();
                snooze.error = None;
            }
            KeyCode::Down | KeyCode::Tab => {
                snooze.cursor = Some(snooze.cursor.map_or(0, |at| (at + 1).min(last)));
                snooze.input.clear();
                snooze.error = None;
            }
            KeyCode::Home => {
                snooze.cursor = Some(0);
                snooze.input.clear();
            }
            KeyCode::End => {
                snooze.cursor = Some(last);
                snooze.input.clear();
            }
            KeyCode::Backspace => {
                snooze.input.pop();
                snooze.typed();
            }
            KeyCode::Char('u') if control => {
                snooze.input.clear();
                snooze.typed();
            }
            KeyCode::Char(ch) if !control && !ch.is_control() => {
                snooze.input.push(ch);
                snooze.typed();
            }
            _ => return,
        }
        if snooze.presets.is_empty() {
            snooze.cursor = None;
        }
        self.reveal.insert(PaneId::Picker);
        self.prompt = Some(Prompt::Snooze(snooze));
    }

    /// A paste in the picker goes to the field.
    pub(crate) fn snooze_paste(&mut self, pasted: &str) {
        if let Some(Prompt::Snooze(snooze)) = self.prompt.as_mut() {
            snooze.input.push_str(&sanitize_line(pasted));
            snooze.typed();
        }
    }

    fn cancel_snooze(&mut self) {
        self.prompt = None;
        self.status = Some("Not snoozed".to_owned());
    }

    /// Enter: the preset under the cursor, else the typed time, or why it
    /// is not taken.
    fn snooze_chosen(&mut self, mut snooze: SnoozePrompt) {
        let wake = match snooze.cursor.and_then(|at| snooze.presets.get(at)) {
            Some(&(_, wake)) => wake,
            None => match parse_custom_time(&snooze.input, &self.now()) {
                Ok(wake) => wake,
                Err(error) => {
                    snooze.error = Some(error.message());
                    self.prompt = Some(Prompt::Snooze(snooze));
                    return;
                }
            },
        };
        self.prompt = None;
        self.snooze_threads_until(snooze.thread_ids, wake, false);
    }

    /// Snoozes `thread_ids` until `wake`, first making the Snoozed folder
    /// of an account that has none (`made` once it was made, so a folder
    /// that still isn't there is reported, not made again).
    pub(crate) fn snooze_threads_until(&mut self, thread_ids: Vec<i64>, wake: Stamp, made: bool) {
        match self.actions.snooze_unavailable(&thread_ids) {
            Ok(None) => {
                let wake_at = wake.format_utc();
                self.change(&thread_ids, |actions, ids, events| {
                    actions.snooze_threads(ids, &wake_at, &mut |event| events.push(event))
                });
            }
            Ok(Some(SnoozeUnavailable::NoSnoozedFolder { account_id })) if !made => {
                self.make_snoozed_folder(account_id, thread_ids, wake);
            }
            Ok(Some(SnoozeUnavailable::NoSnoozedFolder { .. })) => {
                self.status =
                    Some("Couldn't make the Snoozed folder: the server didn't list it".to_owned());
            }
            Ok(Some(unavailable)) => {
                self.status = unavailable.message().map(str::to_owned);
            }
            Err(error) => self.report(error),
        }
    }

    /// Makes the account's Snoozed folder on the server, in the
    /// background, then snoozes (on [`Notice::SnoozedFolder`]).
    fn make_snoozed_folder(&mut self, account_id: i64, thread_ids: Vec<i64>, wake: Stamp) {
        let (Some(sync), Some(runtime)) = (self.sync.clone(), self.runtime.clone()) else {
            self.status = Some(
                "Couldn't make the Snoozed folder: this session doesn't connect to mail servers"
                    .to_owned(),
            );
            return;
        };
        self.status = Some("Making a Snoozed folder on the server…".to_owned());
        let notices = self.notices.0.clone();
        runtime.spawn(async move {
            let result = sync
                .ensure_snoozed_mailbox_and_wait(account_id)
                .await
                .map(|_| ())
                .map_err(|error| format!("{error:#}"));
            let _ = notices.send(Notice::SnoozedFolder {
                thread_ids,
                wake,
                result,
            });
        });
    }

    /// The Snoozed folder was made, or couldn't be.
    pub(crate) fn snoozed_folder_made(
        &mut self,
        thread_ids: Vec<i64>,
        wake: Stamp,
        result: Result<(), String>,
    ) {
        match result {
            Ok(()) => {
                // The Folder List shows the new folder.
                self.refresh();
                self.snooze_threads_until(thread_ids, wake, true);
            }
            Err(error) => {
                self.status = Some(format!(
                    "Couldn't make the Snoozed folder: {}",
                    sanitize_line(&error)
                ));
            }
        }
    }

    /// Unsnooze: `thread_ids` are back in the Inbox now, as they are.
    pub(crate) fn unsnooze(&mut self, thread_ids: &[i64]) {
        self.change(thread_ids, |actions, ids, events| {
            actions.unsnooze_threads(ids, &mut |event| events.push(event))
        });
    }

    /// The mouse on the picker: a click on a preset snoozes until it, the
    /// wheel moves. `true` when it was used.
    pub(crate) fn snooze_mouse(&mut self, mouse: MouseEvent) -> bool {
        let Some(Prompt::Snooze(snooze)) = &self.prompt else {
            return false;
        };
        let Some(pane) = self
            .pane(PaneId::Picker)
            .filter(|pane| pane.contains(mouse.column, mouse.row))
        else {
            return false;
        };
        let target = pane
            .lines
            .get(pane.point_at(mouse.column, mouse.row).line)
            .and_then(|line| line.target);
        let mut snooze = snooze.clone();
        let last = snooze.presets.len().saturating_sub(1);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(target) = target {
                    snooze.cursor = Some(target);
                    self.snooze_chosen(snooze);
                }
                return true;
            }
            MouseEventKind::ScrollUp => {
                snooze.cursor = Some(snooze.cursor.map_or(0, |at| at.saturating_sub(1)));
            }
            MouseEventKind::ScrollDown => {
                snooze.cursor = Some(snooze.cursor.map_or(0, |at| (at + 1).min(last)));
            }
            _ => return true,
        }
        self.prompt = Some(Prompt::Snooze(snooze));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(count: usize) -> SnoozePrompt {
        SnoozePrompt {
            thread_ids: (0..count as i64).collect(),
            presets: Vec::new(),
            cursor: None,
            input: String::new(),
            error: None,
        }
    }

    #[test]
    fn the_picker_names_how_many_it_snoozes() {
        assert_eq!(prompt(1).title(), "SNOOZE UNTIL");
        assert_eq!(prompt(3).title(), "SNOOZE 3 CONVERSATIONS UNTIL");
        assert!(prompt(1).description().starts_with("It leaves"));
        assert!(prompt(2).description().starts_with("They leave"));
        // The description fits an 80-column terminal with its margin.
        assert!(prompt(2).description().chars().count() + 2 <= 80);
    }

    #[test]
    fn a_row_without_a_time_here_was_snoozed_on_another_device() {
        let now = zmail_core::time::clock_at("2026-12-02T09:00:00+00:00").expect("a time");
        assert_eq!(
            wake_label(
                Some(&"2026-12-03T08:00:00Z".to_owned()),
                &now,
                HourCycle::H24
            ),
            "Tomorrow, 08:00"
        );
        assert_eq!(wake_label(None, &now, HourCycle::H24), "Other device");
    }
}
