//! Setup → Accounts → Change → Automatic replies (#138): the row says
//! whether the account's server sends them now, or why the account can't
//! have them; `Ret` on it opens a form with the switch (`Space`), the
//! first and last days, the subject and the message, which edits in
//! `ratatui-textarea` as Compose's message text does. `^X` sends what
//! changed to the server in the background, `^C` cancels.
//!
//! The fields, validation, the change sent and the wording are
//! `zmail_setup::auto_reply`'s, the same as the GUI's. The subject and
//! message come from the server, so the form holds them filtered
//! (`sanitize_line`, line by line for the message), and a field left as
//! it was saves the stored value, not the filtered one.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui_textarea::TextArea;
use zmail_core::{auto_reply::AutoReply, time::Date};
use zmail_security::terminal::sanitize_line;
use zmail_setup::auto_reply::{self, AutoReplyField, AutoReplyForm, messages};

use crate::{
    accounts::SetupEvent,
    app::{App, Notice},
    compose::{body_editor, editor_input, line_editor, line_text},
};

/// The field the cursor is on: the switch, or a text field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The on and off switch.
    Switch,
    /// A text field.
    Field(AutoReplyField),
}

impl Focus {
    /// Every stop, in the form's order.
    pub const ALL: [Self; 5] = [
        Self::Switch,
        Self::Field(AutoReplyField::FirstDay),
        Self::Field(AutoReplyField::LastDay),
        Self::Field(AutoReplyField::Subject),
        Self::Field(AutoReplyField::Message),
    ];
}

/// The automatic reply form, while it is open on Change.
pub struct AutoReplyEditor {
    /// The focused stop.
    pub focus: Focus,
    enabled: bool,
    /// The four fields' editors, in [`AutoReplyField::ALL`] order.
    editors: [TextArea<'static>; 4],
    /// The server's reply, as the form opened.
    pub original: AutoReply,
    /// The form filled from it, unfiltered.
    stored: AutoReplyForm,
    /// The same, filtered, as the editors started with.
    shown: AutoReplyForm,
    /// The problems the last `^X` found.
    pub errors: Vec<(AutoReplyField, String)>,
    /// The change is on its way to the server.
    pub busy: bool,
}

fn index(field: AutoReplyField) -> usize {
    AutoReplyField::ALL
        .iter()
        .position(|candidate| *candidate == field)
        .unwrap_or(0)
}

/// `form` with every field filtered for the terminal.
fn filtered(form: &AutoReplyForm) -> AutoReplyForm {
    AutoReplyForm {
        enabled: form.enabled,
        first_day: sanitize_line(&form.first_day),
        last_day: sanitize_line(&form.last_day),
        subject: sanitize_line(&form.subject),
        message: form
            .message
            .lines()
            .map(sanitize_line)
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

impl AutoReplyEditor {
    fn new(original: AutoReply, zone: &zmail_core::time::TimeZone) -> Self {
        let stored = AutoReplyForm::from_reply(&original, zone);
        let shown = filtered(&stored);
        let editors = AutoReplyField::ALL.map(|field| match field {
            AutoReplyField::Message => body_editor(shown.value(field)),
            _ => line_editor(shown.value(field)),
        });
        Self {
            focus: Focus::Switch,
            enabled: stored.enabled,
            editors,
            original,
            stored,
            shown,
            errors: Vec::new(),
            busy: false,
        }
    }

    /// Whether the switch is on.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// A field's editor.
    pub fn editor(&self, field: AutoReplyField) -> &TextArea<'static> {
        &self.editors[index(field)]
    }

    /// A field's editor, to draw or type in.
    pub fn editor_mut(&mut self, field: AutoReplyField) -> &mut TextArea<'static> {
        &mut self.editors[index(field)]
    }

    fn move_focus(&mut self, by: isize) {
        let at = Focus::ALL
            .iter()
            .position(|focus| *focus == self.focus)
            .unwrap_or(0);
        let next = at.saturating_add_signed(by).min(Focus::ALL.len() - 1);
        self.focus = Focus::ALL[next];
    }

    /// A field's text as typed.
    fn text(&self, field: AutoReplyField) -> String {
        match field {
            AutoReplyField::Message => self.editor(field).lines().join("\n"),
            _ => line_text(self.editor(field)),
        }
    }

    /// The form as it would save: a field left as it opened keeps the
    /// stored (unfiltered) value.
    pub fn form(&self) -> AutoReplyForm {
        let mut form = AutoReplyForm {
            enabled: self.enabled,
            ..AutoReplyForm::default()
        };
        for field in AutoReplyField::ALL {
            let text = self.text(field);
            let value = if text == self.shown.value(field) {
                self.stored.value(field).to_owned()
            } else {
                text
            };
            form.set_value(field, value);
        }
        form
    }

    /// The problem `^X` found with a field, if any.
    pub fn error(&self, field: AutoReplyField) -> Option<&str> {
        self.errors
            .iter()
            .find(|(errored, _)| *errored == field)
            .map(|(_, error)| error.as_str())
    }
}

/// A shared message as the status line says it: no closing full stop.
fn status_line(message: &str) -> String {
    message.trim_end_matches('.').to_owned()
}

impl App {
    /// `Ret` on Change's Automatic replies row: the form, or why the
    /// account can't have them.
    pub(crate) fn open_auto_reply_form(&mut self) {
        let now = self.now();
        let Some(edit) = self.edit.as_mut() else {
            return;
        };
        match edit.auto_reply.reply() {
            Some(reply) => {
                edit.auto_reply_form = Some(AutoReplyEditor::new(reply.clone(), now.time_zone()));
            }
            None => {
                self.status = Some(status_line(&auto_reply::status(&edit.auto_reply, &now)));
            }
        }
    }

