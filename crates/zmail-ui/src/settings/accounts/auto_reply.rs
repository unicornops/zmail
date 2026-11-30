//! Settings → Accounts → an account's automatic replies (#138): the line
//! on the card saying whether they are on, and the dialog that changes
//! them. The fields, validation, the change sent and the wording are
//! `zmail_setup::auto_reply`'s, so the terminal UI's form behaves the
//! same.
//!
//! - The card's **Automatic replies** line reads from the store, which
//!   syncs keep up to date with the server's `VacationResponse` (JMAP)
//!   or Zmail's Sieve script (IMAP, over ManageSieve); accounts that
//!   can't have them say why (Proton so far, a server that doesn't offer
//!   them, or a Sieve server running the user's own filters), with no
//!   button. A Sieve server without days refuses them under the fields.
//! - **Change…** opens the dialog: the switch, the first and last days
//!   (optional, whole days in the user's time zone), the subject and the
//!   plain text message. **Save** sends only what changed to the server,
//!   on the sync runtime, and reports with a toast; the store then holds
//!   what the server answered. A form that changed nothing sends nothing.

use gpui::{
    AnyElement, AppContext as _, Context, Entity, Focusable as _, IntoElement, Role, SharedString,
    Window, div, prelude::*, px, rgb,
};
use zmail_core::{auto_reply::AutoReply, time};
use zmail_setup::auto_reply::{
    self, AutoReplyField, AutoReplyForm, DESCRIPTION, ENABLED_LABEL, HEADING, HTML_NOTE, messages,
};

use super::{AccountCard, AccountsSettings, refresh_workspace};
use crate::a11y::AccessibleExt;
use crate::components::{Button, ButtonSize, Modal, ModalState, TextInput, TextInputEvent};
use crate::settings::{SettingsEvent, SettingsHost};
use crate::styles::{
    SPACE_1, SPACE_2, SPACE_3, TYPE_BODY, TYPE_BODY_STRONG, TYPE_CAPTION, TypeStyleExt, UiColors,
};
use crate::widgets::input_card;

/// Width of the dialog.
const DIALOG_WIDTH: f32 = 520.0;

/// The account the dialog is open on.
struct Editing {
    account_id: i64,
    name: String,
    /// The server's reply the form was filled from.
    original: AutoReply,
    /// Whether the server can keep replies to set days.
    days_allowed: bool,
}

/// The automatic reply dialog's state.
pub(super) struct AutoReplyDialogs {
    dialog: ModalState,
    editing: Option<Editing>,
    enabled: bool,
    first_day: Entity<TextInput>,
    last_day: Entity<TextInput>,
    subject: Entity<TextInput>,
    message: Entity<TextInput>,
    /// The problems the last Save found, field by field.
    errors: Vec<(AutoReplyField, String)>,
    /// The account whose change is on its way to the server.
    busy: Option<i64>,
}

impl AutoReplyDialogs {
    pub(super) fn new(window: &mut Window, cx: &mut Context<AccountsSettings>) -> Self {
        let field = |field: AutoReplyField, cx: &mut Context<AccountsSettings>| {
            cx.new(|cx| {
                TextInput::new(cx)
                    .label(field.label())
                    .placeholder(field.placeholder())
            })
        };
        let first_day = field(AutoReplyField::FirstDay, cx);
        let last_day = field(AutoReplyField::LastDay, cx);
        let subject = field(AutoReplyField::Subject, cx);
        let message = cx.new(|cx| {
            TextInput::new(cx)
                .multiline()
                .rows(4, 8)
                .label(AutoReplyField::Message.label())
                .placeholder(AutoReplyField::Message.placeholder())
        });
        // Enter in a one-line field saves, as in the other dialogs.
        for input in [&first_day, &last_day, &subject] {
            cx.subscribe_in(
                input,
                window,
                |this, _, event: &TextInputEvent, window, cx| {
                    if *event == TextInputEvent::Submitted {
                        this.save_auto_reply(window, cx);
                    }
                },
            )
            .detach();
        }
        Self {
            dialog: ModalState::new(cx),
            editing: None,
            enabled: false,
            first_day,
            last_day,
            subject,
            message,
            errors: Vec::new(),
            busy: None,
        }
    }

    fn input(&self, field: AutoReplyField) -> &Entity<TextInput> {
        match field {
            AutoReplyField::FirstDay => &self.first_day,
            AutoReplyField::LastDay => &self.last_day,
            AutoReplyField::Subject => &self.subject,
            AutoReplyField::Message => &self.message,
        }
    }

    fn form(&self, cx: &Context<AccountsSettings>) -> AutoReplyForm {
        let mut form = AutoReplyForm {
            enabled: self.enabled,
            ..AutoReplyForm::default()
        };
        for field in AutoReplyField::ALL {
            form.set_value(field, self.input(field).read(cx).text().to_owned());
        }
        form
    }
}

