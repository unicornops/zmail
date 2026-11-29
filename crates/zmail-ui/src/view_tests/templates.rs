//! Templates (#138): Insert Template in compose (the picker, the
//! keyboard, the palette), Save as Template, and Settings → Templates.

use gpui::{AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use zmail_actions::templates::TemplateField;
use zmail_store::{LocalStore, TemplateFields};

use super::compose::{new_draft, state};
use super::settings::settings_window;
use super::{Setup, click, click_on, cursor, focus, inline_reply, keys, open_workspace, text};
use crate::actions::{InsertTemplate, SaveAsTemplate};
use crate::compose::ComposeView;
use crate::compose::template_picker::TemplatePicker;
use crate::settings::{self, SettingsSection, TemplateEditing};

fn add_template(store: &LocalStore, name: &str, subject: &str, body: &str) -> i64 {
    store
        .create_template(&TemplateFields {
            name: name.to_owned(),
            subject: subject.to_owned(),
            body: body.to_owned(),
        })
        .expect("the template stores")
}

fn picker(compose: &Entity<ComposeView>, cx: &mut VisualTestContext) -> Entity<TemplatePicker> {
    cx.read_entity(compose, |compose, _| {
        compose
            .template_picker()
            .cloned()
            .expect("the template picker shows")
    })
}

fn picker_shows(compose: &Entity<ComposeView>, cx: &mut VisualTestContext) -> bool {
    cx.read_entity(compose, |compose, _| compose.template_picker().is_some())
}

fn rows(picker: &Entity<TemplatePicker>, cx: &mut VisualTestContext) -> Vec<String> {
    cx.read_entity(picker, |picker, _| picker.row_labels())
}

#[gpui::test]
fn secondary_shift_i_picks_a_template_that_fills_an_empty_draft(cx: &mut TestAppContext) {
    let (view, main, compose, mut w, harness) = new_draft(Setup::Account, cx);
    let w = &mut w;
    add_template(
        &harness.store,
        "Thanks",
        "Your order",
        "Thanks for your order.\n\nSam",
    );
    add_template(&harness.store, "Away", "", "Away until Monday.");

    keys("secondary-shift-i", w);
    let list = picker(&compose, w);
    assert_eq!(
        rows(&list, w),
        ["Away", "Thanks", "Save as Template…", "Manage Templates…"],
        "the templates by name, then the commands"
    );
    let query = w.read_entity(&list, |picker, _| picker.query().clone());
    assert!(
        w.update(|window, cx| query.focus_handle(cx).is_focused(window)),
        "focus is in the search field"
    );

    w.simulate_input("than");
    w.run_until_parked();
    assert_eq!(
        rows(&list, w),
        ["Thanks", "Save as Template…", "Manage Templates…"]
    );
    keys("enter", w);
    assert!(!picker_shows(&compose, w), "picking closes the picker");

    let (subject, body) = state(&compose, w, |compose, _| {
        (compose.subject.clone(), compose.body.clone())
    });
    assert_eq!(text(&body, w), "Thanks for your order.\n\nSam");
    assert_eq!(cursor(&body, w), "Thanks for your order.\n\nSam".len());
    assert_eq!(
        text(&subject, w),
        "Your order",
        "the empty subject is filled"
    );
    assert!(
        w.update(|window, cx| body.focus_handle(cx).is_focused(window)),
        "focus is back in the body"
    );

    // One undoable edit.
    keys(
        if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        },
        w,
    );
    assert_eq!(text(&body, w), "");
    let _ = (view, main);
}

#[gpui::test]
fn a_template_goes_in_at_the_cursor_and_a_subject_stays(cx: &mut TestAppContext) {
    let (_view, _main, compose, mut w, harness) = new_draft(Setup::Account, cx);
    let w = &mut w;
    let thanks = add_template(&harness.store, "Thanks", "Your order", "Thanks!");
    let (subject, body) = state(&compose, w, |compose, _| {
        (compose.subject.clone(), compose.body.clone())
    });
    w.update(|_, cx| subject.update(cx, |input, cx| input.set_text("Plans", cx)));
    focus(&body, w);
    w.simulate_input("Hi Kai,\n\nSam");
    w.simulate_keystrokes("up");

    w.dispatch_action(InsertTemplate);
    w.run_until_parked();
    click_on("template-picker-0".to_owned(), w);
    assert_eq!(text(&body, w), "Hi Kai,\nThanks!\nSam");
    assert_eq!(text(&subject, w), "Plans");

    // Escape closes the picker without inserting.
    w.dispatch_action(InsertTemplate);
    w.run_until_parked();
    assert!(picker_shows(&compose, w));
    keys("escape", w);
    assert!(!picker_shows(&compose, w));
    assert_eq!(text(&body, w), "Hi Kai,\nThanks!\nSam");
    assert!(harness.store.template(thanks).expect("loads").is_some());
}

