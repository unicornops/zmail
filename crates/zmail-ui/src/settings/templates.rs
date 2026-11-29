//! Settings → Templates (#138): the templates compose's Insert Template
//! offers, with New Template…, and Edit… and Delete… on each.
//!
//! Edit… opens a dialog on the name (renaming it), the subject and the
//! multi-line text; New Template… opens it empty. Delete… asks first, with
//! Cancel focused. The fields, checks and wording are
//! `zmail_actions::templates`', which the compose window's Save as
//! Template uses too. Templates are kept in the encrypted store on this
//! device; nothing sends them to a server.

use gpui::{
    AnyElement, AppContext as _, Context, Entity, FocusHandle, Focusable as _, IntoElement, Render,
    Role, SharedString, Subscription, Window, div, prelude::*, px, rgb,
};
use zmail_actions::templates::{
    self, NO_TEMPLATES, STORED_ON_THIS_DEVICE, TemplateField, messages,
};
use zmail_store::{MessageTemplate, TemplateFields};

use super::{SettingsEvent, SettingsHost, section_heading};
use crate::a11y::AccessibleExt;
use crate::components::{
    Button, ButtonSize, ComponentTheme, Modal, ModalState, TextInput, TextInputEvent,
};
use crate::styles::{
    SPACE_1, SPACE_2, SPACE_3, TYPE_BODY, TYPE_BODY_STRONG, TYPE_CAPTION, TypeStyleExt, UiColors,
};
use crate::widgets::{EllipsisExt, input_card};

/// Width of the template dialog.
const DIALOG_WIDTH: f32 = 520.0;

/// What the dialog is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TemplateEditing {
    /// Adding a template.
    New,
    /// Editing this template.
    Edit(i64),
}

