//! Unsubscribing from a message's mailing list (#138): the confirmation
//! the header's Unsubscribe button, the message menu and the Message
//! menu's command open, and the result of a one-click request.
//!
//! What is offered and every word of it is
//! `zmail_security::unsubscribe`, shared with the terminal UI. The reader
//! asks the shell to do the rest ([`ReaderEvent`]): send the one-click
//! request through the sync service, or open the email in a compose
//! window for the user to send. A web page is only shown, with Copy
//! Link; nothing here opens a browser, and nothing is sent before the
//! user confirms.

use std::collections::HashMap;

use gpui::{
    AnyElement, ClipboardItem, Context, FontWeight, IntoElement, SharedString, Window, div,
    prelude::*, px, rgb,
};
use zmail_core::ThreadView;
use zmail_security::unsubscribe::{
    OneClickOutcome, Unsubscribe, UnsubscribeMethod, unsubscribe_offer,
};

use super::{ReaderEvent, ReaderView};
use crate::a11y::readable;
use crate::components::{Button, Modal};
use crate::styles::{ICON_SIZE_SM, UiColors};
use crate::widgets::icon;

/// Where the confirmation is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UnsubscribeStep {
    /// Asking the user.
    Asking,
    /// The one-click request is on its way.
    Sending,
    /// The one-click request finished.
    Done(OneClickOutcome),
}

/// The open confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnsubscribePrompt {
    /// The message whose list it is.
    pub(crate) message_id: i64,
    /// What is offered.
    pub(crate) offer: Unsubscribe,
    /// Where it is.
    pub(crate) step: UnsubscribeStep,
}

/// What each message of the open conversation offers, worked out when
/// the conversation changes rather than on every frame.
pub(super) fn offers(thread: Option<&ThreadView>) -> HashMap<i64, Unsubscribe> {
    thread
        .map(|thread| {
            thread
                .messages
                .iter()
                .filter_map(|message| {
                    unsubscribe_offer(&message.sender, &message.headers)
                        .map(|offer| (message.id, offer))
                })
                .collect()
        })
        .unwrap_or_default()
}

impl ReaderView {
    /// Whether a message of the open conversation offers unsubscribing.
    pub(crate) fn can_unsubscribe(&self) -> bool {
        !self.unsubscribe_offers.is_empty()
    }

    /// Whether message `message_id` offers unsubscribing.
    pub(super) fn offers_unsubscribe(&self, message_id: i64) -> bool {
        self.unsubscribe_offers.contains_key(&message_id)
    }

    /// The open confirmation.
    #[cfg(test)]
    pub(crate) fn unsubscribe_prompt(&self) -> Option<&UnsubscribePrompt> {
        self.unsubscribe
            .as_ref()
            .filter(|_| self.unsubscribe_modal.is_open())
    }

    /// Opens the confirmation for message `message_id`'s list.
    pub(super) fn open_unsubscribe(
        &mut self,
        message_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(offer) = self.unsubscribe_offers.get(&message_id).cloned() else {
            return;
        };
        self.unsubscribe = Some(UnsubscribePrompt {
            message_id,
            offer,
            step: UnsubscribeStep::Asking,
        });
        self.unsubscribe_modal.open(window, cx);
        cx.notify();
    }

