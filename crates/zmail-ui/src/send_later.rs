//! Send Later… (#138): picking when a message goes.
//!
//! [`SendLaterPicker`] is a dialog of its own, opened by compose (Send
//! Later…) and by the Outbox (Change Time…). It lists the presets
//! (tomorrow morning, tomorrow afternoon, Monday morning), each with the
//! time it stands for in the user's time zone, and a field for a date and
//! time of the user's own, and says plainly that the message waits on this
//! device: Zmail has to be open at that time for it to go
//! ([`RUNNING_NOTE`]). Picking a time emits [`SendLaterEvent::Picked`];
//! the host schedules or moves the message. A host makes a picker each time
//! it opens one and drops it once it reports back.

use gpui::{
    AnyElement, Context, Entity, EventEmitter, FocusHandle, IntoElement, Render, Role,
    Subscription, Window, div, prelude::*, px, rgb,
};
use zmail_core::{
    send_later::{RUNNING_NOTE, SendLaterPreset, presets},
    snooze::parse_custom_time,
    time::{HourCycle, Stamp, ZonedDateTime, format_wake_time},
};

use crate::components::{
    Button, ComponentTheme, Modal, ModalState, TextInput, TextInputEvent, Toast, ToastKind,
};
use crate::styles::{SPACE_1, SPACE_2, TYPE_CAPTION, TypeStyleExt};
use crate::widgets::status_banner;

/// What the picker is for, which sets its title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendLaterPurpose {
    /// Send Later… in compose: the draft is not in the Outbox yet.
    Schedule,
    /// Change Time… in the Outbox: the message is scheduled already.
    Reschedule,
}

impl SendLaterPurpose {
    fn title(self) -> &'static str {
        match self {
            Self::Schedule => "Send later",
            Self::Reschedule => "Change when it sends",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Schedule => "The message waits in the Outbox until the time you pick.",
            Self::Reschedule => "The message stays in the Outbox until the new time.",
        }
    }
}

/// What the picker reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendLaterEvent {
    /// The user picked this time. The dialog has closed.
    Picked(Stamp),
    /// The user closed the dialog without picking.
    Dismissed,
}

/// The dialog: open from when it is made until it reports back.
pub(crate) struct SendLaterPicker {
    purpose: SendLaterPurpose,
    hour_cycle: HourCycle,
    modal: ModalState,
    /// The first preset's button, which has focus when it opens.
    first: FocusHandle,
    /// The field for a date and time of the user's own.
    custom: Entity<TextInput>,
    /// The presets on offer, worked out when the dialog opened.
    presets: Vec<(SendLaterPreset, Stamp)>,
    /// Why the typed time was not taken.
    error: Option<&'static str>,
    _subscription: Subscription,
}

impl EventEmitter<SendLaterEvent> for SendLaterPicker {}

impl SendLaterPicker {
    /// Opens the dialog, with focus on the first preset.
    pub(crate) fn new(
        purpose: SendLaterPurpose,
        hour_cycle: HourCycle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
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
                    if this.error.take().is_some() {
                        cx.notify();
                    }
                }
                TextInputEvent::Submitted => this.pick_typed(window, cx),
            },
        );
        let mut picker = Self {
            purpose,
            hour_cycle,
            modal: ModalState::new(cx),
            first: cx.focus_handle(),
            custom,
            presets: presets(&zmail_core::time::now()),
            error: None,
            _subscription: subscription,
        };
        let first = picker.first.clone();
        picker.modal.open_focusing(&first, window, cx);
        picker
    }

    /// The labels of the presets on offer, for tests.
    #[cfg(test)]
    pub(crate) fn preset_labels(&self) -> Vec<String> {
        let now = zmail_core::time::now();
        self.presets
            .iter()
            .map(|(preset, at)| preset_label(*preset, *at, &now, self.hour_cycle))
            .collect()
    }

    /// The field for a typed date and time, for tests.
    #[cfg(test)]
    pub(crate) fn custom_field(&self) -> Entity<TextInput> {
        self.custom.clone()
    }

    /// The typed time's error while the dialog shows one, for tests.
    #[cfg(test)]
    pub(crate) fn error(&self) -> Option<&'static str> {
        self.error
    }

    /// The `index`th preset's button, as a click would.
    pub(crate) fn pick_preset(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(&(_, at)) = self.presets.get(index) {
            self.finish(SendLaterEvent::Picked(at), window, cx);
        }
    }

    /// The field's Enter and the Schedule button: the typed time, or why
    /// it is not taken.
    pub(crate) fn pick_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.custom.read(cx).text().to_owned();
        match parse_custom_time(&text, &zmail_core::time::now()) {
            Ok(at) => self.finish(SendLaterEvent::Picked(at), window, cx),
            Err(error) => {
                self.error = Some(error.message());
                cx.notify();
            }
        }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish(SendLaterEvent::Dismissed, window, cx);
    }

    /// Closes the dialog, giving focus back, then reports.
    fn finish(&mut self, event: SendLaterEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.modal.close(window, cx);
        cx.notify();
        cx.emit(event);
    }
}

