//! Snooze… (#138): picking when the selected conversations come back.
//!
//! The dialog lists the presets that make sense now (later today,
//! tomorrow morning, this weekend, next week), each with the time it
//! stands for in the user's time zone, and a field for a date and time
//! of the user's own. Picking one snoozes the conversations through
//! [`zmail_actions::MailActions::snooze_threads`], with Undo, as Archive
//! does. An account's first snooze makes its Snoozed folder on the server
//! first (the sync service's `ensure_snoozed_mailbox_and_wait`), which
//! needs a connection; Proton accounts cannot snooze yet and say so.

use gpui::{
    AnyElement, Context, Entity, FocusHandle, IntoElement, Subscription, Window, div, prelude::*,
    px, rgb,
};
use zmail_actions::SnoozeUnavailable;
use zmail_core::{
    snooze::{SnoozePreset, parse_custom_time, presets},
    text::count_noun,
    time::{HourCycle, Stamp, format_wake_time},
};

use crate::WorkspaceView;
use crate::components::{Button, ComponentTheme, Modal, ModalState, TextInput, TextInputEvent};
use crate::styles::{SPACE_1, SPACE_2, TYPE_CAPTION, TypeStyleExt};

/// The dialog's state: open while conversations wait for a snooze time.
pub(crate) struct SnoozeDialog {
    modal: ModalState,
    /// The first preset's button, which has focus when it opens.
    first: FocusHandle,
    /// The field for a date and time of the user's own.
    custom: Entity<TextInput>,
    pending: Option<PendingSnooze>,
    _subscription: Subscription,
}

/// Conversations waiting for a snooze time.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingSnooze {
    thread_ids: Vec<i64>,
    /// The presets on offer, worked out when the dialog opened.
    presets: Vec<(SnoozePreset, Stamp)>,
    /// Why the typed time was not taken.
    error: Option<&'static str>,
}

impl SnoozeDialog {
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
                    if let Some(pending) = this.snooze_dialog.pending.as_mut() {
                        pending.error = None;
                        cx.notify();
                    }
                }
                TextInputEvent::Submitted => this.snooze_until_typed(window, cx),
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
                .map(|(preset, wake)| preset_label(*preset, *wake, &now, hour_cycle))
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

/// The dialog's title, for example "Snooze 3 conversations until…".
fn title(count: usize) -> String {
    if count == 1 {
        "Snooze until…".to_owned()
    } else {
        format!(
            "Snooze {} until…",
            count_noun(count, "conversation", "conversations")
        )
    }
}

/// What the dialog says under its title.
fn description(count: usize) -> &'static str {
    if count == 1 {
        "It leaves the list and comes back to the Inbox, unread, at the time you pick."
    } else {
        "They leave the list and come back to the Inbox, unread, at the time you pick."
    }
}

/// A preset's button: "Tomorrow morning · Tomorrow, 08:00".
fn preset_label(
    preset: SnoozePreset,
    wake: Stamp,
    now: &zmail_core::time::ZonedDateTime,
    hour_cycle: HourCycle,
) -> String {
    format!(
        "{} \u{00B7} {}",
        preset.label(),
        format_wake_time(wake, now, hour_cycle)
    )
}

impl WorkspaceView {
    /// Snooze…: asks when the conversations the commands act on come
    /// back. Says so instead when they cannot be snoozed (Proton).
    pub(crate) fn snooze(
        &mut self,
        _: &crate::actions::Snooze,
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
        match self.mail_actions.read(cx).snooze_unavailable(&thread_ids) {
            Ok(Some(unavailable)) if unavailable.message().is_some() => {
                self.show_error(unavailable.message().unwrap_or_default(), cx);
                return;
            }
            Ok(_) => {}
            Err(error) => {
                self.show_error(error, cx);
                return;
            }
        }
        self.snooze_dialog.pending = Some(PendingSnooze {
            thread_ids,
            presets: presets(&zmail_core::time::now()),
            error: None,
        });
        self.snooze_dialog
            .custom
            .update(cx, |custom, cx| custom.clear(cx));
        let first = self.snooze_dialog.first.clone();
        self.snooze_dialog.modal.open_focusing(&first, window, cx);
        cx.notify();
    }

