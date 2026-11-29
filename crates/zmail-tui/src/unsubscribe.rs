//! Unsubscribing from a mailing list in Message Text (#138): the
//! palette's Unsubscribe (no key of its own; a list message says so under
//! its headers) asks on the status line in the desktop app's words
//! (`zmail_security::unsubscribe`), then sends a one-click request
//! through the sync service, starts the email on the Compose screen for
//! the user to send, or copies a web page's address. Nothing is opened in
//! a browser, and nothing is sent before the user says yes.

use crossterm::event::KeyCode;
use zmail_actions::reply;
use zmail_security::{
    mailto::MailtoDraft,
    terminal::sanitize_line,
    unsubscribe::{Unsubscribe, UnsubscribeMethod},
};

use crate::app::{App, Cmd, CommandEntry, Effect, Notice, Prompt, Screen, entry};
use crate::compose::Field;

/// The command bar while the question is asked.
pub(crate) fn prompt_commands(offer: &Unsubscribe) -> Vec<CommandEntry> {
    let answer = match offer.method {
        UnsubscribeMethod::OneClick { .. } => entry("Y", "Unsubscribe", Cmd::Select),
        UnsubscribeMethod::Email { .. } => entry("Y", "WriteEmail", Cmd::Select),
        UnsubscribeMethod::WebPage { .. } => entry("C", "CopyLink", Cmd::Copy),
    };
    vec![answer, entry("N", "Cancel", Cmd::Back)]
}

/// The question: the desktop app's title, explanation and caution, then
/// the answers, filtered.
pub(crate) fn question(offer: &Unsubscribe) -> String {
    let mut text = format!("{} {}", offer.title(), offer.explanation());
    if let Some(caution) = offer.caution() {
        text.push(' ');
        text.push_str(&caution);
    }
    text.push_str(match offer.method {
        UnsubscribeMethod::OneClick { .. } => " (y unsubscribe, n cancel)",
        UnsubscribeMethod::Email { .. } => " (y write the email, n cancel)",
        UnsubscribeMethod::WebPage { .. } => " (c copy the link, n cancel)",
    });
    sanitize_line(&text)
}

impl App {
    /// The newest message of the open conversation that offers
    /// unsubscribing, and what it offers.
    fn unsubscribe_offer(&self) -> Option<(i64, Unsubscribe)> {
        self.message
            .as_ref()?
            .conversation
            .unsubscribes
            .last()
            .cloned()
    }

    /// Whether a message of the open conversation offers unsubscribing.
    pub(crate) fn can_unsubscribe(&self) -> bool {
        self.screen == Screen::Message && self.unsubscribe_offer().is_some()
    }

    /// The palette's Unsubscribe: asks about the newest message's list.
    pub(crate) fn unsubscribe(&mut self) {
        match self.unsubscribe_offer() {
            Some((message_id, offer)) => {
                self.prompt = Some(Prompt::Unsubscribe {
                    message_id,
                    offer: Box::new(offer),
                });
            }
            None => self.status = Some("This isn't mail from a list Zmail can leave".to_owned()),
        }
    }

    /// The answer to the question.
    pub(crate) fn unsubscribe_answer(&mut self, message_id: i64, offer: Unsubscribe, key: KeyCode) {
        let yes = matches!(key, KeyCode::Char('y' | 'Y') | KeyCode::Enter);
        match offer.method {
            UnsubscribeMethod::OneClick { url } if yes => self.send_unsubscribe(url),
            UnsubscribeMethod::Email { draft, .. } if yes => {
                self.write_unsubscribe(message_id, &draft);
            }
            UnsubscribeMethod::WebPage { url, .. } if matches!(key, KeyCode::Char('c' | 'C')) => {
                self.effects.push(Effect::Copy(url.to_string()));
                self.status = Some("Copied the unsubscribe link".to_owned());
            }
            _ => self.status = Some("Not unsubscribed".to_owned()),
        }
    }

    /// Sends the one-click request in the background; its result comes
    /// back to the status line.
    fn send_unsubscribe(&mut self, url: url::Url) {
        let (Some(sync), Some(runtime)) = (self.sync.clone(), self.runtime.clone()) else {
            self.status = Some(
                "Unsubscribe requests need the sync service, which isn't running here".to_owned(),
            );
            return;
        };
        self.status = Some(format!(
            "Sending the unsubscribe request to {}…",
            sanitize_line(url.host_str().unwrap_or_default())
        ));
        let notices = self.notices.0.clone();
        runtime.spawn(async move {
            let outcome = sync.unsubscribe_one_click_and_wait(url).await;
            let _ = notices.send(Notice::Status(sanitize_line(&outcome.message())));
        });
    }

    /// Starts the unsubscribe email on the Compose screen: a new message
    /// from the identity the list wrote to, for the user to send.
    fn write_unsubscribe(&mut self, message_id: i64, draft: &MailtoDraft) {
        let Some((thread_id, account_id)) = self
            .message
            .as_ref()
            .map(|state| (state.conversation.thread_id, state.conversation.account_id))
        else {
            return;
        };
        let Some(to) = draft.to.first() else {
            return;
        };
        let result = (|| {
            let view = self
                .store
                .thread_view(thread_id)?
                .ok_or_else(|| anyhow::anyhow!("That conversation is gone"))?;
            let message = view
                .messages
                .iter()
                .find(|message| message.id == message_id)
                .ok_or_else(|| anyhow::anyhow!("That message is gone"))?;
            let identities = self.store.list_identities(account_id)?;
            let start =
                reply::unsubscribe_email(message, to, &draft.subject, &draft.body, &identities);
            if start.identity_id.is_none() {
                anyhow::bail!("This account has no address to send from yet");
            }
            self.actions
                .create_started_draft(account_id, &start, &mut |_| {})
        })();
        match result {
            Ok(started) => self.open_compose(started.draft_id, true, Field::Body),
            Err(error) => self.report(error),
        }
    }
}