/// A preset's button: "Tomorrow morning · Tomorrow, 08:00".
fn preset_label(
    preset: SendLaterPreset,
    at: Stamp,
    now: &ZonedDateTime,
    hour_cycle: HourCycle,
) -> String {
    format!(
        "{} \u{00B7} {}",
        preset.label(),
        format_wake_time(at, now, hour_cycle)
    )
}

impl Render for SendLaterPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.modal.is_open() {
            return div().into_any_element();
        }
        self.render_dialog(cx)
    }
}

impl SendLaterPicker {
    fn render_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = ComponentTheme::get(cx).colors;
        let now = zmail_core::time::now();
        let presets = self
            .presets
            .iter()
            .enumerate()
            .map(|(index, &(preset, at))| {
                let button = Button::new(
                    ("send-later-preset", index),
                    preset_label(preset, at, &now, self.hour_cycle),
                )
                .full_width()
                .on_click(
                    cx.listener(move |this, _, window, cx| this.pick_preset(index, window, cx)),
                );
                let button = if index == 0 {
                    button.track_focus(&self.first)
                } else {
                    button
                };
                div()
                    .debug_selector(move || format!("send-later-preset-{index}"))
                    .child(button)
            })
            .collect::<Vec<_>>();
        Modal::new("send-later-dialog", self.modal.focus_handle())
            .title(self.purpose.title())
            .description(self.purpose.description())
            .child(div().flex().flex_col().gap(px(SPACE_1)).children(presets))
            .child(
                div()
                    .mt(px(SPACE_2))
                    .flex()
                    .flex_col()
                    .gap(px(SPACE_1))
                    .child(self.custom.clone())
                    .child(
                        div()
                            .debug_selector(|| "send-later-hint".into())
                            .type_style(TYPE_CAPTION)
                            .text_color(rgb(if self.error.is_some() {
                                colors.danger
                            } else {
                                colors.muted
                            }))
                            .child(
                                self.error
                                    .unwrap_or("Or type a date and time, in your time zone."),
                            ),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "send-later-note".into())
                    .mt(px(SPACE_2))
                    .child(status_banner(
                        "send-later-note",
                        Role::Status,
                        RUNNING_NOTE,
                        "info",
                        colors.info,
                        colors.info_background,
                        &colors,
                    )),
            )
            .footer(
                div().debug_selector(|| "send-later-cancel".into()).child(
                    Button::new("send-later-cancel", "Cancel")
                        .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx))),
                ),
            )
            .footer(
                div().debug_selector(|| "send-later-confirm".into()).child(
                    Button::new("send-later-confirm", "Schedule")
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| this.pick_typed(window, cx))),
                ),
            )
            .on_dismiss(cx.listener(|this, _, window, cx| this.dismiss(window, cx)))
            .into_any_element()
    }
}