#[gpui::test]
fn the_inline_reply_offers_each_template_in_the_palette(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);
    add_template(&harness.store, "Thanks", "Your order", "Thanks!");

    // Not while the list has focus: there is no draft to put it in.
    keys("secondary-k", cx);
    let palette = cx.read_entity(&view, |view, _| {
        view.command_palette
            .as_ref()
            .map(|open| open.palette().clone())
            .expect("the palette opens")
    });
    cx.simulate_input("insert template");
    cx.run_until_parked();
    assert!(
        cx.read_entity(&palette, |palette, _| palette.matching_labels())
            .iter()
            .all(|label| !label.starts_with("Insert Template")),
        "nothing to insert into from the list"
    );
    keys("escape", cx);

    click("reader-footer-reply", cx);
    let reply = inline_reply(&view, cx).expect("an inline reply");
    keys("secondary-k", cx);
    let palette = cx.read_entity(&view, |view, _| {
        view.command_palette
            .as_ref()
            .map(|open| open.palette().clone())
            .expect("the palette opens")
    });
    cx.simulate_input("insert template");
    cx.run_until_parked();
    let labels = cx.read_entity(&palette, |palette, _| palette.matching_labels());
    assert!(
        labels.iter().any(|label| label == "Insert Template…"),
        "{labels:?}"
    );
    assert!(
        labels
            .iter()
            .any(|label| label.starts_with("Insert Template: Thanks")),
        "{labels:?}"
    );
    cx.simulate_input(": thanks");
    cx.run_until_parked();
    keys("enter", cx);

    let (subject, body) = state(&reply, cx, |compose, _| {
        (compose.subject.clone(), compose.body.clone())
    });
    assert_eq!(
        text(&body, cx),
        "Thanks!",
        "the folded reply's text is empty"
    );
    assert_eq!(
        text(&subject, cx),
        "Re: Quarterly report 0",
        "a reply keeps its subject"
    );
}

#[gpui::test]
fn save_as_template_stores_the_text_without_the_quote(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_workspace(cx, Setup::Mail);
    add_template(&harness.store, "Thanks", "", "Thanks!");
    click("reader-footer-reply", cx);
    let reply = inline_reply(&view, cx).expect("an inline reply");
    let body = state(&reply, cx, |compose, _| compose.body.clone());
    focus(&body, cx);
    cx.simulate_input("Sounds good, see you then.");
    cx.run_until_parked();

    cx.dispatch_action(SaveAsTemplate);
    cx.run_until_parked();
    let (name, subject) = cx.read_entity(&reply, |compose, _| {
        let dialog = compose
            .save_template_dialog()
            .expect("Save as Template asks for a name");
        (dialog.name.clone(), dialog.subject.clone())
    });
    assert_eq!(
        text(&name, cx),
        "Quarterly report 0",
        "named after the subject"
    );
    assert_eq!(text(&subject, cx), "Quarterly report 0", "without Re:");
    assert!(
        cx.update(|window, cx| name.focus_handle(cx).is_focused(window)),
        "focus is on the name"
    );

    // A name another template has stays in the dialog with the reason.
    cx.update(|_, cx| name.update(cx, |input, cx| input.set_text("thanks", cx)));
    click("save-template-save", cx);
    let errors = cx.read_entity(&reply, |compose, _| {
        compose
            .save_template_dialog()
            .map(|dialog| dialog.errors.clone())
    });
    assert_eq!(
        errors,
        Some(vec![(
            TemplateField::Name,
            "Another template is already called thanks.".to_owned()
        )])
    );
    assert!(cx.debug_bounds("save-template-error-Name").is_some());

    // Enter in the name saves.
    cx.update(|_, cx| name.update(cx, |input, cx| input.set_text("See you then", cx)));
    focus(&name, cx);
    keys("enter", cx);
    assert!(
        cx.read_entity(&reply, |compose, _| compose
            .save_template_dialog()
            .is_none()),
        "saving closes the dialog"
    );
    let saved = harness
        .store
        .list_templates()
        .expect("the templates load")
        .into_iter()
        .find(|template| template.name == "See you then")
        .expect("the template is stored");
    assert_eq!(saved.subject, "Quarterly report 0");
    assert_eq!(
        saved.body, "Sounds good, see you then.",
        "without the quote"
    );
}

