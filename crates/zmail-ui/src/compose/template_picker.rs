//! `TemplatePicker`: compose's Insert Template list (#138), a search
//! field over the templates in a dialog, with Save as Template and Manage
//! Templates after them.
//!
//! Typing filters the templates by name with the palette's fuzzy matcher,
//! Up and Down move the highlight through them and the two rows after
//! them, Enter or a click picks, and Escape or a click outside closes the
//! dialog (its [`Modal`](crate::components::Modal)). Picking emits
//! [`TemplatePickerEvent`]; the compose view closes the dialog and acts.

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    Render, Role, SharedString, Subscription, Window, div, prelude::*, px, rgb,
};
use zmail_actions::templates::NO_TEMPLATES_TO_INSERT;
use zmail_core::fuzzy::fuzzy_match;
use zmail_store::MessageTemplate;

use crate::a11y::{
    AccessibleExt, Politeness, announcement_key, highlight_announcement, live_region,
};
use crate::components::actions::{MENU_CONTEXT, SelectNext, SelectPrevious};
use crate::components::menu::MENU_ITEM_HEIGHT;
use crate::components::{ComponentTheme, HitTargetExt, TextInput, TextInputEvent};
use crate::styles::{
    ICON_SIZE_SM, RADIUS_SM, SPACE_1, SPACE_2, TYPE_BODY, TYPE_CAPTION, TextScale, TypeStyleExt,
};
use crate::widgets::{EllipsisExt, icon};

/// Widest a template's name gets before it is cut short, so its detail
/// still shows.
const NAME_MAX_WIDTH: f32 = 220.0;

/// The most template rows shown before the list scrolls.
const VISIBLE_ROWS: f32 = 8.0;

/// The row after the templates that saves the draft as one.
pub(crate) const SAVE_AS_TEMPLATE: &str = "Save as Template…";
/// The row that opens Settings → Templates.
pub(crate) const MANAGE_TEMPLATES: &str = "Manage Templates…";

/// What the picker reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TemplatePickerEvent {
    /// Insert this template.
    Insert(i64),
    /// Save the open draft as a template.
    SaveAsTemplate,
    /// Open Settings → Templates.
    Manage,
}

/// A row of the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// Index into the templates.
    Template(usize),
    SaveAsTemplate,
    Manage,
}

/// A searchable list of the templates.
pub(crate) struct TemplatePicker {
    focus_handle: FocusHandle,
    query: Entity<TextInput>,
    templates: Vec<MessageTemplate>,
    /// The rows shown: the matching templates, then the two commands.
    rows: Vec<Row>,
    /// Index into `rows`.
    highlighted: usize,
    _subscription: Subscription,
}

impl EventEmitter<TemplatePickerEvent> for TemplatePicker {}

impl Focusable for TemplatePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.query.focus_handle(cx)
    }
}

impl TemplatePicker {
    /// A picker over `templates` (in name order), with focus in its search
    /// field once the dialog opens on it.
    pub(crate) fn new(templates: Vec<MessageTemplate>, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| {
            TextInput::new(cx)
                .compact()
                .leading_icon("search")
                .label("Find a template")
                .placeholder("Insert template…")
        });
        let subscription = cx.subscribe(
            &query,
            |picker, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Changed => picker.refilter(cx),
                TextInputEvent::Submitted => picker.pick(picker.highlighted, cx),
            },
        );
        let mut picker = Self {
            focus_handle: cx.focus_handle(),
            query,
            templates,
            rows: Vec::new(),
            highlighted: 0,
            _subscription: subscription,
        };
        picker.rows = picker.rows_for("");
        picker
    }

    /// The search field.
    pub(crate) fn query(&self) -> &Entity<TextInput> {
        &self.query
    }

    /// What each row says, in order (the commands as their labels).
    #[cfg(test)]
    pub(crate) fn row_labels(&self) -> Vec<String> {
        self.rows.iter().map(|row| self.label(*row)).collect()
    }

    fn label(&self, row: Row) -> String {
        match row {
            Row::Template(index) => self.templates[index].name.clone(),
            Row::SaveAsTemplate => SAVE_AS_TEMPLATE.to_owned(),
            Row::Manage => MANAGE_TEMPLATES.to_owned(),
        }
    }

    /// The matching templates, best first (name order among equals), then
    /// the two commands.
    fn rows_for(&self, query: &str) -> Vec<Row> {
        let mut matches: Vec<(i32, usize)> = self
            .templates
            .iter()
            .enumerate()
            .filter_map(|(index, template)| {
                fuzzy_match(query, &template.name).map(|found| (found.score, index))
            })
            .collect();
        matches.sort_by(|left, right| right.0.cmp(&left.0).then(left.1.cmp(&right.1)));
        matches
            .into_iter()
            .map(|(_, index)| Row::Template(index))
            .chain([Row::SaveAsTemplate, Row::Manage])
            .collect()
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).text().to_owned();
        self.rows = self.rows_for(&query);
        self.highlighted = 0;
        cx.notify();
    }

    fn pick(&mut self, position: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(position) else {
            return;
        };
        cx.emit(match *row {
            Row::Template(index) => TemplatePickerEvent::Insert(self.templates[index].id),
            Row::SaveAsTemplate => TemplatePickerEvent::SaveAsTemplate,
            Row::Manage => TemplatePickerEvent::Manage,
        });
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.highlighted = (self.highlighted + 1) % self.rows.len();
        cx.notify();
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.highlighted = (self.highlighted + self.rows.len() - 1) % self.rows.len();
        cx.notify();
    }
}

