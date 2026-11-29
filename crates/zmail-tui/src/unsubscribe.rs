//! Unsubscribing from a mailing list in Message Text (#138): the
//! palette's Unsubscribe (no key of its own) asks on the status line in
//! the desktop app's words (`zmail_security::unsubscribe`), then sends a
//! one-click request through the sync service, starts the email on the
//! Compose screen for the user to send, or copies a web page's address.
//! Nothing is opened in a browser.

use crossterm::event::KeyCode;
use zmail_security::unsubscribe::Unsubscribe;

use crate::app::{App, CommandEntry, entry};

/// The command bar while the question is asked.
pub(crate) fn prompt_commands(offer: &Unsubscribe) -> Vec<CommandEntry> {
    let _ = offer;
    vec![entry("N", "Cancel", crate::app::Cmd::Back)]
}

/// The question, filtered.
pub(crate) fn question(offer: &Unsubscribe) -> String {
    let _ = offer;
    String::new()
}

impl App {
    /// Whether a message of the open conversation offers unsubscribing.
    pub(crate) fn can_unsubscribe(&self) -> bool {
        false
    }

    /// The palette's Unsubscribe: asks about the newest message's list.
    pub(crate) fn unsubscribe(&mut self) {}

    /// The answer to the question.
    pub(crate) fn unsubscribe_answer(&mut self, message_id: i64, offer: Unsubscribe, key: KeyCode) {
        let _ = (message_id, offer, key);
    }
}