    /// A key while the automatic reply form is open.
    pub(crate) fn auto_reply_form_key(&mut self, key: KeyEvent) {
        let Some(form) = self
            .edit
            .as_mut()
            .and_then(|edit| edit.auto_reply_form.as_mut())
        else {
            return;
        };
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let message = form.focus == Focus::Field(AutoReplyField::Message);
        match (key.code, form.focus) {
            (KeyCode::Char('x'), _) if control => self.save_auto_reply_form(),
            (KeyCode::Char('c'), _) if control => self.cancel_auto_reply_form(),
            (KeyCode::Esc, _) => self.cancel_auto_reply_form(),
            (KeyCode::Char('u'), Focus::Field(field)) if control => {
                *form.editor_mut(field) = if message {
                    body_editor("")
                } else {
                    line_editor("")
                };
            }
            _ if control => {}
            (KeyCode::BackTab, _) => form.move_focus(-1),
            (KeyCode::Tab, _) => form.move_focus(1),
            (KeyCode::Char(' '), Focus::Switch) => form.enabled = !form.enabled,
            (KeyCode::Up, Focus::Field(field))
                if !message || form.editor(field).cursor().0 == 0 =>
            {
                form.move_focus(-1);
            }
            (KeyCode::Up, Focus::Switch) => {}
            (KeyCode::Down | KeyCode::Enter, _) if !message => form.move_focus(1),
            (_, Focus::Field(field)) => {
                if let Some(input) = editor_input(key) {
                    form.editor_mut(field).input(input);
                }
            }
            (_, Focus::Switch) => {}
        }
    }

    /// A paste while the automatic reply form is open: text for the
    /// focused field, filtered (line by line in the message).
    pub(crate) fn auto_reply_form_paste(&mut self, pasted: &str) {
        let Some(form) = self
            .edit
            .as_mut()
            .and_then(|edit| edit.auto_reply_form.as_mut())
        else {
            return;
        };
        let Focus::Field(field) = form.focus else {
            return;
        };
        let text = if field == AutoReplyField::Message {
            pasted
                .lines()
                .map(sanitize_line)
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            sanitize_line(pasted)
        };
        form.editor_mut(field).insert_str(text);
    }

    fn cancel_auto_reply_form(&mut self) {
        if let Some(edit) = self.edit.as_mut()
            && edit.auto_reply_form.as_ref().is_some_and(|form| !form.busy)
        {
            edit.auto_reply_form = None;
            self.status = Some(status_line(messages::NOTHING_CHANGED));
        }
    }

    /// `^X`: checks the form, then sends what changed to the server in
    /// the background; the answer comes back as a [`SetupEvent`].
    fn save_auto_reply_form(&mut self) {
        let now = self.now();
        let (sync, runtime) = (self.sync.clone(), self.runtime.clone());
        let sender = self.notice_sender();
        let Some(edit) = self.edit.as_mut() else {
            return;
        };
        let (account_id, name) = (edit.account.id, edit.account.display_name.clone());
        let Some(form) = edit.auto_reply_form.as_mut() else {
            return;
        };
        if form.busy {
            return;
        }
        let values = form.form();
        form.errors =
            auto_reply::validate_with(&values, Date::of(&now), edit.auto_reply.days_allowed());
        if let Some((field, error)) = form.errors.first() {
            self.status = Some(status_line(&format!("{}: {error}", field.label())));
            return;
        }
        let change = auto_reply::change(&form.original, &values, now.time_zone());
        if change.is_empty() {
            edit.auto_reply_form = None;
            self.status = Some(status_line(messages::NOTHING_CHANGED));
            return;
        }
        let (Some(sync), Some(runtime)) = (sync, runtime) else {
            self.status = Some("This Zmail can't reach the server right now".to_owned());
            return;
        };
        form.busy = true;
        self.status = Some(format!(
            "Sending the automatic replies of {} to the server…",
            sanitize_line(&name)
        ));
        runtime.spawn(async move {
            let result = sync
                .set_auto_reply_and_wait(account_id, change)
                .await
                .map_err(|error| format!("{error:#}"));
            let _ = sender.send(Notice::Setup(Box::new(SetupEvent::AutoReplySaved {
                account_id,
                name,
                result,
            })));
        });
    }

    /// The server answered the form.
    pub(crate) fn auto_reply_saved(
        &mut self,
        account_id: i64,
        name: &str,
        result: Result<AutoReply, String>,
    ) {
        let now = self.now();
        let name = sanitize_line(name);
        self.status = Some(match &result {
            Ok(reply) => status_line(&messages::saved(&name, reply, &now)),
            Err(error) => messages::refused(&name, &sanitize_line(error)),
        });
        let Some(edit) = self
            .edit
            .as_mut()
            .filter(|edit| edit.account.id == account_id)
        else {
            return;
        };
        match result {
            Ok(_) => {
                edit.auto_reply_form = None;
                edit.auto_reply = auto_reply::availability(
                    edit.account.protocol,
                    self.store.auto_reply(account_id).ok().flatten(),
                    self.store.auto_reply_limits(account_id).unwrap_or_default(),
                );
            }
            // The form stays, to try again or cancel.
            Err(_) => {
                if let Some(form) = edit.auto_reply_form.as_mut() {
                    form.busy = false;
                }
            }
        }
    }
}