/// What a template's row shows after its name: its subject, else the
/// first line of its text.
fn detail(template: &MessageTemplate) -> String {
    let subject = template.subject.trim();
    if subject.is_empty() {
        template
            .body
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .to_owned()
    } else {
        subject.to_owned()
    }
}

impl Render for TemplatePicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = ComponentTheme::get(cx).colors;
        let row_height = TextScale::get(cx).fit(MENU_ITEM_HEIGHT, TYPE_BODY);
        let render_row = |position: usize, row: Row, cx: &mut Context<Self>| {
            let highlighted = position == self.highlighted;
            let (background, foreground, muted) = if highlighted {
                (
                    Some(colors.selection_background),
                    colors.selection_foreground,
                    colors.selection_foreground,
                )
            } else {
                (None, colors.foreground, colors.muted)
            };
            let (name, detail, icon_name) = match row {
                Row::Template(index) => {
                    let template = &self.templates[index];
                    (template.name.clone(), Some(detail(template)), "file-text")
                }
                Row::SaveAsTemplate => (SAVE_AS_TEMPLATE.to_owned(), None, "save"),
                Row::Manage => (MANAGE_TEMPLATES.to_owned(), None, "settings"),
            };
            let spoken = match detail.as_deref().filter(|detail| !detail.is_empty()) {
                Some(detail) => format!("{name}, {detail}"),
                None => name.clone(),
            };
            div()
                .id(("template-picker-row", position))
                .hit_target(move || format!("template-picker-{position}"))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(SPACE_2))
                .min_h(row_height)
                .px(px(SPACE_2))
                .rounded(px(RADIUS_SM))
                .type_style(TYPE_BODY)
                .accessible(Role::MenuItem, SharedString::from(spoken))
                .aria_selected(highlighted)
                .cursor_pointer()
                .when_some(background, |this, background| this.bg(rgb(background)))
                .text_color(rgb(foreground))
                .on_hover(cx.listener(move |picker, hovered: &bool, _, cx| {
                    if *hovered && picker.highlighted != position {
                        picker.highlighted = position;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |picker, _, _, cx| picker.pick(position, cx)))
                .child(icon(icon_name, ICON_SIZE_SM, muted))
                // A command's label takes the row; a template's name leaves
                // room for its detail.
                .child(if detail.is_some() {
                    div()
                        .flex_none()
                        .max_w(px(NAME_MAX_WIDTH))
                        .ellipsis()
                        .child(name)
                } else {
                    div().flex_1().min_w_0().ellipsis().child(name)
                })
                .when_some(detail, |this, detail| {
                    this.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .type_style(TYPE_CAPTION)
                            .text_color(rgb(muted))
                            .ellipsis()
                            .child(detail),
                    )
                })
        };
        let template_rows = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row, Row::Template(_)))
            .map(|(position, row)| render_row(position, *row, cx).into_any_element())
            .collect::<Vec<_>>();
        let command_rows = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !matches!(row, Row::Template(_)))
            .map(|(position, row)| render_row(position, *row, cx).into_any_element())
            .collect::<Vec<_>>();
        let empty = template_rows.is_empty();
        let highlight = highlight_announcement(
            &self
                .rows
                .get(self.highlighted)
                .map(|row| self.label(*row))
                .unwrap_or_default(),
            self.highlighted,
            self.rows.len(),
        );
        let note = if self.templates.is_empty() {
            NO_TEMPLATES_TO_INSERT
        } else {
            "No template matches"
        };

        div()
            .id("template-picker")
            .track_focus(&self.focus_handle)
            .accessible(Role::Menu, "Insert template")
            .relative()
            .key_context(MENU_CONTEXT)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .flex()
            .flex_col()
            .p(px(SPACE_1))
            .gap(px(SPACE_1))
            .child(live_region(
                ("template-picker-highlight", announcement_key(&highlight)),
                highlight,
                Politeness::Polite,
            ))
            .child(self.query.clone())
            .child(
                div()
                    .id("template-picker-templates")
                    .accessible(Role::Group, "Templates")
                    .flex()
                    .flex_col()
                    .max_h(row_height * VISIBLE_ROWS)
                    .overflow_y_scroll()
                    .children(template_rows),
            )
            .when(empty, |this| {
                this.child(
                    div()
                        .debug_selector(|| "template-picker-empty".into())
                        .px(px(SPACE_2))
                        .py(px(SPACE_1))
                        .type_style(TYPE_BODY)
                        .text_color(rgb(colors.muted))
                        .child(note),
                )
            })
            .child(
                div()
                    .pt(px(SPACE_1))
                    .border_t_1()
                    .border_color(rgb(colors.border))
                    .flex()
                    .flex_col()
                    .children(command_rows),
            )
    }
}