impl AccountsSettings {
    /// Opens the dialog on `account_id`'s automatic reply, when the
    /// account can have one.
    pub(crate) fn open_auto_reply_editor(
        &mut self,
        account_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((name, original, days_allowed)) = self.cards.iter().find_map(|card| {
            (card.account.id == account_id)
                .then(|| {
                    card.auto_reply.reply().map(|reply| {
                        (
                            card.account.display_name.clone(),
                            reply.clone(),
                            card.auto_reply.days_allowed(),
                        )
                    })
                })
                .flatten()
        }) else {
            return;
        };
        let form = AutoReplyForm::from_reply(&original, &time::system_zone());
        let dialogs = &mut self.auto_reply_dialogs;
        for field in AutoReplyField::ALL {
            let text = form.value(field).to_owned();
            dialogs
                .input(field)
                .update(cx, |input, cx| input.set_text(text, cx));
        }
        dialogs.enabled = form.enabled;
        dialogs.errors.clear();
        dialogs.editing = Some(Editing {
            account_id,
            name,
            original,
            days_allowed,
        });
        let first = dialogs.message.read(cx).focus_handle(cx);
        dialogs.dialog.open_focusing(&first, window, cx);
        cx.notify();
    }

    /// The dialog's switch.
    fn toggle_auto_reply(&mut self, cx: &mut Context<Self>) {
        self.auto_reply_dialogs.enabled = !self.auto_reply_dialogs.enabled;
        cx.notify();
    }

