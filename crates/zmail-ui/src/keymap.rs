//! Loads key bindings from a keymap file.
//!
//! The format is the subset of Zed's keymap format Zmail needs: a JSON
//! array of sections, each with an optional `context` predicate and a
//! `bindings` object mapping keystrokes to action names:
//!
//! ```json
//! [
//!   { "context": "MessageList", "bindings": { "down": "zmail::SelectNext" } }
//! ]
//! ```
//!
//! Keystrokes use GPUI syntax. `secondary-` means Cmd on macOS and Ctrl on
//! Linux and Windows, so one keymap serves every platform. An action can
//! also be written as `["zmail::Name", { ...arguments }]` for actions that
//! take arguments.
//!
//! Order matters in one way: the native macOS menu bar shows an action's
//! *first* binding as the menu item's key equivalent, and AppKit fires that
//! equivalent whenever GPUI leaves the keystroke unhandled. So an action
//! that is in a menu lists a chorded binding first (Delete lists
//! `secondary-backspace` before plain `delete`), or a plain key would fire
//! it from panes that never bound it. `menus::tests` checks this.
//!
//! The default keymap ships inside the binary, plus a small macOS keymap for
//! the system conventions that only exist there (Hide, Minimize).
//!
//! The user picks a [`KeymapName`] (saved in the UI preferences): the
//! standard keymap, or the Gmail keymap, which layers single-key shortcuts
//! on top of it. [`bind_keymap`] binds everything the app binds for one of
//! them, and [`use_keymap`] switches at runtime without a restart. The
//! Gmail keys are mostly plain letters, so they only apply in the message
//! list and reader (and a few window-wide) and never while a text field
//! has focus. A user keymap file is still to come.

use std::rc::Rc;

use anyhow::{Context as _, Result, anyhow, bail};
use gpui::{App, Global, KeyBinding, KeyBindingContextPredicate};
use serde_json::Value;
use zmail_core::preferences::KeymapName;
use zmail_store::LocalStore;

use crate::components;

/// The keymap bundled with the app.
pub(crate) const DEFAULT_KEYMAP: &str = include_str!("../keymaps/default.json");

/// macOS-only bindings, loaded after the default keymap on macOS.
pub(crate) const MACOS_KEYMAP: &str = include_str!("../keymaps/macos.json");

/// The Gmail keymap's single-key shortcuts, loaded on top of the platform
/// keymaps. Only New Message's c and Go to Inbox's g i are window-wide; z
/// for Undo is bound in the panes so the Edit menu keeps showing the
/// standard Undo chord (see `menus::menu_binding`). Every section excludes text fields (`!TextInput`), so the keys
/// type normally there, and the open overlays (`!Modal`, `!Menu`,
/// `!Select`) and compose (`!Compose`), whose controls would otherwise
/// pass the keys on to the conversation behind them.
pub(crate) const GMAIL_KEYMAP: &str = include_str!("../keymaps/gmail.json");

/// The bundled keymaps this platform loads, in order.
pub(crate) fn platform_keymaps() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        &[DEFAULT_KEYMAP, MACOS_KEYMAP]
    } else {
        &[DEFAULT_KEYMAP]
    }
}

