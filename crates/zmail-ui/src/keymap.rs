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
//! has focus.
//!
//! ## The user's keymap file
//!
//! [`USER_KEYMAP_FILE`] beside the store (the terminal UI's is
//! `tui-keymap.json`, ADR 0007 section 2) is a keymap in the same format,
//! bound after the bundled ones so it can add keys and take keys over in a
//! context, and remove keys: `null` (or Zed's `zed::NoAction`) removes the
//! bindings of that key in that context or one it covers ([`covers`]),
//! the bundled ones and the file's own further up. A removal is not bound
//! as a `NoAction` binding: the bindings it removes are left out, so the
//! menus, the palette, the cheat sheet and the keys themselves all agree.
//! [`load_user_keymap`] reads it once, when the store is open:
//! there is no file watcher, so a change applies when Zmail restarts, and
//! Settings → Keyboard says so. [`parse_user_keymap`] holds it to the rules
//! the bundled keymaps' tests hold them to, and a few more so a file can
//! never lock anyone out:
//!
//! - every action is one of Zmail's, and every context one its views set;
//! - every key is a real key name;
//! - a key without Cmd, Ctrl or Alt (one a text field types) is only bound
//!   in a context with `!TextInput`, and inside a pane rather than on the
//!   bare window; and only for an action the bundled
//!   keymap binds, so a menu never shows it as the key equivalent;
//! - the keys of Quit, Settings… and the command palette stay theirs:
//!   never bound to anything else nor removed; and Esc, Cancel's key,
//!   isn't bound in the file at all, so it always closes what is on top;
//! - a removal removes a key that is bound there;
//! - no action loses its only key, nor its only chord, so every command
//!   keeps a key and the menus keep showing a chord.
//!
//! The first problem found is the reason the file is ignored as a whole:
//! a broken file never half-applies, and never stops the app starting.
//!
//! [`bind_keymap`] binds the user's chorded keys first as well as last:
//! first so menus and the command palette (which show an action's first
//! binding, as the macOS menu bar does) show the user's key, last so it
//! wins over the bundled keys. A bundled binding the user's takes over
//! completely (the same keys in the same context) is dropped, so no menu
//! shows a key that now does something else.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context as _, Result, anyhow, bail};
use gpui::{App, Global, KeyBinding, KeyBindingContextPredicate, KeyContext, KeybindingKeystroke};
use serde_json::Value;
use zmail_core::preferences::KeymapName;
use zmail_store::LocalStore;

use crate::components;
use crate::styles::Platform;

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

/// The user's keymap file's name, in the store's folder.
pub(crate) const USER_KEYMAP_FILE: &str = "keymap.json";

/// The largest user keymap file read, so a stray huge file is refused
/// rather than read into memory.
const USER_KEYMAP_MAX_BYTES: u64 = 1024 * 1024;

/// The key contexts Zmail's views set, which a user keymap's `context`
/// can name (besides `os`, which every context has). `tests` checks the
/// list against the views' `KEY_CONTEXT` constants.
pub(crate) const KNOWN_CONTEXTS: &[&str] = &[
    "Workspace",
    "Sidebar",
    "MessageList",
    "Reader",
    "OutboxDetail",
    "ComposeWindow",
    "Compose",
    "RecipientField",
    "showing_suggestions",
    "AccountSetup",
    "CommandPalette",
    "SettingsWindow",
    "SettingsNav",
    "TextInput",
    "Menu",
    "Select",
    "Modal",
];

/// The action namespaces a user keymap can bind: Zmail's commands, the
/// components' and the text fields'. Of GPUI's own only `zed::NoAction`,
/// which removes keys as `null` does (see [`is_removal`]).
const USER_ACTION_NAMESPACES: &[&str] = &["zmail::", "zmail_components::", "text_input::"];

/// The actions whose bundled keys a user keymap can't give to anything
/// else or remove: the ways to quit, to Settings (where the keymap choice
/// is) and to every other command.
const RESERVED_ACTIONS: &[&str] = &[
    "zmail::Quit",
    "zmail::OpenSettings",
    "zmail::ToggleCommandPalette",
];

/// The actions whose Esc a user keymap can't bind or remove, so Esc always
/// closes what is on top: the window's Cancel and the components' (menus,
/// selects, dialogs and suggestions). Not even to the other Cancel, which
/// the part where Esc is bound may not handle. Their other keys (Tab
/// leaves a menu) are not reserved, and they can gain keys.
const RESERVED_ESCAPE_ACTIONS: &[&str] = &["zmail::Cancel", "zmail_components::Cancel"];

