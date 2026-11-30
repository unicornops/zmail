//! Remind Me If No Reply… (#138): picking when the selected
//! conversations come back if nobody answers.
//!
//! The dialog lists the presets (in 2 days, in a week), each with the
//! time it stands for in the user's time zone, and a field for a date and
//! time of the user's own, read as Snooze… reads one. Picking one sets
//! the reminder through
//! [`zmail_actions::MailActions::remind_if_no_reply`], with Undo; the
//! conversation stays where it is. When the time comes with no reply
//! the sync service brings it back to the Inbox, unread, marked "No
//! reply yet" (ADR 0011, "Follow-up reminders"). Cancel Reminder takes
//! a reminder off, waiting or come due.

use gpui::{
    AnyElement, Context, Entity, FocusHandle, IntoElement, Subscription, Window, div, prelude::*,
    px, rgb,
};
use zmail_core::{
    follow_up::{FollowUpPreset, presets},
    snooze::parse_custom_time,
    text::count_noun,
    time::{HourCycle, Stamp, format_wake_time},
};

use crate::WorkspaceView;
use crate::components::{Button, ComponentTheme, Modal, ModalState, TextInput, TextInputEvent};
use crate::styles::{SPACE_1, SPACE_2, TYPE_CAPTION, TypeStyleExt};

/// The dialog's state: open while conversations wait for a reminder time.
pub(crate) struct FollowUpDialog {
    modal: ModalState,
    /// The first preset's button, which has focus when it opens.
    first: FocusHandle,
    /// The field for a date and time of the user's own.
    custom: Entity<TextInput>,
    pending: Option<PendingReminder>,
    _subscription: Subscription,
}

/// Conversations waiting for a reminder time.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingReminder {
    thread_ids: Vec<i64>,
    /// The presets on offer, worked out when the dialog opened.
    presets: Vec<(FollowUpPreset, Stamp)>,
    /// Why the typed time was not taken.
    error: Option<&'static str>,
}

impl FollowUpDialog {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<WorkspaceView>) -> Self {
        let custom = cx.new(|cx| {
            TextInput::new(cx)
                .compact()
                .label("Date and time")
                .placeholder("2026-12-05 09:00")
        });
        let subscription = cx.subscribe_in(
            &custom,
            window,
            |this, _, event: &TextInputEvent, window, cx| match event {
                TextInputEvent::Changed => {
                    if let Some(pending) = this.follow_up_dialog.pending.as_mut() {
                        pending.error = None;
                        cx.notify();
                    }
                }
                TextInputEvent::Submitted => this.remind_at_typed_time(window, cx),
            },
        );
        Self {
            modal: ModalState::new(cx),
            first: cx.focus_handle(),
            custom,
            pending: None,
            _subscription: subscription,
        }
    }

    /// The labels of the dialog's choices while it shows, for tests.
    #[cfg(test)]
    pub(crate) fn showing(&self, hour_cycle: HourCycle) -> Option<Vec<String>> {
        let pending = self.pending.as_ref().filter(|_| self.modal.is_open())?;
        let now = zmail_core::time::now();
        Some(
            pending
                .presets
                .iter()
                .map(|(preset, at)| preset_label(*preset, *at, &now, hour_cycle))
                .collect(),
        )
    }

    /// The field for a typed date and time, for tests.
    #[cfg(test)]
    pub(crate) fn custom_field(&self) -> Entity<TextInput> {
        self.custom.clone()
    }

    /// The typed time's error while the dialog shows one, for tests.
    #[cfg(test)]
    pub(crate) fn error(&self) -> Option<&'static str> {
        self.pending.as_ref().and_then(|pending| pending.error)
    }
}

/// The dialog's title, for example "Remind me about 3 conversations…".
fn title(count: usize) -> String {
    if count == 1 {
        "Remind me if no reply…".to_owned()
    } else {
        format!(
            "Remind me about {} if no reply…",
            count_noun(count, "conversation", "conversations")
        )
    }
}

/// What the dialog says under its title.
fn description(count: usize) -> &'static str {
    if count == 1 {
        "If nobody has replied by then, it comes back to the Inbox, unread, marked No reply yet. \
         A reply cancels the reminder."
    } else {
        "If nobody has replied by then, each comes back to the Inbox, unread, marked No reply \
         yet. A reply cancels the reminder."
    }
}

/// A preset's button: "In 2 days · Fri, 08:00".
fn preset_label(
    preset: FollowUpPreset,
    at: Stamp,
    now: &zmail_core::time::ZonedDateTime,
    hour_cycle: HourCycle,
) -> String {
    format!(
        "{} \u{00B7} {}",
        preset.label(),
        format_wake_time(at, now, hour_cycle)
    )
}