/// Parses a keymap file into bindings. Every action must be registered and
/// every keystroke and context must parse; the first problem is an error,
/// so a broken keymap fails loudly in tests rather than dropping keys.
pub(crate) fn parse_keymap(source: &str, cx: &App) -> Result<Vec<KeyBinding>> {
    let sections: Value = serde_json::from_str(source).context("the keymap is not valid JSON")?;
    let sections = sections
        .as_array()
        .context("the keymap must be a JSON array of sections")?;

    let mut bindings = Vec::new();
    for (index, section) in sections.iter().enumerate() {
        let section = section
            .as_object()
            .with_context(|| format!("keymap section {index} is not an object"))?;
        let context = match section.get("context") {
            None | Some(Value::Null) => None,
            Some(Value::String(context)) => Some(Rc::new(
                KeyBindingContextPredicate::parse(context)
                    .with_context(|| format!("keymap section {index}: bad context {context:?}"))?,
            )),
            Some(other) => bail!("keymap section {index}: context must be a string, not {other}"),
        };
        let entries = section
            .get("bindings")
            .and_then(Value::as_object)
            .with_context(|| format!("keymap section {index} has no bindings object"))?;

        for (keystrokes, target) in entries {
            let (name, arguments) = match target {
                Value::String(name) => (name.as_str(), None),
                Value::Array(parts) => match parts.as_slice() {
                    [Value::String(name), arguments] => (name.as_str(), Some(arguments.clone())),
                    _ => bail!(
                        "keymap section {index}, {keystrokes:?}: expected [\"action\", {{arguments}}]"
                    ),
                },
                other => bail!("keymap section {index}, {keystrokes:?}: bad action {other}"),
            };
            let action = cx.build_action(name, arguments).map_err(|error| {
                anyhow!("keymap section {index}, {keystrokes:?}: action {name}: {error}")
            })?;
            let binding = KeyBinding::load(
                keystrokes,
                action,
                context.clone(),
                false,
                None,
                cx.keyboard_mapper().as_ref(),
            )
            .map_err(|error| anyhow!("keymap section {index}, {keystrokes:?}: {error}"))?;
            bindings.push(binding);
        }
    }
    Ok(bindings)
}

/// The bundled keymaps `keymap` loads on this platform, in order: later
/// files win over earlier ones where both bind a key in the same context.
pub(crate) fn keymaps_for(keymap: KeymapName) -> Vec<&'static str> {
    let mut sources = platform_keymaps().to_vec();
    if keymap == KeymapName::Gmail {
        sources.push(GMAIL_KEYMAP);
    }
    sources
}

/// The keymap the app has bound, so views can say which one is active.
struct ActiveKeymap(KeymapName);

impl Global for ActiveKeymap {}

/// The keymap [`bind_keymap`] last bound (the standard one before that).
pub(crate) fn active_keymap(cx: &App) -> KeymapName {
    cx.try_global::<ActiveKeymap>()
        .map_or_else(KeymapName::default, |active| active.0)
}

/// Replaces every key binding with the ones for `keymap`: the components',
/// the text input's and the bundled keymap files. Call it at startup before
/// [`crate::menus::init`], and through [`use_keymap`] afterwards.
///
/// A parse failure is a bug in a bundled file (the tests load them), so it
/// is logged rather than stopping the app.
pub(crate) fn bind_keymap(keymap: KeymapName, cx: &mut App) {
    cx.clear_key_bindings();
    cx.bind_keys(components::actions::key_bindings());
    cx.bind_keys(components::text_input::key_bindings());
    for source in keymaps_for(keymap) {
        match parse_keymap(source, cx) {
            Ok(bindings) => cx.bind_keys(bindings),
            Err(error) => eprintln!("zmail: a bundled keymap did not load: {error:#}"),
        }
    }
    cx.set_global(ActiveKeymap(keymap));
}