    /// Unsnooze: the conversations the commands act on come back to the
    /// Inbox now.
    pub(crate) fn unsnooze(
        &mut self,
        _: &crate::actions::Unsnooze,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_threads(cx, |actions, thread_ids, cx| {
            actions.unsnooze_threads(thread_ids, cx)
        });
    }

    fn close_snooze_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.snooze_dialog.pending = None;
        self.snooze_dialog.modal.close(window, cx);
        cx.notify();
    }

    /// A preset's button.
    fn snooze_with_preset(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.snooze_dialog.pending.take() else {
            return;
        };
        let Some(&(_, wake)) = pending.presets.get(index) else {
            return;
        };
        self.close_snooze_dialog(window, cx);
        self.snooze_threads_until(pending.thread_ids, wake, cx);
    }

    /// The field's Enter and the Snooze button: the typed time, or why it
    /// is not taken.
    fn snooze_until_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.snooze_dialog.pending.is_none() {
            return;
        }
        let text = self.snooze_dialog.custom.read(cx).text().to_owned();
        match parse_custom_time(&text, &zmail_core::time::now()) {
            Ok(wake) => {
                let pending = self.snooze_dialog.pending.take();
                self.close_snooze_dialog(window, cx);
                if let Some(pending) = pending {
                    self.snooze_threads_until(pending.thread_ids, wake, cx);
                }
            }
            Err(error) => {
                if let Some(pending) = self.snooze_dialog.pending.as_mut() {
                    pending.error = Some(error.message());
                }
                cx.notify();
            }
        }
    }

    /// Snoozes `thread_ids` until `wake`, first making the Snoozed folder
    /// of each account that has none.
    pub(crate) fn snooze_threads_until(
        &mut self,
        thread_ids: Vec<i64>,
        wake: Stamp,
        cx: &mut Context<Self>,
    ) {
        match self.mail_actions.read(cx).snooze_unavailable(&thread_ids) {
            Ok(None) => {
                let wake_at = wake.format_utc();
                self.change_these_threads(thread_ids, cx, |actions, thread_ids, cx| {
                    actions.snooze_threads(thread_ids, &wake_at, cx)
                });
            }
            Ok(Some(SnoozeUnavailable::NoSnoozedFolder { account_id })) => {
                self.show_status("Making a Snoozed folder on the server…", cx);
                let service = self.sync_service.clone();
                cx.spawn(async move |this, cx| {
                    let made = service.ensure_snoozed_mailbox_and_wait(account_id).await;
                    let _ = this.update(cx, |view, cx| match made {
                        Ok(_) => view.snooze_threads_until(thread_ids, wake, cx),
                        Err(error) => view
                            .show_error(format!("Couldn't make the Snoozed folder: {error}"), cx),
                    });
                })
                .detach();
            }
            Ok(Some(unavailable)) => {
                self.show_error(unavailable.message().unwrap_or_default(), cx);
            }
            Err(error) => self.show_error(error, cx),
        }
    }

    pub(crate) fn render_snooze_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = &self.snooze_dialog;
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
            .map(|(index, &(preset, wake))| {
                let id = ("snooze-preset", index);
                let button = Button::new(id, preset_label(preset, wake, &now, self.hour_cycle))
                    .full_width()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.snooze_with_preset(index, window, cx)
                    }));
                let button = if index == 0 {
                    button.track_focus(&dialog.first)
                } else {
                    button
                };
                div()
                    .debug_selector(move || format!("snooze-preset-{index}"))
                    .child(button)
            })
            .collect::<Vec<_>>();
        Some(
            Modal::new("snooze-dialog", dialog.modal.focus_handle())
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
                .footer(div().debug_selector(|| "snooze-cancel".into()).child(
                    Button::new("snooze-cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.close_snooze_dialog(window, cx)),
                    ),
                ))
                .footer(div().debug_selector(|| "snooze-custom".into()).child(
                    Button::new("snooze-custom", "Snooze").primary().on_click(
                        cx.listener(|this, _, window, cx| this.snooze_until_typed(window, cx)),
                    ),
                ))
                .on_dismiss(cx.listener(|this, _, window, cx| this.close_snooze_dialog(window, cx)))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{description, title};

    #[test]
    fn the_dialog_names_how_many_it_snoozes() {
        assert_eq!(title(1), "Snooze until…");
        assert_eq!(title(3), "Snooze 3 conversations until…");
        assert!(description(1).starts_with("It leaves"));
        assert!(description(2).starts_with("They leave"));
    }
}