#[gpui::test]
fn settings_templates_adds_edits_renames_and_deletes(cx: &mut TestAppContext) {
    let (_view, cx, harness) = open_workspace(cx, Setup::Account);
    let away = add_template(&harness.store, "Away", "", "Away until Monday.");
    cx.update(|_, cx| settings::open(Some(SettingsSection::Templates), cx));
    cx.run_until_parked();
    let (root, mut w) = settings_window(cx);
    let w = &mut w;
    let section = root.read_with(w, |root, _| root.templates().clone());
    let names = |w: &mut VisualTestContext| {
        section.read_with(w, |section, _| {
            section
                .templates()
                .iter()
                .map(|template| template.name.clone())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(names(w), ["Away"]);
    assert!(w.debug_bounds("settings-nav-templates").is_some());

    // New Template…: an empty name and text are refused, field by field.
    click("template-new", w);
    assert_eq!(
        section.read_with(w, |section, _| section.editing()),
        Some(TemplateEditing::New)
    );
    let input =
        |field, w: &mut VisualTestContext| section.read_with(w, |section, _| section.input(field));
    let name = input(TemplateField::Name, w);
    assert!(
        w.update(|window, cx| name.focus_handle(cx).is_focused(window)),
        "focus is on the name"
    );
    click("template-save", w);
    assert_eq!(
        section.read_with(w, |section, _| section.errors().to_vec()),
        [
            (TemplateField::Name, "Give the template a name.".to_owned()),
            (
                TemplateField::Body,
                "Write the text the template puts in a message.".to_owned()
            ),
        ]
    );
    assert!(w.debug_bounds("template-error-Name").is_some());

    focus(&name, w);
    w.simulate_input("Thanks");
    let body = input(TemplateField::Body, w);
    focus(&body, w);
    w.simulate_input("Thanks for your order.\n\nSam");
    click("template-save", w);
    assert_eq!(section.read_with(w, |section, _| section.editing()), None);
    assert_eq!(names(w), ["Away", "Thanks"]);
    assert!(
        root.read_with(w, |root, cx| root.toast_messages(cx))
            .contains(&"Template Thanks saved.".to_owned())
    );

    // Edit…: rename, with a subject.
    click_on(format!("template-edit-{away}"), w);
    assert_eq!(
        section.read_with(w, |section, _| section.editing()),
        Some(TemplateEditing::Edit(away))
    );
    let name = input(TemplateField::Name, w);
    assert_eq!(text(&name, w), "Away");
    w.update(|_, cx| name.update(cx, |input, cx| input.set_text("Out of office", cx)));
    let subject = input(TemplateField::Subject, w);
    w.update(|_, cx| subject.update(cx, |input, cx| input.set_text("Away", cx)));
    click("template-save", w);
    let renamed = harness.store.template(away).expect("loads").expect("kept");
    assert_eq!(
        (renamed.name.as_str(), renamed.subject.as_str()),
        ("Out of office", "Away")
    );
    assert_eq!(names(w), ["Out of office", "Thanks"]);

    // Delete…: asks first, with Cancel focused; Cancel keeps it.
    click_on(format!("template-delete-{away}"), w);
    let asked = w.update(|window, cx| section.read(cx).deleting(window));
    assert_eq!(asked, Some(("Out of office".to_owned(), true)));
    click("template-delete-cancel", w);
    assert_eq!(names(w), ["Out of office", "Thanks"]);
    click_on(format!("template-delete-{away}"), w);
    click("template-delete-confirm", w);
    assert_eq!(names(w), ["Thanks"]);
    assert_eq!(harness.store.template(away).expect("loads"), None);
}

#[gpui::test]
fn without_templates_the_picker_says_how_to_make_one(cx: &mut TestAppContext) {
    let (_view, _main, compose, mut w, _harness) = new_draft(Setup::Account, cx);
    let w = &mut w;
    w.dispatch_action(InsertTemplate);
    w.run_until_parked();
    let list = picker(&compose, w);
    assert_eq!(rows(&list, w), ["Save as Template…", "Manage Templates…"]);
    assert!(w.debug_bounds("template-picker-empty").is_some());
    // Down then Enter: Manage Templates… (Settings opens when the main
    // window has installed it; here the picker just closes).
    keys("down enter", w);
    assert!(!picker_shows(&compose, w));
}