/// Switches to `keymap` while the app runs: saves the choice, rebinds the
/// keys and refreshes the macOS menu bar's key equivalents. The keys
/// change even if saving fails; the error says the choice will not survive
/// a restart.
pub(crate) fn use_keymap(store: &LocalStore, keymap: KeymapName, cx: &mut App) -> Result<()> {
    if active_keymap(cx) != keymap {
        bind_keymap(keymap, cx);
        crate::menus::refresh_menu_bar(cx);
    }
    store
        .update_ui_preferences(|preferences| preferences.keymap = keymap)
        .context("could not save the keyboard shortcut choice")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use gpui::{App, KeyContext, Keystroke, TestAppContext};
    use zmail_core::preferences::KeymapName;
    use zmail_store::LocalStore;

    use super::{
        DEFAULT_KEYMAP, GMAIL_KEYMAP, KNOWN_CONTEXTS, MACOS_KEYMAP, USER_KEYMAP_FILE, UserKeymap,
        active_keymap, bind_keymap, chorded, excludes_text_input, load_user_keymap, parse_keymap,
        parse_user_keymap, unknown_context, use_keymap, user_keymap_path, window_context,
    };
    use crate::actions::{ACTIONS_WITHOUT_KEYS, Archive, Forward, NewMessage, Reply};
    use crate::components::text_input;
    use crate::menus::{MACOS_ONLY_ACTIONS, MenuModel, binding_label, menu_binding};
    use crate::styles::Platform;

    #[gpui::test]
    fn binding_a_keymap_replaces_every_binding(cx: &mut TestAppContext) {
        let count =
            |cx: &mut TestAppContext| cx.update(|cx| cx.key_bindings().borrow().bindings().len());
        cx.update(|cx| bind_keymap(KeymapName::Default, cx));
        let standard = count(cx);
        assert!(standard > 0);
        cx.update(|cx| {
            assert_eq!(active_keymap(cx), KeymapName::Default);
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            assert!(
                keymap.bindings_for_action(&NewMessage).next().is_some(),
                "the keymap files are bound"
            );
            assert!(
                keymap
                    .bindings_for_action(&text_input::Paste)
                    .next()
                    .is_some(),
                "the text input's own keys are bound"
            );
        });
        // Binding again replaces rather than adds.
        cx.update(|cx| bind_keymap(KeymapName::Default, cx));
        assert_eq!(count(cx), standard);
        cx.update(|cx| bind_keymap(KeymapName::Gmail, cx));
        cx.update(|cx| assert_eq!(active_keymap(cx), KeymapName::Gmail));
        assert!(
            count(cx) > standard,
            "the Gmail layer adds to the standard keys"
        );
        cx.update(|cx| bind_keymap(KeymapName::Default, cx));
        assert_eq!(count(cx), standard, "switching back drops the Gmail layer");
    }

    #[gpui::test]
    fn switching_keymaps_saves_the_choice(cx: &mut TestAppContext) {
        let store = LocalStore::open_ephemeral().expect("the store opens");
        cx.update(|cx| {
            assert_eq!(active_keymap(cx), KeymapName::Default, "before any binding");
            bind_keymap(KeymapName::Default, cx);
            use_keymap(&store, KeymapName::Gmail, cx).expect("the choice saves");
            assert_eq!(active_keymap(cx), KeymapName::Gmail);
        });
        let saved = store.ui_preferences().expect("the preferences load");
        assert_eq!(saved.keymap, KeymapName::Gmail);
        cx.update(|cx| {
            use_keymap(&store, KeymapName::Default, cx).expect("the choice saves");
            assert_eq!(active_keymap(cx), KeymapName::Default);
        });
        let saved = store.ui_preferences().expect("the preferences load");
        assert_eq!(saved.keymap, KeymapName::Default);
    }

    #[gpui::test]
    fn the_bundled_keymaps_load(cx: &mut TestAppContext) {
        for source in [DEFAULT_KEYMAP, MACOS_KEYMAP, GMAIL_KEYMAP] {
            let bindings = cx
                .update(|cx| parse_keymap(source, cx))
                .expect("the bundled keymap parses");
            assert!(!bindings.is_empty());
        }
    }

    #[gpui::test]
    fn every_action_has_a_default_binding(cx: &mut TestAppContext) {
        // Checked against both keymaps on every platform, so a Linux test
        // run also covers the macOS-only bindings.
        let (bound, registered) = cx.update(|cx| {
            let mut bindings = parse_keymap(DEFAULT_KEYMAP, cx).expect("the keymap parses");
            bindings.extend(parse_keymap(MACOS_KEYMAP, cx).expect("the macOS keymap parses"));
            let bound = bindings
                .iter()
                .map(|binding| binding.action().name())
                .collect::<BTreeSet<_>>();
            let registered = cx
                .all_action_names()
                .iter()
                .copied()
                .filter(|name| name.starts_with("zmail::"))
                .collect::<BTreeSet<_>>();
            (bound, registered)
        });
        let unbound = registered
            .iter()
            .filter(|name| {
                !bound.contains(*name)
                    && !ACTIONS_WITHOUT_KEYS
                        .iter()
                        .any(|(unbound, _)| unbound == *name)
            })
            .collect::<Vec<_>>();
        assert!(unbound.is_empty(), "actions without a key: {unbound:?}");
    }

    #[gpui::test]
    fn plain_keys_are_only_bound_inside_panes(cx: &mut TestAppContext) {
        // A key without Cmd/Ctrl/Alt bound at the Workspace level would
        // fire while typing in the search field. Only navigation keys that
        // text fields do not type may live there.
        const WORKSPACE_PLAIN_KEYS: &[&str] = &["tab", "f5", "f6", "escape"];
        let bindings = cx
            .update(|cx| parse_keymap(DEFAULT_KEYMAP, cx))
            .expect("the keymap parses");
        for binding in &bindings {
            let context = binding
                .predicate()
                .map(|predicate| predicate.to_string())
                .unwrap_or_default();
            if context != "Workspace" {
                continue;
            }
            for keystroke in binding.keystrokes() {
                let modifiers = keystroke.modifiers();
                let chord = modifiers.platform || modifiers.control || modifiers.alt;
                assert!(
                    chord || WORKSPACE_PLAIN_KEYS.contains(&keystroke.key()),
                    "{keystroke:?} is a plain key bound at the Workspace level"
                );
            }
        }
    }

    #[gpui::test]
    fn gmail_keys_never_apply_in_text_fields_or_overlays(cx: &mut TestAppContext) {
        // Plain letters would otherwise fire while typing, or act on the
        // conversation behind an open menu, dialog or compose form.
        let bindings = cx
            .update(|cx| parse_keymap(GMAIL_KEYMAP, cx))
            .expect("the Gmail keymap parses");
        for binding in &bindings {
            let context = binding
                .predicate()
                .map(|predicate| predicate.to_string())
                .unwrap_or_default();
            for excluded in ["!TextInput", "!Modal", "!Menu", "!Select", "!Compose"] {
                assert!(
                    context.contains(excluded),
                    "{:?} in {context:?} lacks {excluded}",
                    binding.keystrokes()
                );
            }
        }
        let sequences = bindings
            .iter()
            .filter(|binding| binding.keystrokes().len() > 1)
            .count();
        assert_eq!(sequences, 1, "g i is the one two-key sequence");
    }

    #[gpui::test]
    fn bad_keymaps_are_reported(cx: &mut TestAppContext) {
        cx.update(|cx| {
            for (source, expected) in [
                ("{}", "JSON array"),
                (r#"[{"bindings": {"x": "zmail::Nope"}}]"#, "zmail::Nope"),
                (r#"[{"context": "A &&", "bindings": {}}]"#, "bad context"),
                (r#"[{"context": "Workspace"}]"#, "no bindings"),
                (r#"[{"bindings": {"x": 3}}]"#, "bad action"),
            ] {
                let error = parse_keymap(source, cx).expect_err(source);
                assert!(
                    format!("{error:#}").contains(expected),
                    "{source}: {error:#}"
                );
            }
        });
    }

    /// A user keymap file that rebinds keys every way the checks allow:
    /// a key taken over in a context (Reply's, which gets another), a
    /// plain key in the list, and a new chord window-wide.
    const USER_KEYMAP: &str = r#"[
        {
            "context": "MessageList || Reader",
            "bindings": {
                "secondary-r": "zmail::Forward",
                "secondary-shift-y": "zmail::Reply"
            }
        },
        {
            "context": "MessageList && !TextInput",
            "bindings": { "x": "zmail::Archive" }
        },
        { "context": "Workspace", "bindings": { "secondary-alt-n": "zmail::NewMessage" } }
    ]"#;

    /// `keys` in GPUI syntax as this platform spells them
    /// (`secondary-r` is `cmd-r` on macOS, `ctrl-r` elsewhere).
    fn spelled(keys: &str) -> String {
        let secondary = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        keys.replace("secondary", secondary)
    }

    /// The key context stack with focus in `contexts`, outermost first.
    fn stack(contexts: &[&str]) -> Vec<KeyContext> {
        contexts
            .iter()
            .map(|name| {
                let mut context = KeyContext::new_with_defaults();
                context.add(*name);
                context
            })
            .collect()
    }

    /// The action `keys` runs with focus in `contexts`, by the bound keymap.
    fn action_for(keys: &str, contexts: &[&str], cx: &App) -> Option<String> {
        let keystrokes = keys
            .split_whitespace()
            .map(|key| Keystroke::parse(key).expect("the keystroke parses"))
            .collect::<Vec<_>>();
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        let (bindings, _) = keymap.bindings_for_input(&keystrokes, &stack(contexts));
        bindings
            .first()
            .map(|binding| binding.action().name().to_owned())
    }

    /// Binds `keymap` with `source` as the user's keymap file.
    fn bind_with_user_keymap(source: &str, keymap: KeymapName, cx: &mut App) {
        let bindings = parse_user_keymap(source, cx).expect("the user keymap is accepted");
        cx.set_global(UserKeymap {
            path: None,
            bindings,
            error: None,
        });
        bind_keymap(keymap, cx);
    }

    /// The label the menus and the palette show for `action`.
    fn menu_label(action: &dyn gpui::Action, cx: &App) -> Option<String> {
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        menu_binding(&keymap, action).map(binding_label)
    }

    #[gpui::test]
    fn a_user_keymap_rebinds_an_action(cx: &mut TestAppContext) {
        cx.update(|cx| {
            bind_keymap(KeymapName::Default, cx);
            let list = ["Workspace", "MessageList"];
            assert_eq!(
                action_for("secondary-r", &list, cx).as_deref(),
                Some("zmail::Reply")
            );
            assert_eq!(action_for("x", &list, cx), None);

            bind_with_user_keymap(USER_KEYMAP, KeymapName::Default, cx);
            assert_eq!(
                action_for("secondary-r", &list, cx).as_deref(),
                Some("zmail::Forward"),
                "the user's binding wins in its context"
            );
            assert_eq!(
                action_for("secondary-shift-y", &["Workspace", "Reader"], cx).as_deref(),
                Some("zmail::Reply")
            );
            assert_eq!(
                action_for("x", &list, cx).as_deref(),
                Some("zmail::Archive")
            );
            assert_eq!(
                action_for("x", &["Workspace", "MessageList", "TextInput"], cx),
                None,
                "a plain key never fires in a text field"
            );
            assert_eq!(
                action_for("secondary-alt-n", &["Workspace"], cx).as_deref(),
                Some("zmail::NewMessage")
            );
            assert_eq!(
                action_for("secondary-e", &list, cx).as_deref(),
                Some("zmail::Archive"),
                "the bundled keys the file leaves alone keep working"
            );

            // The menus and the palette show the user's keys, never the
            // one the user took, and never a plain key.
            assert_eq!(menu_label(&Reply, cx), Some(spelled("secondary-shift-y")));
            assert_eq!(menu_label(&Forward, cx), Some(spelled("secondary-r")));
            assert_eq!(menu_label(&Archive, cx), Some(spelled("secondary-e")));
            assert_eq!(
                menu_label(&NewMessage, cx),
                Some(spelled("secondary-alt-n"))
            );

            // Switching keymaps keeps the user's keys.
            bind_keymap(KeymapName::Gmail, cx);
            assert_eq!(
                action_for("secondary-r", &list, cx).as_deref(),
                Some("zmail::Forward")
            );
            assert_eq!(
                action_for("e", &list, cx).as_deref(),
                Some("zmail::Archive")
            );
        });
    }

    #[gpui::test]
    fn the_user_keymap_is_bound_once_more_and_replaced_by_the_next(cx: &mut TestAppContext) {
        let count =
            |cx: &mut TestAppContext| cx.update(|cx| cx.key_bindings().borrow().bindings().len());
        cx.update(|cx| bind_keymap(KeymapName::Default, cx));
        let standard = count(cx);
        cx.update(|cx| bind_with_user_keymap(USER_KEYMAP, KeymapName::Default, cx));
        // Four bindings, three of them chorded and so bound twice, and
        // the bundled secondary-r for Reply dropped.
        assert_eq!(count(cx), standard + 4 + 3 - 1);
        cx.update(|cx| bind_with_user_keymap("[]", KeymapName::Default, cx));
        assert_eq!(count(cx), standard);
    }

    #[gpui::test]
    fn bad_user_keymaps_are_refused_with_the_reason(cx: &mut TestAppContext) {
        cx.update(|cx| {
            for (source, expected) in [
                ("{}", "JSON array"),
                ("[", "not valid JSON"),
                (r#"[{"bindings": {"secondary-y": "zmail::Nope"}}]"#, "zmail::Nope"),
                (r#"[{"bindings": {"secondary-y": "zed::NoAction"}}]"#, "zed::NoAction"),
                (r#"[{"bindings": {"secondary-y": null}}]"#, "null"),
                (
                    r#"[{"context": "MessageLst", "bindings": {"secondary-y": "zmail::Archive"}}]"#,
                    "\"MessageLst\" is not a context",
                ),
                (
                    r#"[{"context": "MessageList && os == macos && Pane", "bindings": {"secondary-y": "zmail::Archive"}}]"#,
                    "\"Pane\" is not a context",
                ),
                (
                    r#"[{"context": "MessageList", "bindings": {"secondary-foo": "zmail::Archive"}}]"#,
                    "\"foo\" is not a key",
                ),
                (
                    r#"[{"context": "MessageList", "bindings": {"ctrl-x-y": "zmail::Archive"}}]"#,
                    "ctrl-x-y",
                ),
                (
                    r#"[{"context": "MessageList", "bindings": {"x": "zmail::Archive"}}]"#,
                    "!TextInput",
                ),
                (r#"[{"bindings": {"shift-x": "zmail::Archive"}}]"#, "!TextInput"),
                (
                    r#"[{"context": "Compose", "bindings": {"enter": "zmail::Send"}}]"#,
                    "!TextInput",
                ),
                (
                    r#"[{"context": "Workspace && !TextInput", "bindings": {"x": "zmail::Archive"}}]"#,
                    "inside a pane",
                ),
                (
                    r#"[{"context": "MessageList && !TextInput", "bindings": {"x": "zmail::ShowAll"}}]"#,
                    "has no key of its own",
                ),
                (
                    r#"[{"context": "Workspace", "bindings": {"secondary-q": "zmail::Archive"}}]"#,
                    "zmail::Quit's key",
                ),
                (
                    r#"[{"context": "Reader", "bindings": {"secondary-, secondary-x": "zmail::Archive"}}]"#,
                    "zmail::OpenSettings's key",
                ),
                (
                    r#"[{"context": "MessageList", "bindings": {"secondary-k": "zmail::Archive"}}]"#,
                    "zmail::ToggleCommandPalette's key",
                ),
                (
                    r#"[{"context": "MessageList || Reader", "bindings": {"secondary-r": "zmail::Forward"}}]"#,
                    "the only key of zmail::Reply",
                ),
            ] {
                let error = parse_user_keymap(source, cx).expect_err(source);
                assert!(
                    format!("{error:#}").contains(expected),
                    "{source}: {error:#}"
                );
            }
            // Adding keys for the reserved actions is fine.
            parse_user_keymap(
                r#"[{"bindings": {"secondary-alt-q": "zmail::Quit"}}]"#,
                cx,
            )
            .expect("another key for Quit is accepted");
        });
    }

    #[gpui::test]
    fn the_hygiene_rules_hold_with_a_user_keymap(cx: &mut TestAppContext) {
        // The bundled keymaps' rules, checked on what is bound with the
        // user's file on top.
        const WORKSPACE_PLAIN_KEYS: &[&str] = &["tab", "f5", "f6", "escape"];
        for keymap in [KeymapName::Default, KeymapName::Gmail] {
            cx.update(|cx| {
                bind_with_user_keymap(USER_KEYMAP, keymap, cx);
                let user = UserKeymap::get(cx)
                    .expect("the user keymap is set")
                    .bindings
                    .clone();
                let bound = cx.key_bindings();
                let bound = bound.borrow();

                // Every action keeps a key.
                let names = bound
                    .bindings()
                    .map(|binding| binding.action().name())
                    .collect::<BTreeSet<_>>();
                let unbound = cx
                    .all_action_names()
                    .iter()
                    .copied()
                    .filter(|name| {
                        name.starts_with("zmail::")
                            && !names.contains(name)
                            && !ACTIONS_WITHOUT_KEYS
                                .iter()
                                .any(|(unbound, _)| unbound == name)
                            && (cfg!(target_os = "macos") || !MACOS_ONLY_ACTIONS.contains(name))
                    })
                    .collect::<Vec<_>>();
                assert!(
                    unbound.is_empty(),
                    "{keymap:?}: actions without a key: {unbound:?}"
                );

                // No plain key window-wide, and the user's plain keys
                // never in a text field.
                for binding in bound.bindings() {
                    let context = binding
                        .predicate()
                        .map(|predicate| predicate.to_string())
                        .unwrap_or_default();
                    if context == "Workspace" {
                        for keystroke in binding.keystrokes() {
                            let modifiers = keystroke.modifiers();
                            assert!(
                                modifiers.platform
                                    || modifiers.control
                                    || modifiers.alt
                                    || WORKSPACE_PLAIN_KEYS.contains(&keystroke.key()),
                                "{keystroke:?} is a plain key bound at the Workspace level"
                            );
                        }
                    }
                }
                for binding in &user {
                    if !chorded(binding) {
                        assert!(
                            binding
                                .predicate()
                                .as_deref()
                                .is_some_and(excludes_text_input),
                            "{:?} can fire in a text field",
                            binding.keystrokes()
                        );
                    }
                }

                // The menus show keys that are safe as macOS key
                // equivalents: chords, or keys that apply window-wide.
                let window = [window_context()];
                for command in MenuModel::new(Platform::MacOs).commands() {
                    let Some(binding) = menu_binding(&bound, command.action.as_ref()) else {
                        continue;
                    };
                    assert!(
                        chorded(binding)
                            || binding
                                .predicate()
                                .is_none_or(|predicate| predicate.eval(&window)),
                        "{keymap:?}: {} shows the plain key {}",
                        command.label,
                        binding_label(binding)
                    );
                }
            });
        }
    }

    #[gpui::test]
    fn the_user_keymap_file_is_read_beside_the_store(cx: &mut TestAppContext) {
        let store = LocalStore::open_ephemeral().expect("the store opens");
        let path = user_keymap_path(&store).expect("the store has a folder");
        assert_eq!(path.parent(), store.path().parent());
        assert!(path.ends_with(USER_KEYMAP_FILE));
        let count =
            |cx: &mut TestAppContext| cx.update(|cx| cx.key_bindings().borrow().bindings().len());
        cx.update(|cx| bind_keymap(KeymapName::Default, cx));
        let standard = count(cx);

        // No file: nothing to say, but Settings says where one would go.
        cx.update(|cx| {
            assert_eq!(load_user_keymap(&store, cx), None);
            let user = UserKeymap::get(cx).expect("the file was looked for");
            assert!(user.bindings.is_empty() && user.error.is_none());
            let summary = user.summary().expect("Settings says where it goes");
            assert!(summary.contains(&path.display().to_string()), "{summary}");
            assert!(summary.contains("when it starts"), "{summary}");
        });

        // A valid file: bound, and Settings says a change needs a restart.
        std::fs::write(&path, USER_KEYMAP).expect("the file is written");
        cx.update(|cx| {
            assert_eq!(load_user_keymap(&store, cx), None);
            bind_keymap(KeymapName::Default, cx);
            assert_eq!(
                action_for("x", &["Workspace", "MessageList"], cx).as_deref(),
                Some("zmail::Archive")
            );
            let summary = UserKeymap::get(cx)
                .and_then(UserKeymap::summary)
                .expect("Settings describes the file");
            assert!(summary.contains("adds 4 shortcuts"), "{summary}");
            assert!(summary.contains("Restart Zmail"), "{summary}");
        });

        // An invalid file: ignored as a whole, and the reason shown.
        std::fs::write(
            &path,
            r#"[
                { "context": "Reader", "bindings": { "secondary-shift-y": "zmail::Reply" } },
                { "context": "MessageList", "bindings": { "x": "zmail::Archive" } }
            ]"#,
        )
        .expect("the file is written");
        cx.update(|cx| {
            let notice = load_user_keymap(&store, cx).expect("the window says why");
            assert!(notice.contains("isn't used"), "{notice}");
            assert!(notice.contains("section 2"), "{notice}");
            assert!(notice.contains("!TextInput"), "{notice}");
            bind_keymap(KeymapName::Default, cx);
            let user = UserKeymap::get(cx).expect("the file was read");
            assert!(user.bindings.is_empty(), "nothing of it applies");
            let summary = user.summary().expect("Settings says why");
            assert!(summary.contains("!TextInput"), "{summary}");
            assert_eq!(
                action_for("secondary-shift-y", &["Workspace", "Reader"], cx),
                None,
                "not even its valid first section"
            );
        });
        assert_eq!(count(cx), standard, "only the bundled keys are bound");

        // One that can't be read as text is ignored too.
        std::fs::write(&path, [0xff, 0xfe, 0x00]).expect("the file is written");
        cx.update(|cx| {
            let notice = load_user_keymap(&store, cx).expect("the window says why");
            assert!(notice.contains("can't be read"), "{notice}");
        });
    }

    #[gpui::test]
    fn the_known_contexts_are_the_ones_the_views_set(cx: &mut TestAppContext) {
        // Every `…CONTEXT: &str = "Name"` constant in the crate's source
        // (but the component gallery's, a development tool).
        fn constants(folder: &std::path::Path, found: &mut BTreeSet<String>) {
            for entry in std::fs::read_dir(folder).expect("the source folder lists") {
                let path = entry.expect("the entry reads").path();
                if path.is_dir() {
                    constants(&path, found);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    let source = std::fs::read_to_string(&path).expect("the source reads");
                    for line in source.lines() {
                        let line = line.trim();
                        if let Some((name, value)) = line
                            .strip_prefix("pub(crate) const ")
                            .or_else(|| line.strip_prefix("const "))
                            .and_then(|rest| rest.split_once(": &str = \""))
                            && name.ends_with("CONTEXT")
                            && let Some(value) = value.strip_suffix("\";")
                        {
                            found.insert(value.to_owned());
                        }
                    }
                }
            }
        }
        let mut found = BTreeSet::new();
        constants(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut found,
        );
        found.remove("Gallery");
        let known = KNOWN_CONTEXTS
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<BTreeSet<_>>();
        assert_eq!(found, known);

        // The bundled keymaps name only those.
        cx.update(|cx| {
            for source in [DEFAULT_KEYMAP, MACOS_KEYMAP, GMAIL_KEYMAP] {
                for binding in parse_keymap(source, cx).expect("the keymap parses") {
                    if let Some(predicate) = binding.predicate() {
                        assert_eq!(unknown_context(&predicate), None, "{predicate}");
                    }
                }
            }
        });
    }
}