    /// Save: checks the form, then sends what changed to the server on
    /// the sync runtime. Problems keep the dialog open, under their
    /// fields.
    pub(crate) fn save_auto_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dialogs = &mut self.auto_reply_dialogs;
        let Some(editing) = dialogs.editing.as_ref() else {
            return;
        };
        if dialogs.busy.is_some() {
            return;
        }
        let form = dialogs.form(cx);
        let now = time::now();
        let errors = auto_reply::validate_with(&form, time::Date::of(&now), editing.days_allowed);
        if !errors.is_empty() {
            dialogs.errors = errors;
            cx.notify();
            return;
        }
        let change = auto_reply::change(&editing.original, &form, now.time_zone());
        let (account_id, name) = (editing.account_id, editing.name.clone());
        self.close_auto_reply_dialog(window, cx);
        if change.is_empty() {
            cx.emit(SettingsEvent::Status(messages::NOTHING_CHANGED.to_owned()));
            return;
        }
        self.auto_reply_dialogs.busy = Some(account_id);
        let sync = SettingsHost::get(cx).sync_service.clone();
        cx.spawn(async move |this, cx| {
            let result = sync.set_auto_reply_and_wait(account_id, change).await;
            let _ = this.update(cx, |this, cx| {
                this.auto_reply_dialogs.busy = None;
                cx.emit(match result {
                    Ok(reply) => {
                        SettingsEvent::Status(messages::saved(&name, &reply, &time::now()))
                    }
                    Err(error) => {
                        SettingsEvent::Error(messages::refused(&name, &format!("{error:#}")))
                    }
                });
                refresh_workspace(cx);
                this.refresh(cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn close_auto_reply_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dialogs = &mut self.auto_reply_dialogs;
        dialogs.dialog.close(window, cx);
        dialogs.editing = None;
        dialogs.errors.clear();
        cx.notify();
    }

    /// What the card's Automatic replies line says for `account_id`.
    #[cfg(test)]
    pub(crate) fn auto_reply_status(&self, account_id: i64) -> Option<String> {
        self.cards
            .iter()
            .find(|card| card.account.id == account_id)
            .map(|card| auto_reply::status(&card.auto_reply, &time::now()))
    }

    /// Whether the dialog is open.
    #[cfg(test)]
    pub(crate) fn auto_reply_editor_open(&self) -> bool {
        self.auto_reply_dialogs.dialog.is_open()
    }

    /// Whether the dialog's switch is on.
    #[cfg(test)]
    pub(crate) fn auto_reply_enabled(&self) -> bool {
        self.auto_reply_dialogs.enabled
    }

    /// The dialog's input for `field`, for tests to type in.
    #[cfg(test)]
    pub(crate) fn auto_reply_input(&self, field: AutoReplyField) -> Entity<TextInput> {
        self.auto_reply_dialogs.input(field).clone()
    }

    /// The problems the dialog shows.
    #[cfg(test)]
    pub(crate) fn auto_reply_errors(&self) -> Vec<(AutoReplyField, String)> {
        self.auto_reply_dialogs.errors.clone()
    }

    /// The card's Automatic replies group: the state, and Change… when
    /// the account can have them.
    pub(super) fn render_auto_reply(
        &self,
        card: &AccountCard,
        colors: &UiColors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let account_id = card.account.id;
        let now = time::now();
        let status = auto_reply::status(&card.auto_reply, &now);
        let on = card
            .auto_reply
            .reply()
            .is_some_and(|reply| auto_reply::notice(reply, &now).is_some());
        let busy = self.auto_reply_dialogs.busy == Some(account_id);
        div()
            .id(("account-auto-reply", account_id as u64))
            .accessible(Role::Group, HEADING.to_owned())
            .flex()
            .items_center()
            .justify_between()
            .gap(px(SPACE_2))
            .py(px(SPACE_3))
            .border_b_1()
            .border_color(rgb(colors.border))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(SPACE_1))
                    .child(div().type_style(TYPE_BODY_STRONG).child(HEADING))
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "auto-reply-status-{account_id}"
                            )))
                            .debug_selector(move || format!("auto-reply-status-{account_id}"))
                            .type_style(if on { TYPE_BODY } else { TYPE_CAPTION })
                            .text_color(rgb(if on { colors.foreground } else { colors.muted }))
                            .child(status),
                    ),
            )
            .when(card.auto_reply.can_change(), |this| {
                this.child(
                    div()
                        .flex_none()
                        .debug_selector(move || format!("auto-reply-edit-{account_id}"))
                        .child(
                            Button::new(("auto-reply-edit", account_id as u64), "Change\u{2026}")
                                .size(ButtonSize::Small)
                                .disabled(busy)
                                .tooltip(format!(
                                    "Change the automatic replies of {}",
                                    card.account.display_name
                                ))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_auto_reply_editor(account_id, window, cx)
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    /// The dialog, while it is open.
    pub(super) fn render_auto_reply_dialog(
        &self,
        colors: &UiColors,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialogs = &self.auto_reply_dialogs;
        if !dialogs.dialog.is_open() {
            return None;
        }
        let editing = dialogs.editing.as_ref()?;
        let field = |field: AutoReplyField| {
            let error = dialogs
                .errors
                .iter()
                .find(|(errored, _)| *errored == field)
                .map(|(_, error)| error.clone());
            input_card(field.label(), dialogs.input(field), colors)
                .debug_selector(move || format!("auto-reply-field-{field:?}"))
                .when_some(error, |this, error| {
                    let text = SharedString::from(format!("{}: {error}", field.label()));
                    this.child(
                        div()
                            .id(SharedString::from(format!("auto-reply-error-{field:?}")))
                            .debug_selector(move || format!("auto-reply-error-{field:?}"))
                            .accessible(Role::Alert, text.clone())
                            .aria_value(text)
                            .type_style(TYPE_CAPTION)
                            .text_color(rgb(colors.danger))
                            .child(error),
                    )
                })
        };
        let enabled = dialogs.enabled;
        let switch = div().debug_selector(|| "auto-reply-enabled".into()).child(
            Button::new("auto-reply-enabled", ENABLED_LABEL)
                .role(Role::CheckBox)
                .icon(if enabled { "check" } else { "square" })
                .selected(enabled)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_reply(cx))),
        );
        let html_note = editing.original.html_body.is_some().then(|| {
            div()
                .debug_selector(|| "auto-reply-html-note".into())
                .type_style(TYPE_CAPTION)
                .text_color(rgb(colors.muted))
                .child(HTML_NOTE)
        });
        Some(
            Modal::new("auto-reply-dialog", dialogs.dialog.focus_handle())
                .title(format!("{HEADING} for {}", editing.name))
                .description(DESCRIPTION)
                .width(px(DIALOG_WIDTH))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(SPACE_3))
                        .child(div().flex().child(switch))
                        .child(
                            div()
                                .flex()
                                .gap(px(SPACE_3))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(field(AutoReplyField::FirstDay)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(field(AutoReplyField::LastDay)),
                                ),
                        )
                        .child(field(AutoReplyField::Subject))
                        .child(field(AutoReplyField::Message))
                        .children(html_note),
                )
                .footer(div().debug_selector(|| "auto-reply-cancel".into()).child(
                    Button::new("auto-reply-cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.close_auto_reply_dialog(window, cx)),
                    ),
                ))
                .footer(
                    div().debug_selector(|| "auto-reply-save".into()).child(
                        Button::new("auto-reply-save", "Save")
                            .primary()
                            .disabled(dialogs.busy.is_some())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_auto_reply(window, cx)),
                            ),
                    ),
                )
                .on_dismiss(
                    cx.listener(|this, _, window, cx| this.close_auto_reply_dialog(window, cx)),
                )
                .into_any_element(),
        )
    }
}