/// Whether `binding` is a bundled binding whose key a user keymap can't
/// give to anything else or remove.
fn reserved(binding: &KeyBinding) -> bool {
    let name = binding.action().name();
    RESERVED_ACTIONS.contains(&name)
        || (RESERVED_ESCAPE_ACTIONS.contains(&name)
            && keys_of(binding).first().is_some_and(|key| key == "escape"))
}

/// Whether `binding` is a user keymap's removal of a key (`null` or
/// `zed::NoAction`) rather than a binding.
pub(crate) fn is_removal(binding: &KeyBinding) -> bool {
    gpui::is_no_action(binding.action())
}

/// Whether the removal `removal` removes `binding`: the same keys, in a
/// context the removal's covers (no context covers every one).
fn removes(removal: &KeyBinding, binding: &KeyBinding) -> bool {
    let covered = match (removal.predicate(), binding.predicate()) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(removal), Some(binding)) => covers(&removal, &binding),
    };
    covered && keys_of(removal) == keys_of(binding)
}

/// Whether `wider` holds wherever `narrower` does, by their shape: the
/// same, `narrower` is `wider && …` or `… > wider`, or `wider` is
/// `… || …` with a side that covers it. So `MessageList || Reader` covers
/// `(MessageList || Reader) && !TextInput`, and `MessageList` covers
/// `MessageList && !TextInput` but not `MessageList || Reader`. GPUI's
/// `is_superset` is the same rule, but stops at an `||` in `wider`.
fn covers(wider: &KeyBindingContextPredicate, narrower: &KeyBindingContextPredicate) -> bool {
    use KeyBindingContextPredicate as Predicate;
    wider == narrower
        || match narrower {
            Predicate::And(left, right) => covers(wider, left) || covers(wider, right),
            Predicate::Descendant(_, child) => covers(wider, child),
            _ => false,
        }
        || matches!(wider, Predicate::Or(left, right) if covers(left, narrower) || covers(right, narrower))
}

/// The bundled keymaps this platform loads, in order.
pub(crate) fn platform_keymaps() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        &[DEFAULT_KEYMAP, MACOS_KEYMAP]
    } else {
        &[DEFAULT_KEYMAP]
    }
}

/// One binding of a keymap file, and where it is in the file.
struct Entry {
    /// "section 2, \"ctrl-x\"", for error messages.
    place: String,
    binding: KeyBinding,
}

/// Parses a keymap file into bindings. Every action must be registered and
/// every keystroke and context must parse; the first problem is an error,
/// so a broken keymap fails loudly in tests rather than dropping keys.
pub(crate) fn parse_keymap(source: &str, cx: &App) -> Result<Vec<KeyBinding>> {
    Ok(parse_entries(source, cx)?
        .into_iter()
        .map(|entry| entry.binding)
        .collect())
}