    /// The Message menu's Unsubscribe…: the newest message that offers it.
    pub(crate) fn unsubscribe_newest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let newest = self.state.thread.as_ref().and_then(|thread| {
            thread
                .messages
                .iter()
                .rev()
                .map(|message| message.id)
                .find(|id| self.unsubscribe_offers.contains_key(id))
        });
        if let Some(message_id) = newest {
            self.open_unsubscribe(message_id, window, cx);
        }
    }

    fn close_unsubscribe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.unsubscribe = None;
        self.unsubscribe_modal.close(window, cx);
        cx.notify();
    }

    /// The confirming button: hands the request or the email to the
    /// shell.
    fn confirm_unsubscribe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.unsubscribe.as_mut() else {
            return;
        };
        if prompt.step != UnsubscribeStep::Asking {
            return;
        }
        let message_id = prompt.message_id;
        match &prompt.offer.method {
            UnsubscribeMethod::OneClick { url } => {
                let url = url.clone();
                prompt.step = UnsubscribeStep::Sending;
                cx.emit(ReaderEvent::UnsubscribeOneClick { message_id, url });
                cx.notify();
            }
            UnsubscribeMethod::Email { draft, .. } => {
                let draft = draft.clone();
                self.close_unsubscribe(window, cx);
                cx.emit(ReaderEvent::UnsubscribeByEmail { message_id, draft });
            }
            UnsubscribeMethod::WebPage { .. } => {}
        }
    }

    /// A one-click request finished: the confirmation shows the result,
    /// or, when it was closed meanwhile, `false` says the shell should.
    pub(crate) fn unsubscribe_finished(
        &mut self,
        message_id: i64,
        outcome: OneClickOutcome,
        cx: &mut Context<Self>,
    ) -> bool {
        match self.unsubscribe.as_mut() {
            Some(prompt)
                if prompt.message_id == message_id
                    && prompt.step == UnsubscribeStep::Sending
                    && self.unsubscribe_modal.is_open() =>
            {
                prompt.step = UnsubscribeStep::Done(outcome);
                cx.notify();
                true
            }
            _ => false,
        }
    }

    /// The confirmation, while it is open.
    pub(super) fn render_unsubscribe_prompt(
        &self,
        colors: &UiColors,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let prompt = self
            .unsubscribe
            .as_ref()
            .filter(|_| self.unsubscribe_modal.is_open())?;
        let offer = &prompt.offer;
        let boxed = |selector: &'static str, border: u32, background: u32| {
            div()
                .debug_selector(move || selector.into())
                .flex()
                .items_start()
                .gap_2()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(rgb(border))
                .bg(rgb(background))
                .text_sm()
        };
        let close = |label: &'static str, selector: &'static str| {
            div().debug_selector(move || selector.into()).child(
                Button::new(selector, label).on_click(
                    cx.listener(|reader, _, window, cx| reader.close_unsubscribe(window, cx)),
                ),
            )
        };
        let (title, description): (SharedString, Option<SharedString>) = match &prompt.step {
            UnsubscribeStep::Asking => (offer.title().into(), Some(offer.explanation().into())),
            UnsubscribeStep::Sending => (
                offer.title().into(),
                Some("Sending the unsubscribe request…".into()),
            ),
            UnsubscribeStep::Done(outcome) if outcome.succeeded() => ("Unsubscribed".into(), None),
            UnsubscribeStep::Done(_) => ("Not unsubscribed".into(), None),
        };
        let mut modal = Modal::new("reader-unsubscribe", self.unsubscribe_modal.focus_handle())
            .title(title)
            .width(px(520.));
        if let Some(description) = description {
            modal = modal.description(description);
        }
        let mut body = div()
            .debug_selector(|| "reader-unsubscribe-dialog".into())
            .flex()
            .flex_col()
            .gap_3();
        match &prompt.step {
            UnsubscribeStep::Asking => {
                if let Some(caution) = offer.caution() {
                    body = body.child(
                        boxed(
                            "reader-unsubscribe-caution",
                            colors.warning,
                            colors.warning_background,
                        )
                        .child(icon("shield-alert", ICON_SIZE_SM, colors.warning))
                        .child(div().flex_1().min_w_0().child(caution)),
                    );
                }
                body = body.child(
                    boxed("reader-unsubscribe-target", colors.border, colors.surface)
                        // The whole address, read out before the choice.
                        .child(readable("reader-unsubscribe-target", offer.target())),
                );
                if let UnsubscribeMethod::WebPage { url, .. } = &offer.method {
                    let link = url.to_string();
                    modal = modal.footer(
                        div()
                            .debug_selector(|| "reader-unsubscribe-copy".into())
                            .child(
                                Button::new("reader-unsubscribe-copy", "Copy Link")
                                    .icon("copy")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            link.clone(),
                                        ));
                                    }),
                            ),
                    );
                }
                match offer.confirm_label() {
                    Some(label) => {
                        modal = modal
                            .footer(close("Cancel", "reader-unsubscribe-cancel"))
                            .footer(
                                div()
                                    .debug_selector(|| "reader-unsubscribe-confirm".into())
                                    .child(
                                        Button::new("reader-unsubscribe-confirm", label)
                                            .primary()
                                            .on_click(cx.listener(|reader, _, window, cx| {
                                                reader.confirm_unsubscribe(window, cx)
                                            })),
                                    ),
                            );
                    }
                    None => modal = modal.footer(close("Close", "reader-unsubscribe-close")),
                }
            }
            UnsubscribeStep::Sending => {
                modal = modal.footer(close("Close", "reader-unsubscribe-close"));
            }
            UnsubscribeStep::Done(outcome) => {
                let (tone, background, icon_name) = if outcome.succeeded() {
                    (colors.success, colors.success_background, "check")
                } else {
                    (colors.warning, colors.warning_background, "shield-alert")
                };
                body = body.child(
                    boxed("reader-unsubscribe-result", tone, background)
                        .child(icon(icon_name, ICON_SIZE_SM, tone))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_weight(FontWeight::MEDIUM)
                                .child(readable("reader-unsubscribe-result", outcome.message())),
                        ),
                );
                modal = modal.footer(close("Close", "reader-unsubscribe-close"));
            }
        }
        Some(
            modal
                .child(body)
                .on_dismiss(
                    cx.listener(|reader, _, window, cx| reader.close_unsubscribe(window, cx)),
                )
                .into_any_element(),
        )
    }
}
