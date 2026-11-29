//! Unsubscribing from a message's mailing list (#138): the confirmation
//! the header's Unsubscribe button, the message menu and the Message
//! menu's command open, and the result of a one-click request.
//!
//! What is offered and every word of it is
//! `zmail_security::unsubscribe`, shared with the terminal UI. The reader
//! asks the shell to do the rest ([`super::ReaderEvent`]): send the
//! one-click request through the sync service, or open the email in a
//! compose window for the user to send. A web page is only shown, with
//! Copy Link; nothing here opens a browser.

use std::collections::HashMap;

use gpui::{AnyElement, Context, Window};
use zmail_security::unsubscribe::{OneClickOutcome, Unsubscribe};

use super::ReaderView;
use crate::styles::UiColors;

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

/// What each message of the open conversation offers, worked out once
/// per conversation update rather than per frame.
#[derive(Debug, Default)]
pub(super) struct Offers(pub(super) HashMap<i64, Unsubscribe>);

impl ReaderView {
    /// Whether a message of the open conversation offers unsubscribing.
    pub(crate) fn can_unsubscribe(&self) -> bool {
        false
    }

    /// The open confirmation.
    #[cfg(test)]
    pub(crate) fn unsubscribe_prompt(&self) -> Option<&UnsubscribePrompt> {
        None
    }

    /// The Message menu's Unsubscribe…: the newest message that offers it.
    pub(crate) fn unsubscribe_newest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = (window, cx);
    }

    /// A one-click request finished.
    pub(crate) fn unsubscribe_finished(
        &mut self,
        message_id: i64,
        outcome: OneClickOutcome,
        cx: &mut Context<Self>,
    ) {
        let _ = (message_id, outcome, cx);
    }

    /// The confirmation, while it is open.
    pub(super) fn render_unsubscribe_prompt(
        &self,
        colors: &UiColors,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let _ = (colors, cx);
        None
    }
}