impl WorkspaceView {
    /// Remind Me If No Reply…: asks when to be reminded about the
    /// conversations the commands act on.
    pub(crate) fn remind_if_no_reply(
        &mut self,
        _: &crate::actions::RemindIfNoReply,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.shows_conversations() {
            return;
        }
        let thread_ids = self.command_thread_ids();
        if thread_ids.is_empty() {
            return;
        }
        self.follow_up_dialog.pending = Some(PendingReminder {
            thread_ids,
            presets: presets(&zmail_core::time::now()),
            error: None,
        });
        self.follow_up_dialog
            .custom
            .update(cx, |custom, cx| custom.clear(cx));
        let first = self.follow_up_dialog.first.clone();
        self.follow_up_dialog
            .modal
            .open_focusing(&first, window, cx);
        cx.notify();
    }

    /// Cancel Reminder: the conversations the commands act on lose their
    /// reminders, waiting or come due.
    pub(crate) fn cancel_reminder(
        &mut self,
        _: &crate::actions::CancelReminder,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_threads(cx, |actions, thread_ids, cx| {
            actions.cancel_reminders(thread_ids, cx)
        });
    }

    fn close_follow_up_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.follow_up_dialog.pending = None;
        self.follow_up_dialog.modal.close(window, cx);
        cx.notify();
    }

    /// A preset's button.
    fn remind_with_preset(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.follow_up_dialog.pending.take() else {
            return;
        };
        let Some(&(_, at)) = pending.presets.get(index) else {
            return;
        };
        self.close_follow_up_dialog(window, cx);
        self.remind_threads_at(pending.thread_ids, at, cx);
    }

    /// The field's Enter and the Set Reminder button: the typed time, or
    /// why it is not taken.
    fn remind_at_typed_time(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.follow_up_dialog.pending.is_none() {
            return;
        }
        let text = self.follow_up_dialog.custom.read(cx).text().to_owned();
        match parse_custom_time(&text, &zmail_core::time::now()) {
            Ok(at) => {
                let pending = self.follow_up_dialog.pending.take();
                self.close_follow_up_dialog(window, cx);
                if let Some(pending) = pending {
                    self.remind_threads_at(pending.thread_ids, at, cx);
                }
            }
            Err(error) => {
                if let Some(pending) = self.follow_up_dialog.pending.as_mut() {
                    pending.error = Some(error.message());
                }
                cx.notify();
            }
        }
    }

    /// Sets the reminders of `thread_ids` for `at`. The conversations
    /// stay where they are.
    fn remind_threads_at(&mut self, thread_ids: Vec<i64>, at: Stamp, cx: &mut Context<Self>) {
        let remind_at = at.format_utc();
        let result = self.mail_actions.update(cx, |actions, cx| {
            actions.remind_if_no_reply(&thread_ids, &remind_at, cx)
        });
        if let Err(error) = result {
            self.show_error(error, cx);
        }
    }

    pub(crate) fn render_follow_up_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = &self.follow_up_dialog;
        if !dialog.modal.is_open() {
            return None;
        }
        let pending = dialog.pending.as_ref()?;
        let colors = ComponentTheme::get(cx).colors;
        let now = zmail_core::time::now();
        let count = pending.thread_ids.len();
        let presets = pending
            .presets
            .iter()
            .enumerate()
            .map(|(index, &(preset, at))| {
                let id = ("follow-up-preset", index);
                let button = Button::new(id, preset_label(preset, at, &now, self.hour_cycle))
                    .full_width()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.remind_with_preset(index, window, cx)
                    }));
                let button = if index == 0 {
                    button.track_focus(&dialog.first)
                } else {
                    button
                };
                div()
                    .debug_selector(move || format!("follow-up-preset-{index}"))
                    .child(button)
            })
            .collect::<Vec<_>>();
        Some(
            Modal::new("follow-up-dialog", dialog.modal.focus_handle())
                .title(title(count))
                .description(description(count))
                .child(div().flex().flex_col().gap(px(SPACE_1)).children(presets))
                .child(
                    div()
                        .mt(px(SPACE_2))
                        .flex()
                        .flex_col()
                        .gap(px(SPACE_1))
                        .child(dialog.custom.clone())
                        .child(
                            div()
                                .type_style(TYPE_CAPTION)
                                .text_color(rgb(if pending.error.is_some() {
                                    colors.danger
                                } else {
                                    colors.muted
                                }))
                                .child(
                                    pending
                                        .error
                                        .unwrap_or("Or type a date and time, in your time zone."),
                                ),
                        ),
                )
                .footer(div().debug_selector(|| "follow-up-cancel".into()).child(
                    Button::new("follow-up-cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.close_follow_up_dialog(window, cx)),
                    ),
                ))
                .footer(
                    div().debug_selector(|| "follow-up-custom".into()).child(
                        Button::new("follow-up-custom", "Set Reminder")
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.remind_at_typed_time(window, cx)
                            })),
                    ),
                )
                .on_dismiss(
                    cx.listener(|this, _, window, cx| this.close_follow_up_dialog(window, cx)),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{description, title};

    #[test]
    fn the_dialog_names_how_many_it_sets_reminders_on() {
        assert_eq!(title(1), "Remind me if no reply…");
        assert_eq!(title(3), "Remind me about 3 conversations if no reply…");
        assert!(description(1).starts_with("If nobody has replied by then, it comes back"));
        assert!(description(2).contains("each comes back"));
    }
}