impl crate::WorkspaceView {
    /// The toast for a message just queued: Undo Send's countdown for a
    /// message sent now, or, for one Send Later scheduled, when it goes and
    /// that Zmail has to be open then, with Undo to take it back.
    pub(crate) fn show_queued_toast(
        &mut self,
        draft_id: i64,
        job_id: i64,
        undo_delay: std::time::Duration,
        send_at: Option<Stamp>,
        reopen: crate::workspace::ReopenIn,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = send_at else {
            self.show_undo_send_toast(draft_id, job_id, undo_delay, reopen, cx);
            return;
        };
        let workspace = cx.entity().downgrade();
        let toast = Toast::new(scheduled_toast(
            at,
            &zmail_core::time::now(),
            self.hour_cycle,
        ))
        .on_undo(move |window, cx| {
            // The toast host is mid-update while this runs; undo once it
            // is done, in the main window.
            let workspace = workspace.clone();
            let main_window = window.window_handle();
            cx.defer(move |cx| {
                let _ = main_window.update(cx, |_, window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.undo_send(draft_id, job_id, reopen, window, cx)
                    })
                });
            });
        });
        self.toasts.update(cx, |toasts, cx| toasts.push(toast, cx));
    }

    /// The Outbox's Send Now: the scheduled message goes after the
    /// undo-send delay, as Send would send it, with Undo.
    pub(crate) fn send_scheduled_now(
        &mut self,
        job_id: i64,
        draft_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let undo_delay = self
            .store
            .ui_preferences()
            .map(|preferences| preferences.undo_send_delay())
            .unwrap_or_default();
        match self.sync_service.send_scheduled_now(job_id, undo_delay) {
            Ok(true) => {
                self.show_undo_send_toast(
                    draft_id,
                    job_id,
                    undo_delay,
                    crate::workspace::ReopenIn::Window,
                    cx,
                );
                self.refresh_from_store(cx);
                self.schedule_refresh(window, cx);
            }
            Ok(false) => self.show_too_late("It has already started sending.", cx),
            Err(error) => self.show_error(crate::refusals::plain_error(&error), cx),
        }
        cx.notify();
    }

    /// Change Time… picked `at`.
    pub(crate) fn reschedule_send(&mut self, job_id: i64, at: Stamp, cx: &mut Context<Self>) {
        match self
            .mail_actions
            .update(cx, |actions, cx| actions.reschedule_send(job_id, at, cx))
        {
            Ok(true) => {
                let text = crate::message_list::scheduled_status(
                    at,
                    &zmail_core::time::now(),
                    self.hour_cycle,
                );
                self.toasts
                    .update(cx, |toasts, cx| toasts.push(Toast::new(text), cx));
            }
            Ok(false) => self.show_too_late("Too late to change: it has started sending.", cx),
            Err(error) => self.show_error(crate::refusals::plain_error(&error), cx),
        }
        self.refresh_from_store(cx);
        cx.notify();
    }

    /// Move to Drafts: the scheduled message is taken back and stays in
    /// Drafts, unsent.
    pub(crate) fn unschedule_send(&mut self, job_id: i64, draft_id: i64, cx: &mut Context<Self>) {
        if self.take_back_outbox_message(job_id, draft_id, cx) {
            self.toasts.update(cx, |toasts, cx| {
                toasts.push(
                    Toast::new("Scheduled send cancelled. The message is in Drafts."),
                    cx,
                );
            });
        }
        self.refresh_from_store(cx);
        cx.notify();
    }

    fn show_too_late(&mut self, message: &'static str, cx: &mut Context<Self>) {
        self.toasts.update(cx, |toasts, cx| {
            toasts.push(Toast::new(message).kind(ToastKind::Error), cx);
        });
    }
}

/// "Scheduled for Tomorrow, 08:00. Zmail must be open then to send it."
fn scheduled_toast(at: Stamp, now: &ZonedDateTime, hour_cycle: HourCycle) -> String {
    format!(
        "{}. Zmail must be open then to send it.",
        crate::message_list::scheduled_status(at, now, hour_cycle)
    )
}

#[cfg(test)]
mod tests {
    use zmail_core::time::{HourCycle, Stamp, clock_at};

    use super::{SendLaterPurpose, scheduled_toast};

    #[test]
    fn the_toast_says_when_and_that_zmail_must_be_open() {
        let now = clock_at("2026-12-02T10:00:00Z").expect("a time");
        let at = zmail_core::time::parse_timestamp("2026-12-03T08:00:00Z").expect("a time");
        assert_eq!(
            scheduled_toast(at, &now, HourCycle::H24),
            "Scheduled for Tomorrow, 08:00. Zmail must be open then to send it."
        );
        let _: Stamp = at;
        for purpose in [SendLaterPurpose::Schedule, SendLaterPurpose::Reschedule] {
            assert!(!purpose.title().contains('\u{2014}'));
            assert!(!purpose.description().contains('\u{2014}'));
        }
    }
}