/// The Templates section.
pub(crate) struct TemplatesSettings {
    templates: Vec<MessageTemplate>,
    dialog: ModalState,
    editing: Option<TemplateEditing>,
    name: Entity<TextInput>,
    subject: Entity<TextInput>,
    body: Entity<TextInput>,
    /// The problems the last Save found, field by field.
    errors: Vec<(TemplateField, String)>,
    delete: ModalState,
    deleting: Option<MessageTemplate>,
    delete_cancel: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl TemplatesSettings {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let line = |field: TemplateField, cx: &mut Context<Self>| {
            cx.new(|cx| {
                TextInput::new(cx)
                    .label(field.label())
                    .placeholder(field.placeholder())
            })
        };
        let name = line(TemplateField::Name, cx);
        let subject = line(TemplateField::Subject, cx);
        let body = cx.new(|cx| {
            TextInput::new(cx)
                .multiline()
                .rows(6, 14)
                .label(TemplateField::Body.label())
                .placeholder(TemplateField::Body.placeholder())
        });
        // Enter in a one-line field saves, as in the other dialogs.
        let subscriptions = [&name, &subject]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(
                    input,
                    window,
                    |this, _, event: &TextInputEvent, window, cx| {
                        if *event == TextInputEvent::Submitted {
                            this.save(window, cx);
                        }
                    },
                )
            })
            .collect();
        let mut this = Self {
            templates: Vec::new(),
            dialog: ModalState::new(cx),
            editing: None,
            name,
            subject,
            body,
            errors: Vec::new(),
            delete: ModalState::new(cx),
            deleting: None,
            delete_cancel: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.refresh(cx);
        this
    }

    /// Re-read the templates: compose's Save as Template adds them.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        match SettingsHost::get(cx).store.list_templates() {
            Ok(templates) => {
                if templates != self.templates {
                    self.templates = templates;
                    cx.notify();
                }
            }
            Err(error) => cx.emit(SettingsEvent::Error(format!(
                "Could not load the templates: {error:#}"
            ))),
        }
    }

    /// The templates listed, for tests.
    #[cfg(test)]
    pub(crate) fn templates(&self) -> &[MessageTemplate] {
        &self.templates
    }

    /// The dialog's input for `field`, for tests to type into.
    #[cfg(test)]
    pub(crate) fn input(&self, field: TemplateField) -> Entity<TextInput> {
        self.field_input(field).clone()
    }

    /// What the dialog is doing, while it is open.
    #[cfg(test)]
    pub(crate) fn editing(&self) -> Option<TemplateEditing> {
        self.editing.filter(|_| self.dialog.is_open())
    }

    /// The problems the last Save found.
    #[cfg(test)]
    pub(crate) fn errors(&self) -> &[(TemplateField, String)] {
        &self.errors
    }

    /// The template the delete confirmation is about, while it shows, and
    /// whether its Cancel has focus.
    #[cfg(test)]
    pub(crate) fn deleting(&self, window: &Window) -> Option<(String, bool)> {
        self.deleting
            .as_ref()
            .filter(|_| self.delete.is_open())
            .map(|template| (template.name.clone(), self.delete_cancel.is_focused(window)))
    }

    fn field_input(&self, field: TemplateField) -> &Entity<TextInput> {
        match field {
            TemplateField::Name => &self.name,
            TemplateField::Subject => &self.subject,
            TemplateField::Body => &self.body,
        }
    }

    /// Opens the dialog on template `template_id`, or empty for a new one,
    /// with focus on the name.
    pub(crate) fn open_editor(
        &mut self,
        template_id: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (editing, fields) = match template_id {
            Some(id) => {
                let Some(template) = self.templates.iter().find(|template| template.id == id)
                else {
                    return;
                };
                (
                    TemplateEditing::Edit(id),
                    TemplateFields {
                        name: template.name.clone(),
                        subject: template.subject.clone(),
                        body: template.body.clone(),
                    },
                )
            }
            None => (TemplateEditing::New, TemplateFields::default()),
        };
        for (field, text) in [
            (TemplateField::Name, fields.name),
            (TemplateField::Subject, fields.subject),
            (TemplateField::Body, fields.body),
        ] {
            self.field_input(field)
                .update(cx, |input, cx| input.set_text(text, cx));
        }
        self.errors.clear();
        self.editing = Some(editing);
        let first = self.name.read(cx).focus_handle(cx);
        self.dialog.open_focusing(&first, window, cx);
        cx.notify();
    }

    fn close_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog.close(window, cx);
        self.editing = None;
        self.errors.clear();
        cx.notify();
    }

    /// Save: stores the template unless the form has problems, which stay
    /// in the dialog under their fields.
    pub(crate) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.editing else {
            return;
        };
        let fields = TemplateFields {
            name: self.name.read(cx).text().to_owned(),
            subject: self.subject.read(cx).text().to_owned(),
            body: self.body.read(cx).text().to_owned(),
        };
        let edited = match editing {
            TemplateEditing::Edit(id) => Some(id),
            TemplateEditing::New => None,
        };
        let errors = templates::validate(&fields, &self.templates, edited);
        if !errors.is_empty() {
            self.errors = errors;
            cx.notify();
            return;
        }
        let store = SettingsHost::get(cx).store.clone();
        let saved = match edited {
            Some(id) => store.update_template(id, &fields),
            None => store.create_template(&fields).map(|_| ()),
        };
        match saved {
            Ok(()) => {
                let name = fields.name.trim();
                cx.emit(SettingsEvent::Status(if edited.is_some() {
                    messages::saved(name)
                } else {
                    messages::added(name)
                }));
                self.close_editor(window, cx);
                self.refresh(cx);
            }
            Err(error) => cx.emit(SettingsEvent::Error(format!("Could not save: {error:#}"))),
        }
    }

    /// Delete…: asks first, with Cancel focused.
    pub(crate) fn confirm_delete(
        &mut self,
        template_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(template) = self
            .templates
            .iter()
            .find(|template| template.id == template_id)
            .cloned()
        else {
            return;
        };
        self.deleting = Some(template);
        let cancel = self.delete_cancel.clone();
        self.delete.open_focusing(&cancel, window, cx);
        cx.notify();
    }

    fn close_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.delete.close(window, cx);
        self.deleting = None;
        cx.notify();
    }

    /// Delete in the confirmation.
    pub(crate) fn delete_confirmed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(template) = self.deleting.clone() else {
            return;
        };
        self.close_delete(window, cx);
        match SettingsHost::get(cx).store.delete_template(template.id) {
            Ok(_) => cx.emit(SettingsEvent::Status(messages::deleted(&template.name))),
            Err(error) => cx.emit(SettingsEvent::Error(format!(
                "Could not delete {}: {error:#}",
                template.name
            ))),
        }
        self.refresh(cx);
    }

    fn render_list(&self, colors: &UiColors, cx: &mut Context<Self>) -> AnyElement {
        if self.templates.is_empty() {
            return div()
                .debug_selector(|| "templates-empty".to_owned())
                .py(px(SPACE_3))
                .type_style(TYPE_BODY)
                .text_color(rgb(colors.muted))
                .child(NO_TEMPLATES)
                .into_any_element();
        }
        let rows = self.templates.iter().map(|template| {
            let id = template.id;
            let name = template.name.clone();
            let detail = if template.subject.trim().is_empty() {
                template
                    .body
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .unwrap_or_default()
                    .to_owned()
            } else {
                format!("Subject: {}", template.subject.trim())
            };
            let spoken = if detail.is_empty() {
                name.clone()
            } else {
                format!("{name}, {detail}")
            };
            div()
                .id(("template", id as u64))
                .accessible(Role::ListItem, spoken)
                .flex()
                .items_center()
                .gap(px(SPACE_2))
                .py(px(SPACE_2))
                .border_b_1()
                .border_color(rgb(colors.border))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(SPACE_1))
                        .child(
                            div()
                                .type_style(TYPE_BODY_STRONG)
                                .ellipsis()
                                .child(name.clone()),
                        )
                        .when(!detail.is_empty(), |this| {
                            this.child(
                                div()
                                    .type_style(TYPE_CAPTION)
                                    .text_color(rgb(colors.muted))
                                    .ellipsis()
                                    .child(detail),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_none()
                        .debug_selector(move || format!("template-edit-{id}"))
                        .child(
                            Button::new(("template-edit", id as u64), "Edit…")
                                .size(ButtonSize::Small)
                                .tooltip(SharedString::from(format!("Edit {name}")))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_editor(Some(id), window, cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .debug_selector(move || format!("template-delete-{id}"))
                        .child(
                            Button::new(("template-delete", id as u64), "Delete…")
                                .size(ButtonSize::Small)
                                .tooltip(SharedString::from(format!("Delete {}", template.name)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_delete(id, window, cx)
                                })),
                        ),
                )
                .into_any_element()
        });
        div()
            .id("templates")
            .accessible(Role::List, "Templates")
            .flex()
            .flex_col()
            .children(rows)
            .into_any_element()
    }

    fn render_editor(&self, colors: &UiColors, cx: &mut Context<Self>) -> Option<AnyElement> {
        let editing = self.editing.filter(|_| self.dialog.is_open())?;
        let title = match editing {
            TemplateEditing::New => "New template".to_owned(),
            TemplateEditing::Edit(id) => format!(
                "Edit {}",
                self.templates
                    .iter()
                    .find(|template| template.id == id)
                    .map(|template| template.name.as_str())
                    .unwrap_or("template")
            ),
        };
        let field = |field: TemplateField| {
            let error = self
                .errors
                .iter()
                .find(|(errored, _)| *errored == field)
                .map(|(_, error)| error.clone());
            input_card(field.label(), self.field_input(field), colors)
                .debug_selector(move || format!("template-field-{field:?}"))
                .when_some(error, |this, error| {
                    let text = SharedString::from(format!("{}: {error}", field.label()));
                    this.child(
                        div()
                            .id(SharedString::from(format!("template-error-{field:?}")))
                            .debug_selector(move || format!("template-error-{field:?}"))
                            .accessible(Role::Alert, text.clone())
                            .aria_value(text)
                            .type_style(TYPE_CAPTION)
                            .text_color(rgb(colors.danger))
                            .child(error),
                    )
                })
        };
        Some(
            Modal::new("template-dialog", self.dialog.focus_handle())
                .title(title)
                .description(
                    "Insert Template in a message you are writing puts the text in at the \
                     cursor. The subject is used only when the message has none.",
                )
                .width(px(DIALOG_WIDTH))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(SPACE_3))
                        .children(TemplateField::ALL.map(field)),
                )
                .footer(
                    div().debug_selector(|| "template-cancel".into()).child(
                        Button::new("template-cancel", "Cancel").on_click(
                            cx.listener(|this, _, window, cx| this.close_editor(window, cx)),
                        ),
                    ),
                )
                .footer(
                    div().debug_selector(|| "template-save".into()).child(
                        Button::new("template-save", "Save")
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
                )
                .on_dismiss(cx.listener(|this, _, window, cx| this.close_editor(window, cx)))
                .into_any_element(),
        )
    }

    fn render_delete(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let template = self.deleting.as_ref().filter(|_| self.delete.is_open())?;
        Some(
            Modal::new("template-delete-dialog", self.delete.focus_handle())
                .title(messages::delete_title(&template.name))
                .description(messages::DELETE_TEXT)
                .footer(
                    div()
                        .debug_selector(|| "template-delete-cancel".into())
                        .child(
                            Button::new("template-delete-cancel", "Cancel")
                                .track_focus(&self.delete_cancel)
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.close_delete(window, cx)
                                    }),
                                ),
                        ),
                )
                .footer(
                    div()
                        .debug_selector(|| "template-delete-confirm".into())
                        .child(
                            Button::new("template-delete-confirm", "Delete Template")
                                .danger()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.delete_confirmed(window, cx)
                                })),
                        ),
                )
                .on_dismiss(cx.listener(|this, _, window, cx| this.close_delete(window, cx)))
                .into_any_element(),
        )
    }
}

impl Render for TemplatesSettings {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = ComponentTheme::get(cx).colors;
        div()
            .flex()
            .flex_col()
            .child(section_heading("Templates"))
            .child(
                div()
                    .pb(px(SPACE_3))
                    .type_style(TYPE_CAPTION)
                    .text_color(rgb(colors.muted))
                    .child(STORED_ON_THIS_DEVICE),
            )
            .child(
                div().flex().pb(px(SPACE_2)).child(
                    div().debug_selector(|| "template-new".into()).child(
                        Button::new("template-new", "New Template…")
                            .icon("plus")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_editor(None, window, cx)
                            })),
                    ),
                ),
            )
            .child(self.render_list(&colors, cx))
            .children(self.render_editor(&colors, cx))
            .children(self.render_delete(cx))
    }
}