fn parse_entries(source: &str, cx: &App) -> Result<Vec<Entry>> {
    let sections: Value = serde_json::from_str(source).context("the keymap is not valid JSON")?;
    let sections = sections
        .as_array()
        .context("the keymap must be a JSON array of sections")?;

    let mut entries = Vec::new();
    for (index, section) in sections.iter().enumerate() {
        // Counted from 1, as people count them.
        let number = index + 1;
        let section = section
            .as_object()
            .with_context(|| format!("keymap section {number} is not an object"))?;
        let context = match section.get("context") {
            None | Some(Value::Null) => None,
            Some(Value::String(context)) => Some(Rc::new(
                KeyBindingContextPredicate::parse(context)
                    .with_context(|| format!("keymap section {number}: bad context {context:?}"))?,
            )),
            Some(other) => bail!("keymap section {number}: context must be a string, not {other}"),
        };
        let bindings = section
            .get("bindings")
            .and_then(Value::as_object)
            .with_context(|| format!("keymap section {number} has no bindings object"))?;

        for (keystrokes, target) in bindings {
            let place = format!("keymap section {number}, {keystrokes:?}");
            let (name, arguments) = match target {
                Value::String(name) => (name.as_str(), None),
                Value::Array(parts) => match parts.as_slice() {
                    [Value::String(name), arguments] => (name.as_str(), Some(arguments.clone())),
                    _ => bail!("{place}: expected [\"action\", {{arguments}}]"),
                },
                // As Zed reads it: the key is removed.
                Value::Null => ("zed::NoAction", None),
                other => bail!("{place}: bad action {other}"),
            };
            let action = cx
                .build_action(name, arguments)
                .map_err(|error| anyhow!("{place}: action {name}: {error}"))?;
            let binding = KeyBinding::load(keystrokes, action, context.clone(), false, None, cx)
                .map_err(|error| anyhow!("{place}: {error}"))?;
            entries.push(Entry { place, binding });
        }
    }
    Ok(entries)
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

/// Every bundled binding for `keymap`: the components', the text input's
/// and the bundled keymap files'.
///
/// A parse failure is a bug in a bundled file (the tests load them), so it
/// is logged rather than stopping the app.
fn bundled_bindings(keymap: KeymapName, cx: &App) -> Vec<KeyBinding> {
    let mut bindings = components::actions::key_bindings();
    bindings.extend(components::text_input::key_bindings());
    for source in keymaps_for(keymap) {
        match parse_keymap(source, cx) {
            Ok(parsed) => bindings.extend(parsed),
            Err(error) => eprintln!("zmail: a bundled keymap did not load: {error:#}"),
        }
    }
    bindings
}

/// Whether every keystroke of `binding` has Cmd, Ctrl or Alt, so no text
/// field types it.
fn chorded(binding: &KeyBinding) -> bool {
    binding.keystrokes().iter().all(|keystroke| {
        let modifiers = keystroke.modifiers();
        modifiers.platform || modifiers.control || modifiers.alt
    })
}

/// Whether `keystroke` is a key a text field types, or edits with: one
/// without Cmd, Ctrl or Alt other than Tab, Esc and the function keys
/// (which the bundled keymap binds window-wide too).
fn types_in_text_fields(keystroke: &KeybindingKeystroke) -> bool {
    let modifiers = keystroke.modifiers();
    if modifiers.platform || modifiers.control || modifiers.alt {
        return false;
    }
    let key = keystroke.key();
    !(key == "tab" || key == "escape" || function_key(key))
}

/// `f1` to `f24`.
fn function_key(key: &str) -> bool {
    key.strip_prefix('f')
        .and_then(|number| number.parse::<u8>().ok())
        .is_some_and(|number| (1..=24).contains(&number))
}

/// Whether `key` (as GPUI stores it, lower case) names a key: one
/// character, or a named key.
fn known_key(key: &str) -> bool {
    const NAMED: &[&str] = &[
        "enter",
        "escape",
        "tab",
        "space",
        "backspace",
        "delete",
        "insert",
        "up",
        "down",
        "left",
        "right",
        "home",
        "end",
        "pageup",
        "pagedown",
    ];
    let mut chars = key.chars();
    let single = matches!((chars.next(), chars.next()), (Some(ch), None) if !ch.is_control());
    single || NAMED.contains(&key) || function_key(key)
}

/// The first name in `predicate` that is not a context Zmail sets.
fn unknown_context(predicate: &KeyBindingContextPredicate) -> Option<String> {
    use KeyBindingContextPredicate as Predicate;
    match predicate {
        Predicate::Identifier(name) => {
            (!KNOWN_CONTEXTS.contains(&name.as_ref())).then(|| name.to_string())
        }
        Predicate::Equal(key, _) | Predicate::NotEqual(key, _) => {
            (key.as_ref() != "os").then(|| key.to_string())
        }
        Predicate::Not(inner) => unknown_context(inner),
        Predicate::Descendant(left, right)
        | Predicate::And(left, right)
        | Predicate::Or(left, right) => unknown_context(left).or_else(|| unknown_context(right)),
    }
}

/// Whether `predicate` is false whenever a text field has focus: it is
/// `!TextInput`, or `… && !TextInput`.
fn excludes_text_input(predicate: &KeyBindingContextPredicate) -> bool {
    use KeyBindingContextPredicate as Predicate;
    match predicate {
        Predicate::Not(inner) => matches!(
            &**inner,
            Predicate::Identifier(name)
                if name.as_ref() == components::text_input::KEY_CONTEXT
        ),
        Predicate::And(left, right) => excludes_text_input(left) || excludes_text_input(right),
        _ => false,
    }
}

/// The key context of the bare window, where a binding applies everywhere.
fn window_context() -> KeyContext {
    let mut context = KeyContext::new_with_defaults(Platform::current().gpui_os());
    context.add(crate::workspace::KEY_CONTEXT);
    context
}

/// A binding's keystrokes, to compare bindings by.
fn keys_of(binding: &KeyBinding) -> Vec<String> {
    binding
        .keystrokes()
        .iter()
        .map(|keystroke| keystroke.unparse(Platform::current().gpui_os()))
        .collect()
}

/// Whether `user` takes `bundled` over everywhere it applies: the same
/// keys in the same context.
fn takes_over(user: &KeyBinding, bundled: &KeyBinding) -> bool {
    user.predicate() == bundled.predicate() && keys_of(user) == keys_of(bundled)
}

/// The user's bindings that are bound: every binding no removal further
/// down the file removes. Removals themselves are never bound.
fn kept_user_bindings(user: &[KeyBinding]) -> Vec<KeyBinding> {
    user.iter()
        .enumerate()
        .filter(|(index, binding)| {
            !is_removal(binding)
                && !user[index + 1..]
                    .iter()
                    .any(|later| is_removal(later) && removes(later, binding))
        })
        .map(|(_, binding)| binding.clone())
        .collect()
}

/// The bindings to bind, in order: the user's chorded keys (so menus and
/// the palette show them), the bundled bindings the user's don't take over
/// or remove, then all the user's that are kept (so they win).
fn layered(bundled: Vec<KeyBinding>, user: &[KeyBinding]) -> Vec<KeyBinding> {
    let kept = kept_user_bindings(user);
    let removals: Vec<&KeyBinding> = user.iter().filter(|binding| is_removal(binding)).collect();
    let mut bindings: Vec<KeyBinding> = kept
        .iter()
        .filter(|binding| chorded(binding))
        .cloned()
        .collect();
    bindings.extend(bundled.into_iter().filter(|bundled| {
        !kept.iter().any(|user| takes_over(user, bundled))
            && !removals.iter().any(|removal| removes(removal, bundled))
    }));
    bindings.extend(kept);
    bindings
}

/// Parses the user's keymap file and checks it (see the module docs): its
/// bindings, or the first problem, which says where in the file it is.
pub(crate) fn parse_user_keymap(source: &str, cx: &App) -> Result<Vec<KeyBinding>> {
    let entries = parse_entries(source, cx)?;
    let bundled = bundled_bindings(KeymapName::Default, cx);
    let window = [window_context()];

    // The Gmail keys too, so a removal can name one; only built when the
    // file removes a key.
    let mut removable: Option<Vec<KeyBinding>> = None;

    for (index, Entry { place, binding }) in entries.iter().enumerate() {
        let name = binding.action().name();
        let removal = is_removal(binding);
        if !removal
            && !USER_ACTION_NAMESPACES
                .iter()
                .any(|namespace| name.starts_with(namespace))
        {
            bail!("{place}: {name} is not one of Zmail's actions");
        }
        if let Some(predicate) = binding.predicate()
            && let Some(context) = unknown_context(&predicate)
        {
            bail!(
                "{place}: {context:?} is not a context Zmail has (it has {})",
                KNOWN_CONTEXTS.join(", ")
            );
        }
        for keystroke in binding.keystrokes() {
            if !known_key(keystroke.key()) {
                bail!("{place}: {:?} is not a key", keystroke.key());
            }
        }
        if !removal && binding.keystrokes().iter().any(types_in_text_fields) {
            let predicate = binding.predicate();
            if !predicate.as_deref().is_some_and(excludes_text_input) {
                bail!(
                    "{place}: a key without secondary-, ctrl- or alt- would fire while typing; \
                     add \"&& !TextInput\" to the section's context"
                );
            }
            if predicate.is_none_or(|predicate| predicate.eval(&window)) {
                bail!(
                    "{place}: a key without secondary-, ctrl- or alt- only works inside a pane; \
                     name one in the context, such as MessageList"
                );
            }
            if !bundled
                .iter()
                .any(|bundled| bundled.action().name() == name)
            {
                bail!(
                    "{place}: {name} has no key of its own, so it only takes keys with \
                     secondary-, ctrl- or alt-"
                );
            }
        }
        let keys = keys_of(binding);
        let owners: Vec<&KeyBinding> = bundled
            .iter()
            .filter(|bundled| reserved(bundled) && keys.first() == keys_of(bundled).first())
            .collect();
        let escape = owners
            .iter()
            .any(|owner| RESERVED_ESCAPE_ACTIONS.contains(&owner.action().name()));
        if !owners.is_empty()
            && (escape || !owners.iter().any(|owner| owner.action().name() == name))
        {
            // Name the window's action rather than a component's.
            let owner = owners
                .iter()
                .find(|owner| owner.action().name().starts_with("zmail::"))
                .unwrap_or(&owners[0]);
            let (keys, owner) = (keys_of(owner).join(" "), owner.action().name());
            if removal {
                bail!("{place}: {keys} is {owner}'s key and can't be removed");
            } else if escape {
                bail!(
                    "{place}: {keys} is {owner}'s key and can't be bound in the file; give \
                     {owner} another key instead"
                );
            }
            bail!("{place}: {keys} is {owner}'s key and can't be bound to anything else");
        }
        if removal {
            let removable =
                removable.get_or_insert_with(|| bundled_bindings(KeymapName::Gmail, cx));
            let removes_something = removable
                .iter()
                .chain(entries[..index].iter().map(|entry| &entry.binding))
                .any(|bound| !is_removal(bound) && removes(binding, bound));
            if !removes_something {
                bail!(
                    "{place}: null removes nothing, as {} isn't bound in that context; name \
                     the context it is bound in, or a wider one",
                    keys.join(" ")
                );
            }
        }
    }

    let bindings: Vec<KeyBinding> = entries.into_iter().map(|entry| entry.binding).collect();
    // Every action keeps a key, and one with a chord keeps a chord: the
    // menus show an action's first key, and a plain one there would fire
    // from panes that never bound it.
    let layered = layered(bundled.clone(), &bindings);
    // Whether the file took `lost` over or removed it, for the reason.
    let verb = |lost: &KeyBinding| {
        if bindings
            .iter()
            .any(|binding| is_removal(binding) && removes(binding, lost))
        {
            "removes"
        } else {
            "takes"
        }
    };
    let still_bound = layered
        .iter()
        .map(|binding| binding.action().name())
        .collect::<BTreeSet<_>>();
    let still_chorded = layered
        .iter()
        .filter(|binding| chorded(binding))
        .map(|binding| binding.action().name())
        .collect::<BTreeSet<_>>();
    if let Some(lost) = bundled
        .iter()
        .find(|binding| !still_bound.contains(binding.action().name()))
    {
        let name = lost.action().name();
        bail!(
            "it {} {}, the only key of {name}; bind {name} to another key in the file too",
            verb(lost),
            keys_of(lost).join(" ")
        );
    }
    if let Some(lost) = bundled
        .iter()
        .find(|binding| chorded(binding) && !still_chorded.contains(binding.action().name()))
    {
        let name = lost.action().name();
        bail!(
            "it {} {}, the only key with secondary-, ctrl- or alt- of {name}; give {name} \
             another such key in the file too",
            verb(lost),
            keys_of(lost).join(" ")
        );
    }
    Ok(bindings)
}

/// The user's keymap file, as the app read it at start-up.
#[derive(Clone, Default)]
pub(crate) struct UserKeymap {
    /// Where the file is (beside the store).
    pub(crate) path: Option<PathBuf>,
    /// Its bindings, when it loaded, in file order: the keys it binds, and
    /// the keys it removes (bound to `zed::NoAction`, see [`is_removal`]).
    pub(crate) bindings: Vec<KeyBinding>,
    /// Why it was ignored, when it was.
    pub(crate) error: Option<String>,
}

impl Global for UserKeymap {}

impl UserKeymap {
    /// Reads and checks the file at `path`. No file is no keymap; one that
    /// can't be read or fails a check is ignored, with the reason.
    pub(crate) fn load(path: &Path, cx: &App) -> Self {
        let read = std::fs::metadata(path).and_then(|metadata| {
            if metadata.len() > USER_KEYMAP_MAX_BYTES {
                Err(std::io::Error::other("it is larger than 1 MB"))
            } else {
                std::fs::read_to_string(path)
            }
        });
        let (bindings, error) = match read {
            Ok(source) => match parse_user_keymap(&source, cx) {
                Ok(bindings) => (bindings, None),
                Err(error) => (Vec::new(), Some(format!("{error:#}"))),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (Vec::new(), None),
            Err(error) => (Vec::new(), Some(format!("it can't be read: {error}"))),
        };
        Self {
            path: Some(path.to_path_buf()),
            bindings,
            error,
        }
    }

    /// The user's keymap the app read, if it read one.
    pub(crate) fn get(cx: &App) -> Option<&Self> {
        cx.try_global::<Self>()
    }

    /// What the window says when the file was ignored.
    pub(crate) fn notice(&self) -> Option<String> {
        self.error.as_ref().map(|error| {
            format!("Your keymap file isn't used: {error}. Settings → Keyboard says where it is.")
        })
    }

    /// What Settings → Keyboard says about the file: where it is, what it
    /// did, and that a change needs a restart.
    pub(crate) fn summary(&self) -> Option<String> {
        let path = self.path.as_ref()?.display();
        let removed = self
            .bindings
            .iter()
            .filter(|binding| is_removal(binding))
            .count();
        let added = self.bindings.len() - removed;
        Some(match &self.error {
            Some(error) => format!(
                "Your keymap file, {path}, isn't used: {error}. Fix it, then restart Zmail."
            ),
            None if self.bindings.is_empty() && !self.path.as_ref()?.exists() => format!(
                "To choose your own shortcuts, write a keymap file at {path}. Zmail reads it \
                 when it starts."
            ),
            None => {
                let shortcuts = |count: usize| {
                    if count == 1 {
                        "1 shortcut".to_owned()
                    } else {
                        format!("{count} shortcuts")
                    }
                };
                let what = match (added, removed) {
                    (_, 0) => format!("adds {}", shortcuts(added)),
                    (0, _) => format!("removes {}", shortcuts(removed)),
                    _ => format!("adds {} and removes {removed}", shortcuts(added)),
                };
                format!("Your keymap file, {path}, {what}. Restart Zmail after changing it.")
            }
        })
    }
}

/// Where the user's keymap file is for `store`: in its folder.
pub(crate) fn user_keymap_path(store: &LocalStore) -> Option<PathBuf> {
    store
        .path()
        .parent()
        .map(|folder| folder.join(USER_KEYMAP_FILE))
}

/// Reads the user's keymap file beside `store` for [`bind_keymap`] to bind,
/// and returns what to tell the user when it was ignored. Call it once the
/// store is open, before binding the keymap; it is not read again until
/// Zmail restarts.
pub(crate) fn load_user_keymap(store: &LocalStore, cx: &mut App) -> Option<String> {
    let path = user_keymap_path(store)?;
    let keymap = UserKeymap::load(&path, cx);
    if let Some(error) = &keymap.error {
        eprintln!(
            "zmail: the keymap file {} isn't used: {error}",
            path.display()
        );
    }
    let notice = keymap.notice();
    cx.set_global(keymap);
    notice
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
/// the text input's and the bundled keymap files', then the user's keymap
/// file's (see [`load_user_keymap`]). Call it at startup before
/// [`crate::menus::init`], and through [`use_keymap`] afterwards.
pub(crate) fn bind_keymap(keymap: KeymapName, cx: &mut App) {
    let bundled = bundled_bindings(keymap, cx);
    let user = UserKeymap::get(cx)
        .map(|user| user.bindings.clone())
        .unwrap_or_default();
    cx.clear_key_bindings();
    cx.bind_keys(layered(bundled, &user));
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
    use crate::actions::{ACTIONS_WITHOUT_KEYS, Archive, Forward, GoBack, NewMessage, Reply};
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
                let mut context = KeyContext::new_with_defaults(Platform::current().gpui_os());
                context.add(*name);
                context
            })
            .collect()
    }

    /// The action `keys` runs with focus in `contexts`, by the bound keymap.
    fn action_for(keys: &str, contexts: &[&str], cx: &App) -> Option<String> {
        let keystrokes = keys
            .split_whitespace()
            .map(|key| {
                Keystroke::parse_with_os(key, Platform::current().gpui_os())
                    .expect("the keystroke parses")
            })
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

    /// A user keymap file that removes keys every way the checks allow:
    /// one of two keys of an action with `null`, one of an action's keys in
    /// one pane with `zed::NoAction`, a key moved to another (removed, then
    /// given to Reply), a Gmail key named by a wider context than the Gmail
    /// keymap's, and a key the file bound itself further up.
    const UNBINDING_KEYMAP: &str = r#"[
        { "context": "Workspace", "bindings": { "secondary-k": "zmail::ToggleCommandPalette" } },
        { "context": "Workspace", "bindings": { "secondary-alt-b": "zmail::ToggleSidebar" } },
        {
            "context": "Workspace",
            "bindings": { "secondary-[": null, "secondary-alt-b": null }
        },
        { "context": "Sidebar", "bindings": { "secondary-z": "zed::NoAction" } },
        {
            "context": "MessageList || Reader",
            "bindings": { "secondary-r": null, "e": null, "secondary-shift-y": "zmail::Reply" }
        }
    ]"#;

    #[gpui::test]
    fn a_user_keymap_removes_keys_with_null(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let user = parse_user_keymap(UNBINDING_KEYMAP, cx).expect("the file is accepted");
            let removed = user
                .iter()
                .filter(|binding| gpui::is_no_action(binding.action()))
                .count();
            assert_eq!(
                removed, 5,
                "each null and zed::NoAction is kept as a removal"
            );

            bind_with_user_keymap(UNBINDING_KEYMAP, KeymapName::Default, cx);
            let window = ["Workspace"];
            let list = ["Workspace", "MessageList"];
            assert_eq!(
                action_for("secondary-[", &window, cx),
                None,
                "null removes a key"
            );
            assert_eq!(
                action_for("alt-left", &window, cx).as_deref(),
                Some("zmail::GoBack"),
                "the action's other key keeps working"
            );
            assert_eq!(
                action_for("secondary-z", &["Workspace", "Sidebar"], cx),
                None,
                "so does zed::NoAction"
            );
            assert_eq!(
                action_for("secondary-z", &list, cx).as_deref(),
                Some("zmail::Undo"),
                "in its context only"
            );
            assert_eq!(
                action_for("secondary-alt-b", &window, cx),
                None,
                "a null removes the file's own key bound above it"
            );
            assert_eq!(
                action_for("secondary-b", &window, cx).as_deref(),
                Some("zmail::ToggleSidebar")
            );
            assert_eq!(action_for("secondary-r", &list, cx), None);
            assert_eq!(
                action_for("secondary-shift-y", &list, cx).as_deref(),
                Some("zmail::Reply")
            );
            assert_eq!(
                action_for("secondary-k", &window, cx).as_deref(),
                Some("zmail::ToggleCommandPalette"),
                "a reserved action can be bound to its own key again"
            );

            // A removed key is gone from the menus, the palette and the
            // cheat sheet, and nothing lists the removals themselves.
            assert_eq!(menu_label(&GoBack, cx), Some(spelled("alt-left")));
            assert_eq!(menu_label(&Reply, cx), Some(spelled("secondary-shift-y")));
            {
                let keymap = cx.key_bindings();
                let keymap = keymap.borrow();
                assert!(
                    keymap
                        .bindings()
                        .all(|binding| !gpui::is_no_action(binding.action())),
                    "a removal is not bound itself"
                );
                let removed = ["secondary-[", "secondary-alt-b", "secondary-r"].map(spelled);
                for binding in keymap.bindings() {
                    let keys = super::keys_of(binding).join(" ");
                    assert!(!removed.contains(&keys), "{keys} is still bound");
                    let context = binding.predicate().map(|predicate| predicate.to_string());
                    assert!(
                        !(keys == spelled("secondary-z") && context.as_deref() == Some("Sidebar")),
                        "the Sidebar's Undo is still bound"
                    );
                }
            }

            // The Gmail key the file removes, by a wider context.
            bind_keymap(KeymapName::Gmail, cx);
            assert_eq!(action_for("e", &list, cx), None);
            assert_eq!(
                action_for("j", &list, cx).as_deref(),
                Some("zmail::SelectNext"),
                "the other Gmail keys keep working"
            );
            assert_eq!(action_for("secondary-[", &window, cx), None);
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
        // Two bindings left once the file's own null takes one back, both
        // chorded; the four bundled keys taken over or removed dropped,
        // and the removals not bound at all.
        cx.update(|cx| bind_with_user_keymap(UNBINDING_KEYMAP, KeymapName::Default, cx));
        assert_eq!(count(cx), standard + 2 * 2 - 4);
    }

    #[gpui::test]
    fn bad_user_keymaps_are_refused_with_the_reason(cx: &mut TestAppContext) {
        cx.update(|cx| {
            for (source, expected) in [
                ("{}", "JSON array"),
                ("[", "not valid JSON"),
                (r#"[{"bindings": {"secondary-y": "zmail::Nope"}}]"#, "zmail::Nope"),
                (
                    r#"[{"bindings": {"secondary-y": ["zed::Unbind", "zmail::Archive"]}}]"#,
                    "zed::Unbind is not one of Zmail's actions",
                ),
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
                // Removing keys: never the reserved ones, Esc included,
                // never an action's only key, and only keys that are
                // bound there.
                (
                    r#"[{"context": "Workspace", "bindings": {"secondary-q": null}}]"#,
                    "is zmail::Quit's key and can't be removed",
                ),
                (
                    r#"[{"bindings": {"secondary-k": "zed::NoAction"}}]"#,
                    "zmail::ToggleCommandPalette's key and can't be removed",
                ),
                (
                    r#"[{"context": "Workspace", "bindings": {"escape": null}}]"#,
                    "escape is zmail::Cancel's key and can't be removed",
                ),
                (
                    r#"[{"context": "Modal", "bindings": {"escape": null}}]"#,
                    "escape is zmail::Cancel's key and can't be removed",
                ),
                (
                    r#"[{"context": "Modal", "bindings": {"escape": "zmail::Cancel"}}]"#,
                    "escape is zmail::Cancel's key and can't be bound in the file",
                ),
                (
                    r#"[{"context": "MessageList", "bindings": {"escape": "zmail::Archive"}}]"#,
                    "escape is zmail::Cancel's key and can't be bound in the file; give \
                     zmail::Cancel another key instead",
                ),
                (
                    r#"[{"context": "MessageList || Reader", "bindings": {"secondary-r": null}}]"#,
                    "the only key of zmail::Reply; bind zmail::Reply to another key in the file too",
                ),
                (
                    r#"[{"bindings": {"secondary-r": "zed::NoAction"}}]"#,
                    "it removes"),
                (
                    r#"[{"bindings": {"secondary-r": "zed::NoAction"}}]"#,
                    "the only key of zmail::Reply",
                ),
                (
                    r#"[
                        {"context": "MessageList && !TextInput", "bindings": {"y": "zmail::Reply"}},
                        {"context": "MessageList || Reader", "bindings": {"secondary-r": null}}
                    ]"#,
                    "the only key with secondary-, ctrl- or alt- of zmail::Reply",
                ),
                (
                    r#"[{"context": "MessageList", "bindings": {"secondary-r": null}}]"#,
                    "keymap section 1, \"secondary-r\": null removes nothing",
                ),
                (
                    r#"[{"context": "MessageList", "bindings": {"x": null}}]"#,
                    "null removes nothing",
                ),
                (
                    r#"[
                        {"context": "MessageList || Reader", "bindings": {"secondary-r": "zmail::Forward"}},
                        {"context": "MessageList && !TextInput", "bindings": {"y": "zmail::Reply"}}
                    ]"#,
                    "the only key with secondary-, ctrl- or alt- of zmail::Reply",
                ),
            ] {
                let error = parse_user_keymap(source, cx).expect_err(source);
                assert!(
                    format!("{error:#}").contains(expected),
                    "{source}: {error:#}"
                );
            }
            // Adding keys for the reserved actions is fine, Cancel's too.
            parse_user_keymap(
                r#"[{"bindings": {"secondary-alt-q": "zmail::Quit"}}]"#,
                cx,
            )
            .expect("another key for Quit is accepted");
            parse_user_keymap(
                r#"[{"context": "Workspace", "bindings": {"ctrl-g": "zmail::Cancel"}}]"#,
                cx,
            )
            .expect("another key for Cancel is accepted");
        });
    }

    #[gpui::test]
    fn the_hygiene_rules_hold_with_a_user_keymap(cx: &mut TestAppContext) {
        // The bundled keymaps' rules, checked on what is bound with the
        // user's file on top.
        const WORKSPACE_PLAIN_KEYS: &[&str] = &["tab", "f5", "f6", "escape"];
        for (keymap, source) in [KeymapName::Default, KeymapName::Gmail]
            .into_iter()
            .flat_map(|keymap| [(keymap, USER_KEYMAP), (keymap, UNBINDING_KEYMAP)])
        {
            cx.update(|cx| {
                bind_with_user_keymap(source, keymap, cx);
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
                    if !chorded(binding) && !gpui::is_no_action(binding.action()) {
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

        // One that removes keys says so.
        std::fs::write(&path, UNBINDING_KEYMAP).expect("the file is written");
        cx.update(|cx| {
            assert_eq!(load_user_keymap(&store, cx), None);
            let summary = UserKeymap::get(cx)
                .and_then(UserKeymap::summary)
                .expect("Settings describes the file");
            assert!(
                summary.contains("adds 3 shortcuts and removes 5"),
                "{summary}"
            );
        });
        std::fs::write(
            &path,
            r#"[{ "context": "MessageList || Reader", "bindings": { "secondary-r": null } }]"#,
        )
        .expect("the file is written");
        cx.update(|cx| {
            // An action's only key can't be removed: the window and
            // Settings → Keyboard say which, and what to do.
            let notice = load_user_keymap(&store, cx).expect("the window says why");
            assert!(notice.contains("isn't used: it removes"), "{notice}");
            assert!(
                notice.contains("the only key of zmail::Reply; bind zmail::Reply to another key"),
                "{notice}"
            );
            let summary = UserKeymap::get(cx)
                .and_then(UserKeymap::summary)
                .expect("Settings says why");
            assert!(
                summary.contains("the only key of zmail::Reply"),
                "{summary}"
            );
            assert!(summary.contains("restart Zmail"), "{summary}");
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
