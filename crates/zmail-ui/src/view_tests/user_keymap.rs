//! The user's keymap file (#470): `keymap.json` beside the store, read
//! when the window opens, rebinding keys on top of the bundled keymap; a
//! file that fails a check is ignored as a whole and says why.

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use zmail_store::LocalStore;

use super::{Harness, Setup, focus, keys, mailbox_of, open_workspace_with, search_input, text};
use crate::command_palette::CommandPalette;
use crate::keymap::{USER_KEYMAP_FILE, UserKeymap};
use crate::{InitialView, WorkspaceView};

/// Opens the workspace with `source` as the keymap file beside the store,
/// as a launch with that file would.
fn open_with_keymap_file<'a>(
    cx: &'a mut TestAppContext,
    source: &'static str,
) -> (Entity<WorkspaceView>, &'a mut VisualTestContext, Harness) {
    open_workspace_with(
        cx,
        Setup::Mail,
        |_| InitialView::Inbox,
        move |store: &LocalStore| {
            let folder = store.path().parent().expect("the store has a folder");
            std::fs::write(folder.join(USER_KEYMAP_FILE), source).expect("the file is written");
        },
    )
}

fn palette(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> Entity<CommandPalette> {
    keys("secondary-k", cx);
    cx.read_entity(view, |view, _| {
        view.command_palette
            .as_ref()
            .map(|open| open.palette().clone())
    })
    .expect("Secondary+K opens the palette")
}

fn secondary(keys: &str) -> String {
    let secondary = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    keys.replace("secondary", secondary)
}

#[gpui::test]
fn the_keymap_file_rebinds_keys_in_the_window(cx: &mut TestAppContext) {
    let (view, cx, harness) = open_with_keymap_file(
        cx,
        r#"[
            { "context": "MessageList && !TextInput", "bindings": { "x": "zmail::Archive" } },
            { "context": "MessageList || Reader", "bindings": { "secondary-shift-y": "zmail::ToggleFlag" } }
        ]"#,
    );
    let first = harness.threads[0];

    keys("x", cx);
    assert_eq!(
        mailbox_of(&harness, first),
        harness.archive_id,
        "x archives in the list"
    );
    keys("secondary-z", cx);
    assert_eq!(mailbox_of(&harness, first), harness.inbox_id);

    // The plain key types in the search field rather than archiving.
    let search = search_input(&view, cx);
    focus(&search, cx);
    keys("x", cx);
    assert_eq!(text(&search, cx), "x");
    assert_eq!(mailbox_of(&harness, first), harness.inbox_id);
    keys("escape", cx);

    // The palette shows the user's chord, and the bundled chord where the
    // user's key is a plain one.
    let palette = palette(&view, cx);
    let shortcut = |label: &str, cx: &mut VisualTestContext| {
        cx.read_entity(&palette, |palette, _| palette.shortcut_for(label))
    };
    assert_eq!(
        shortcut("Flag / Unflag", cx).as_deref(),
        Some(secondary("secondary-shift-y").as_str())
    );
    assert_eq!(
        shortcut("Archive", cx).as_deref(),
        Some(secondary("secondary-e").as_str())
    );
}

#[gpui::test]
fn a_broken_keymap_file_is_ignored_and_says_why(cx: &mut TestAppContext) {
    let (_view, cx, harness) = open_with_keymap_file(
        cx,
        r#"[
            { "context": "MessageList && !TextInput", "bindings": { "x": "zmail::Archive" } },
            { "context": "Sidebar", "bindings": { "secondary-shift-y": "zmail::Nope" } }
        ]"#,
    );
    let first = harness.threads[0];

    // The window opened, and nothing of the file applies.
    keys("x", cx);
    assert_eq!(mailbox_of(&harness, first), harness.inbox_id);
    let (notice, summary) = cx.update(|_, cx| {
        let user = UserKeymap::get(cx).expect("the file was read");
        (user.notice(), user.summary())
    });
    let notice = notice.expect("the window says why");
    assert!(notice.contains("zmail::Nope"), "{notice}");
    let summary = summary.expect("Settings says why");
    assert!(summary.contains("zmail::Nope"), "{summary}");
    assert!(summary.contains("restart Zmail"), "{summary}");
}

#[gpui::test]
fn null_in_the_keymap_file_removes_keys_in_the_window(cx: &mut TestAppContext) {
    let (_view, cx, harness) = open_with_keymap_file(
        cx,
        r#"[
            { "context": "MessageList || Reader", "bindings": { "delete": null, "backspace": "zed::NoAction" } }
        ]"#,
    );
    let first = harness.threads[0];

    // Delete and Backspace no longer delete in the list.
    keys("delete", cx);
    keys("backspace", cx);
    assert_eq!(mailbox_of(&harness, first), harness.inbox_id);

    // Delete's chord still does.
    keys("secondary-backspace", cx);
    assert_eq!(mailbox_of(&harness, first), harness.trash_id);
    let notice = cx.update(|_, cx| UserKeymap::get(cx).and_then(UserKeymap::notice));
    assert_eq!(notice, None, "the file is used");
}

#[gpui::test]
fn a_keymap_file_that_removes_an_only_key_is_ignored_and_says_why(cx: &mut TestAppContext) {
    let (_view, cx, harness) = open_with_keymap_file(
        cx,
        r#"[
            { "context": "MessageList || Reader", "bindings": { "secondary-e": null, "delete": null } }
        ]"#,
    );
    let first = harness.threads[0];

    // Nothing of the file applies: Delete still deletes.
    keys("delete", cx);
    assert_eq!(mailbox_of(&harness, first), harness.trash_id);
    let (notice, summary) = cx.update(|_, cx| {
        let user = UserKeymap::get(cx).expect("the file was read");
        (user.notice(), user.summary())
    });
    let notice = notice.expect("the window says why");
    assert!(
        notice.contains("it removes")
            && notice
                .contains("the only key of zmail::Archive; bind zmail::Archive to another key"),
        "{notice}"
    );
    let summary = summary.expect("Settings says why");
    assert!(
        summary.contains("the only key of zmail::Archive"),
        "{summary}"
    );
}
