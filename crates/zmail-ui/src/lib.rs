//! Native GPUI shell for Zmail.
//!
//! The window is one [`WorkspaceView`] shell that owns a pane entity per
//! area of the screen. Each pane has its own focus handle and key context,
//! re-renders on its own, and talks to the shell through events; every
//! command is a GPUI action (see [`actions`]) bound in the default keymap.
//!
//! | Module | Content |
//! |--------|---------|
//! | `workspace` | the shell: store refresh, selection, pane coordination, action handlers |
//! | `toolbar` | the shell's toolbar and search field |
//! | `sidebar` | `SidebarView`: accounts and mailboxes |
//! | `message_list` | `MessageListView`: threads, search results, drafts, outbox; its multi-row selection and bulk bar |
//! | `reader` | `ReaderView`: the open conversation and its actions |
//! | `compose` | `ComposeView`: the draft editor; `ComposeWindow`, one window per draft; `RecipientField` chips |
//! | `account_setup` | `AccountSetupView`: first-run onboarding and the add-account flow, with autodiscovery; `AddAccountWindow`. What isn't drawing (validation, discovery, storing, Proton's steps) is `zmail-setup`, shared with the terminal UI |
//! | `mail_actions` | `MailActions`: the GPUI entity over `zmail-actions` (`MailEvent`s and undo); conversation changes written on a background writer and shown at once from `pending` (#629) |
//! | `attachments` | opening and saving received attachments (Open, Save As, Save All) |
//! | `drag` | `DraggedThreads`: conversations dragged from the list onto sidebar folders |
//! | `move_picker` | `MovePicker`: the searchable Move to… folder picker |
//! | `snooze_dialog` | Snooze…: the presets and a typed date and time, and making an account's Snoozed folder on its first snooze |
//! | `follow_up_dialog` | Remind Me If No Reply…: the presets and a typed date and time, and Cancel Reminder |
//! | `command_palette` | `CommandPalette`: Secondary+K's search over commands, folders and accounts |
//! | `cheat_sheet` | the keyboard shortcut cheat sheet, grouped from the bound keymap |
//! | `actions` | every command as a GPUI action |
//! | `keymap` | loads `keymaps/default.json` (and `keymaps/macos.json` on macOS) and the user's `keymap.json` beside the store; binds and switches the saved keymap |
//! | `menus` | `MenuModel`, the command menus; the native macOS menu bar; app-wide commands (Quit, Hide, …) |
//! | `app_menu` | `AppMenuButton`: the menu model behind a hamburger/overflow button (Windows, Linux) |
//! | `fonts` | registers the bundled Inter font on Linux |
//! | `pane` | pane focus order and the focused-pane indicator |
//! | `layout` | the responsive pane layout: breakpoints and pane widths |
//! | `motion` | reduced motion: the system setting and the Settings override |
//! | `a11y` | screen-reader roles and names (`AccessibleExt`), the AccessKit flags GPUI has no builder for, readable text, live regions (`Announcer`) |
//! | `components` | the component set: `Button`, `Menu`, `Select`, `Modal`, `ToastHost`, `SplitHandle`, `TextInput`, … and the gallery |
//! | `styles` | design tokens (type scale, spacing, density, `PlatformStyle`), `UiColors`, contrast helpers |
//! | `preferences` | loading and saving the persisted UI preferences (theme mode, sidebar, pane widths, density) |
//! | `widgets` | `toolbar_button`, `input_card`, `empty_state`, `icon`, … |
//! | `settings` | `SettingsWindow`: Accounts, Appearance, Keyboard, Privacy, Sending, About & Diagnostics |
//! | `notifications` | new-mail notifications through GPUI; a click opens the conversation |
//! | `privacy` | privacy mode (ADR 0010): the app-wide switch the list, compose windows, recipient fields and notifications follow |
//! | `store_unlock` | unlocking the encrypted store before the workspace: the "Encrypting your mail" progress window and the keychain and lost-key screens |
//! | `open_urls` | `mailto:` links from the system's open-URL event and from a second launch: a compose window each, held until the store is unlocked |

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    App, AppContext as _, AssetSource, Bounds, Entity, FocusHandle, Subscription, TitlebarOptions,
    WindowBounds, WindowDecorations, WindowOptions, point, px, size,
};
use zmail_core::{
    APP_NAME, AccountOverview, AccountSummary, AppBootstrap, DraftSummary, IdentitySummary,
    MailboxSummary, OutboxJobSummary, SearchHit, ThreadCounts, VirtualMailbox,
};
use zmail_security::SecretStore;
use zmail_store::LocalStore;
use zmail_sync::SyncService;

mod a11y;
mod styles;
use crate::styles::high_contrast::{Contrast, ContrastSetting, SystemColors};
use crate::styles::{WINDOW_HEIGHT, WINDOW_MIN_HEIGHT, WINDOW_MIN_WIDTH, WINDOW_WIDTH};

mod components;
use crate::components::TextInput;
use crate::components::title_bar::TRAFFIC_LIGHT_POSITION;
pub use components::gallery::run_gallery;
pub use settings::SettingsSection;

mod account_setup;
pub use account_setup::OnboardingStep;
mod actions;
mod app_menu;
mod attachments;
mod cheat_sheet;
mod command_palette;
mod compose;
mod delete_confirm;
mod drag;
mod follow_up_dialog;
mod fonts;
mod keymap;
mod layout;
mod mail_actions;
mod menus;
mod message_list;
mod motion;
mod move_picker;
mod notifications;
mod open_urls;
pub use open_urls::{UrlReceiver, UrlSender, url_channel};
mod outbox_detail;
mod pane;
mod preferences;
mod privacy;
mod reader;
mod refusals;
mod search;
mod send_later;
mod settings;
mod sidebar;
mod snooze_dialog;
mod store_unlock;
mod toolbar;
mod tooltip;
#[cfg(test)]
mod view_tests;
mod widgets;
mod workspace;

use crate::account_setup::AccountSetupView;
use crate::app_menu::AppMenuButton;
use crate::compose::ComposeView;
use crate::mail_actions::MailActions;
use crate::message_list::MessageListView;
use crate::reader::ReaderView;
use crate::sidebar::SidebarView;

// ---------------------------------------------------------------------------
// Top-level entry point
// ---------------------------------------------------------------------------

/// Set by [`simulate_high_contrast`].
static SIMULATE_HIGH_CONTRAST: AtomicBool = AtomicBool::new(false);

/// Draw the next [`run`] as if a Windows contrast theme (High Contrast
/// Black) were on, whatever the platform says. For
/// `zmail-app launch-ui-fixture`'s high-contrast screenshots.
pub fn simulate_high_contrast() {
    SIMULATE_HIGH_CONTRAST.store(true, Ordering::Relaxed);
}

/// Application id used for the Linux window class / Wayland app id. It
/// matches the macOS bundle identifier and the packaged desktop entry name.
pub const APP_ID: &str = "ie.unicornops.zmail";

/// What the window shows when it first opens.
///
/// Normal launches use [`InitialView::Inbox`] (a `mailto:` launch too: its
/// link comes through [`run_unlocking`]'s `urls`). The other variants
/// exist for `zmail-app launch-ui-fixture`, which
/// `scripts/capture-release-screenshot.sh --matrix` uses to put the window
/// into each state of the UI screenshot matrix without clicking through it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InitialView {
    /// The first mailbox of the first account, with its newest thread open
    /// (or the first-run onboarding when no account exists yet).
    #[default]
    Inbox,
    /// This stored draft in a compose window.
    Draft(i64),
    /// This stored draft in a compose window with Send pressed, showing
    /// what Send checks first.
    DraftSend(i64),
    /// This stored draft in a compose window with Insert Template's
    /// picker open.
    DraftTemplates(i64),
    /// This stored draft in a compose window with Send Later… asking when
    /// it goes.
    DraftSendLater(i64),
    /// This stored draft just sent from the compose pane, with the Undo
    /// Send toast showing.
    Sending(i64),
    /// This thread in the reader with an inline reply open below it.
    Reply(i64),
    /// The reader on this thread, without marking it read.
    Thread(i64),
    /// The reader on this thread with every message expanded.
    ThreadExpanded(i64),
    /// The reader on this thread with the second paragraph of its current
    /// message selected.
    ThreadSelection(i64),
    /// The reader on this thread with the open-link dialog showing for the
    /// first link of its current message.
    ThreadLinkPrompt(i64),
    /// The reader on this thread with the unsubscribe confirmation open
    /// for its newest message that offers it (#138).
    ThreadUnsubscribe(i64),
    /// The reader on this thread with its current message's More menu
    /// open (over a message shown in a web view, on macOS).
    ThreadMessageMenu(i64),
    /// The reader on this thread, scrolled down a little once its message
    /// has been laid out (a web view clipped by the list, on macOS).
    ThreadScrolled(i64),
    /// The reader on this thread, saying its message could not be
    /// downloaded.
    ThreadDownloadFailed(i64),
    /// The reader on this thread, saying it has more to download (#641).
    ThreadMoreToDownload(i64),
    /// The Add Account window over the inbox, at its provider step.
    AddAccount,
    /// The first-run onboarding at this step, even when accounts exist
    /// (the colour and first-sync steps need one).
    Onboarding(OnboardingStep),
    /// The inbox with keyboard focus in the sidebar, which opens it as an
    /// overlay in a window too narrow for the sidebar pane.
    Sidebar,
    /// The inbox with its three newest threads selected, so the bulk
    /// action bar shows.
    MultiSelect,
    /// The outbox list.
    Outbox,
    /// The Trash with this thread open, asking whether to delete it for
    /// good.
    DeleteForGood(i64),
    /// The Inbox with this thread open and Snooze… asking when it comes
    /// back.
    SnoozePicker(i64),
    /// The Snoozed view across accounts.
    Snoozed,
    /// The Inbox with this thread open and Remind Me If No Reply… asking
    /// when.
    ReminderPicker(i64),
    /// The Reminders view across accounts.
    Reminders,
    /// The last mailbox with this query searched in it.
    Search(&'static str),
    /// The last mailbox with the command palette open and this query typed
    /// into it.
    CommandPalette(&'static str),
    /// The last mailbox with the keyboard shortcut cheat sheet open.
    KeyboardShortcuts,
    /// The inbox, with the Settings window open on this section.
    Settings(SettingsSection),
    /// The inbox, with Settings → Accounts open on this account, as the
    /// sidebar's Fix… opens it.
    SettingsAccount(i64),
    /// The inbox, with Settings → Accounts open on an account and its
    /// identity editor open: on `identity_id`, or to add one when it is
    /// `None`; with `remove`, the identity's remove confirmation instead.
    SettingsIdentity {
        /// The account.
        account_id: i64,
        /// The identity, or `None` to add one.
        identity_id: Option<i64>,
        /// Open the remove confirmation instead of the editor.
        remove: bool,
    },
    /// The inbox, with Settings → Templates open and its editor open on
    /// this template, or to add one when it is `None`.
    SettingsTemplate(Option<i64>),
    /// The inbox, with Settings → Accounts open on this account and its
    /// automatic reply dialog open (#138).
    SettingsAutoReply(i64),
}

/// Runs the native Phase 4 shell on an open store.
pub fn run(
    asset_source: impl AssetSource,
    bootstrap: AppBootstrap,
    store: Arc<LocalStore>,
    sync_service: SyncService,
    secrets: Arc<dyn SecretStore>,
    initial_view: InitialView,
) {
    // `gpui_platform::application()` picks the OS backend (macOS, Windows,
    // or Linux Wayland/X11) and leaves AccessKit enabled; never switch to
    // `Application::new_inaccessible`, which turns screen readers off.
    gpui_platform::application()
        .with_assets(asset_source)
        .run(move |cx: &mut App| {
            init_app(saved_keymap(&store), &bootstrap, cx);
            if let Err(error) = open_main_window(
                MainWindow {
                    bootstrap: bootstrap.clone(),
                    store: store.clone(),
                    sync_service: sync_service.clone(),
                    secrets: secrets.clone(),
                    initial_view,
                },
                cx,
            ) {
                panic!("failed to open the Phase 4 window: {error:#}");
            }
        });
}

/// What the workspace needs besides the store, from [`run_unlocking`]'s
/// `start` once the store is open.
pub struct Started {
    /// The sync service over the unlocked store.
    pub sync_service: SyncService,
    /// Account secrets.
    pub secrets: Arc<dyn SecretStore>,
    /// The view the window opens on.
    pub initial_view: InitialView,
}

/// Runs the shell on the encrypted store at `store_path` (ADR 0005): unlocks
/// it with its key from `keychain` (encrypting an older plaintext store
/// first, with a progress window), then calls `start` and opens the
/// workspace. A store that can't be unlocked gets a window that says why;
/// it is never opened unencrypted.
///
/// Each `mailto:` link that `urls` brings, or the system sends (its
/// open-URL event), opens a compose window on a new draft filled from it;
/// one that arrives before the store is unlocked opens once the workspace
/// does (#457).
pub fn run_unlocking(
    asset_source: impl AssetSource,
    bootstrap: AppBootstrap,
    store_path: std::path::PathBuf,
    keychain: Arc<dyn zmail_store::StoreKeychain>,
    urls: UrlReceiver,
    start: impl Fn(Arc<LocalStore>) -> anyhow::Result<Started> + 'static,
) {
    let app = gpui_platform::application().with_assets(asset_source);
    // Before the app runs: macOS sends the link that launched it as soon
    // as it finishes launching.
    open_urls::register(&app, &urls);
    app.run(move |cx: &mut App| {
        init_app(
            zmail_core::preferences::KeymapName::default(),
            &bootstrap,
            cx,
        );
        open_urls::listen(urls, cx);
        let bootstrap = bootstrap.clone();
        let start = Rc::new(start);
        let unlocker = store_unlock::Unlocker::new(
            store_path.clone(),
            keychain.clone(),
            move |store, notice, cx| {
                let started = start(store.clone())?;
                signal_wake_on_system_wake(&started.sync_service, cx);
                // The keymap the store's preferences pick, now they can
                // be read, and the user's keymap file beside the store;
                // the menu bar shows their shortcuts.
                let keymap_notice = keymap::load_user_keymap(&store, cx);
                keymap::bind_keymap(saved_keymap(&store), cx);
                menus::refresh_menu_bar(cx);
                let handle = open_main_window(
                    MainWindow {
                        bootstrap: bootstrap.clone(),
                        store,
                        sync_service: started.sync_service,
                        secrets: started.secrets,
                        initial_view: started.initial_view,
                    },
                    cx,
                )?;
                // A keymap file that was ignored says so, after anything
                // the unlock had to say.
                let notice = match (notice, keymap_notice) {
                    (Some(notice), Some(keymap)) => Some(format!("{notice} {keymap}")),
                    (notice, keymap) => notice.or(keymap),
                };
                if let Some(notice) = notice {
                    let _ = handle.update(cx, |view, _, cx| view.show_status(notice, cx));
                }
                // Links that came while the store was locked open now.
                open_urls::attach(handle, cx);
                Ok(())
            },
        );
        store_unlock::start(unlocker, cx);
    });
}

/// Raises the sync service's wake signal when the system wakes from sleep
/// (#171), through GPUI's `App::on_system_wake`, so the mail watchers
/// reconnect at once instead of on the clock watchdog's next tick.
///
/// macOS (NSWorkspace's wake notification) and Windows
/// (`PBT_APMRESUMEAUTOMATIC`) only. On Linux, GPUI's hook listens to the
/// same logind signal as `zmail-app`'s own D-Bus watcher, which also
/// serves the terminal UI and watches NetworkManager, so using both would
/// signal every resume twice.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn signal_wake_on_system_wake(sync_service: &SyncService, cx: &mut App) {
    let sync_service = sync_service.clone();
    // For the app's lifetime: one wake signal per system wake, which the
    // platform sends once per resume.
    cx.on_system_wake(move |_| sync_service.signal_wake())
        .detach();
}

/// See the macOS and Windows version: Linux has `zmail-app`'s watcher.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn signal_wake_on_system_wake(_sync_service: &SyncService, _cx: &mut App) {}

/// Opens only the unlock window, on `phase`, for the screenshot fixture.
pub fn run_unlock_fixture(
    asset_source: impl AssetSource,
    bootstrap: AppBootstrap,
    phase: UnlockFixture,
) {
    gpui_platform::application()
        .with_assets(asset_source)
        .run(move |cx: &mut App| {
            init_app(
                zmail_core::preferences::KeymapName::default(),
                &bootstrap,
                cx,
            );
            store_unlock::show_fixture(phase.phase(), cx);
        });
}

/// The unlock window states the screenshot fixture can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnlockFixture {
    /// Encrypting an older store, part way through.
    Encrypting,
    /// The keychain is locked.
    Keychain,
    /// The store's key is gone.
    Unreadable,
    /// An unencrypted database is where the encrypted store was.
    Replaced,
}

impl UnlockFixture {
    fn phase(self) -> store_unlock::UnlockPhase {
        match self {
            Self::Encrypting => {
                store_unlock::UnlockPhase::Working(Some(zmail_store::MigrationProgress::Database {
                    written: 420,
                    total: 1000,
                }))
            }
            Self::Keychain => store_unlock::UnlockPhase::KeychainUnavailable(
                "failed to load the mail store key: the keychain is locked".to_owned(),
            ),
            Self::Unreadable => store_unlock::UnlockPhase::Unreadable,
            Self::Replaced => store_unlock::UnlockPhase::Replaced,
        }
    }
}

/// App-wide setup before any window: fonts, the keymap, the menus and the
/// contrast setting, and the component theme for windows that open before
/// the workspace (which keeps it in sync after).
fn init_app(keymap: zmail_core::preferences::KeymapName, bootstrap: &AppBootstrap, cx: &mut App) {
    fonts::register_ui_font(cx);
    keymap::bind_keymap(keymap, cx);
    // After the keymap: the macOS menu bar reads key equivalents from it.
    menus::init(cx);
    // Before the first frame: the palette follows the platform's contrast
    // setting (or the screenshot fixture's simulation).
    if SIMULATE_HIGH_CONTRAST.load(Ordering::Relaxed) {
        ContrastSetting::simulate(Contrast::System(SystemColors::HIGH_CONTRAST_BLACK), cx);
    } else {
        ContrastSetting::refresh(cx);
    }
    components::ComponentTheme::sync(&bootstrap.theme, cx);
    // Before any window or notification: Windows groups windows and
    // attributes toasts by this id, and Linux names notifications by it.
    cx.set_app_identity(APP_ID, APP_NAME);
}

/// The main window's view and its services.
struct MainWindow {
    bootstrap: AppBootstrap,
    store: Arc<LocalStore>,
    sync_service: SyncService,
    secrets: Arc<dyn SecretStore>,
    initial_view: InitialView,
}

/// Opens the main window on the workspace.
fn open_main_window(
    main: MainWindow,
    cx: &mut App,
) -> anyhow::Result<gpui::WindowHandle<WorkspaceView>> {
    let MainWindow {
        bootstrap,
        store,
        sync_service,
        secrets,
        initial_view,
    } = main;
    let notifier = notifications::start(cx);
    sync_service.set_notifier(notifier.clone());
    let bounds = Bounds::centered(None, size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)), cx);
    // The add-account flow reads these from any window.
    cx.set_global(account_setup::AccountSetupServices {
        store: store.clone(),
        secrets: secrets.clone(),
        sync_service: sync_service.clone(),
        network: zmail_autodiscover::Network::system(),
    });

    cx.open_window(
        WindowOptions {
            // Zmail draws its own title bar (`components::title_bar`) with
            // the toolbar inside it: transparent over the traffic lights on
            // macOS, custom caption buttons on Windows, and a client-side
            // header bar on Linux when the compositor supports it.
            titlebar: Some(TitlebarOptions {
                title: Some(APP_NAME.into()),
                appears_transparent: true,
                traffic_light_position: Some(point(
                    px(TRAFFIC_LIGHT_POSITION.0),
                    px(TRAFFIC_LIGHT_POSITION.1),
                )),
            }),
            // The title bar moves the window itself (`start_window_move`),
            // so AppKit must not also drag it or delay its clicks (macOS
            // only).
            app_owns_titlebar_drag: true,
            window_decorations: Some(window_decorations()),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(WINDOW_MIN_WIDTH), px(WINDOW_MIN_HEIGHT))),
            // Matches the macOS bundle id and the packaged
            // `ie.unicornops.zmail.desktop`, so Linux docks (StartupWMClass
            // / Wayland app id) find the window.
            app_id: Some(APP_ID.to_owned()),
            ..Default::default()
        },
        move |window, cx| {
            cx.new(|cx| {
                WorkspaceView::new(
                    bootstrap,
                    store,
                    sync_service,
                    secrets,
                    notifier,
                    initial_view,
                    window,
                    cx,
                )
            })
        },
    )
}

/// The keymap saved in the UI preferences. An unreadable record means the
/// standard keymap; the workspace reports the store error when it loads the
/// rest of the preferences.
fn saved_keymap(store: &LocalStore) -> zmail_core::preferences::KeymapName {
    store
        .ui_preferences()
        .map(|preferences| preferences.keymap)
        .unwrap_or_default()
}

/// The decorations to ask the window system for (only Linux reads this;
/// macOS and Windows ignore it). `Window::window_decorations` says which
/// the window actually got.
///
/// - GNOME on Wayland has no server-side decorations, so GPUI always draws
///   client-side ones there, whatever is asked for.
/// - KDE draws its own (Breeze) title bars and supports them on Wayland and
///   X11, so Zmail asks for server-side decorations there.
/// - Elsewhere it asks for client-side ones; X11 without a compositor (or a
///   window manager without `_GTK_FRAME_EXTENTS`) falls back to the window
///   manager's title bar.
///
/// `ZMAIL_WINDOW_DECORATIONS=server` or `=client` overrides the choice.
pub(crate) fn window_decorations() -> WindowDecorations {
    decorations_for(
        std::env::var("ZMAIL_WINDOW_DECORATIONS").ok().as_deref(),
        std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref(),
    )
}

/// [`window_decorations`] for the given override and desktop.
fn decorations_for(requested: Option<&str>, desktop: Option<&str>) -> WindowDecorations {
    match requested {
        Some("server") => WindowDecorations::Server,
        Some("client") => WindowDecorations::Client,
        _ if desktop
            .unwrap_or_default()
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("KDE")) =>
        {
            WindowDecorations::Server
        }
        _ => WindowDecorations::Client,
    }
}

// ---------------------------------------------------------------------------
// Enums shared across modules
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListMode {
    Mail,
    Search,
    Drafts,
    Outbox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetailMode {
    Reader,
    Compose,
    /// The selected Outbox message, beside the Outbox.
    Outbox,
}

// ---------------------------------------------------------------------------
// WorkspaceView — the shell that owns the panes
// ---------------------------------------------------------------------------

/// The window's root view. It reads the local store, keeps the selection,
/// pushes what each pane shows into it, and handles the commands that span
/// panes (replying needs the selected thread and the account's identities,
/// for example). See `workspace.rs`.
struct WorkspaceView {
    bootstrap: AppBootstrap,
    store: Arc<LocalStore>,
    sync_service: SyncService,
    notifier: Arc<notifications::MailNotifier>,
    /// The root focus handle (`Workspace` key context).
    focus_handle: FocusHandle,
    mail_actions: Entity<MailActions>,
    /// The conversation changes queued and not yet written, which every
    /// read from the store is patched with (`MailActions::pending`, #629).
    pending_writes: std::rc::Rc<std::cell::RefCell<mail_actions::Pending>>,
    sidebar: Entity<SidebarView>,
    message_list: Entity<MessageListView>,
    reader: Entity<ReaderView>,
    compose: Entity<ComposeView>,
    outbox_detail: Entity<outbox_detail::OutboxDetailView>,
    /// The first-run onboarding, which fills the window instead of the
    /// panes until it finishes. Present when the window opened with no
    /// account.
    onboarding: Option<(Entity<AccountSetupView>, Subscription)>,
    /// The toolbar search field.
    search_query: Entity<TextInput>,
    /// The command menu button (Windows and Linux; macOS uses the menu
    /// bar).
    app_menu: Entity<AppMenuButton>,
    /// Undo toasts at the bottom of the window.
    toasts: Entity<components::ToastHost>,
    /// The command palette, while it is open.
    command_palette: Option<command_palette::OpenPalette>,
    /// The palette's modal (focus trap and restore).
    palette_modal: components::ModalState,
    /// The keyboard shortcut cheat sheet's modal.
    shortcuts_modal: components::ModalState,
    /// The question before a delete that cannot be undone.
    delete_confirm: delete_confirm::DeleteConfirm,
    /// Snooze…'s choice of when conversations come back.
    snooze_dialog: snooze_dialog::SnoozeDialog,
    /// Remind Me If No Reply…'s choice of when.
    follow_up_dialog: follow_up_dialog::FollowUpDialog,
    /// What the open cheat sheet lists, read from the keymap as it opened.
    shortcut_groups: Vec<cheat_sheet::ShortcutGroup>,
    /// Opening and saving attachments: the warning before opening a
    /// program, and where Save As starts.
    attachments: attachments::AttachmentState,
    /// The toast offering to undo the latest mail change, and that change.
    undo_toast: Option<(components::ToastId, mail_actions::UndoId)>,
    /// Outbox jobs that were waiting to send when the window opened, so
    /// queued in an earlier session (for example during its Undo Send
    /// window). A toast says so once they have gone.
    last_session_jobs: Vec<i64>,
    /// The inline reply below a conversation, if one is open. The reader
    /// shows it while that conversation is open.
    inline_reply: Option<workspace::InlineReply>,
    /// The open compose windows, by draft, with the subscriptions to their
    /// editors.
    compose_windows: std::collections::HashMap<
        i64,
        (
            gpui::WindowHandle<compose::ComposeWindow>,
            [Subscription; 2],
        ),
    >,
    /// Set while a store refresh for mail events is queued, so a change to
    /// many threads refreshes once.
    mail_refresh_queued: bool,
    account: Option<AccountOverview>,
    accounts: Vec<AccountSummary>,
    identities: Vec<IdentitySummary>,
    /// Every account's mailboxes, for the sidebar.
    all_mailboxes: Vec<MailboxSummary>,
    /// The selected account's mailboxes.
    mailboxes: Vec<MailboxSummary>,
    /// The drafts Drafts lists: being written, or failed to send.
    drafts: Vec<DraftSummary>,
    /// Every draft not sent yet, so the Outbox rows can name theirs.
    unsent_drafts: Vec<DraftSummary>,
    /// The messages not sent yet; a sent message leaves the Outbox.
    outbox_jobs: Vec<OutboxJobSummary>,
    search_results: Vec<SearchHit>,
    /// The query that produced `search_results`, shown in the list header
    /// (the search field itself may have been edited since).
    search_results_query: String,
    /// The query the latest search runs, whose results may still be
    /// loading (`search_results_query` is the one they show).
    search_pending_query: String,
    /// Where the shown search looks (folder, account or every account)
    /// and its running server searches.
    search_context: search::SearchContext,
    /// The live search waiting for typing to pause (see `search.rs`). Each
    /// edit replaces it, which cancels the one before.
    search_typing: gpui::Task<()>,
    /// The local search read running in the background. A newer read
    /// replaces it, which cancels it.
    search_read: gpui::Task<()>,
    /// The search generation whose results Down in the search field is
    /// waiting for, to select the first when they arrive.
    search_select_first: Option<u64>,
    /// The account the shell acts on: the selected mailbox's, or in a
    /// virtual mailbox the open thread's.
    selected_account_id: Option<i64>,
    /// The mailbox the list shows, or in a virtual mailbox the open
    /// thread's mailbox.
    selected_mailbox_id: Option<i64>,
    /// Set while the list shows a virtual mailbox (the Unified Inbox,
    /// Flagged, Sent) instead of `selected_mailbox_id`.
    virtual_mailbox: Option<VirtualMailbox>,
    /// The virtual mailbox's thread counts, read with the rest of the
    /// store state.
    virtual_counts: ThreadCounts,
    /// The quiet notice of each account whose automatic replies are on
    /// or will be, for the sidebar (#138).
    auto_reply_notices: std::collections::HashMap<i64, String>,
    /// Unread conversations in Flagged, for the sidebar.
    flagged_unread: usize,
    /// The Reminders view's counts, for the sidebar.
    reminder_counts: ThreadCounts,
    /// The sidebar's counts being read in the background after a change
    /// (`WorkspaceView::read_sidebar_counts`, #633), if they are.
    sidebar_counts_read: Option<gpui::Task<()>>,
    /// Another change came while `sidebar_counts_read` ran, so the counts
    /// are read again when it finishes.
    sidebar_counts_wanted: bool,
    /// Reads of the sidebar's counts started, numbering them, and the
    /// number of the read the sidebar shows: an older read never replaces
    /// a newer one's counts.
    sidebar_counts_started: u64,
    sidebar_counts_shown: u64,
    /// Collapsed accounts and folders in the sidebar (persisted).
    sidebar_tree: zmail_core::preferences::SidebarTree,
    selected_thread_id: Option<i64>,
    /// The message list's multi-row selection; empty unless more than one
    /// row is selected. The conversation commands then act on all of them.
    list_selection: message_list::ListSelection,
    selected_draft_id: Option<i64>,
    selected_outbox_job_id: Option<i64>,
    list_mode: ListMode,
    detail_mode: DetailMode,
    /// The last error. It stays until the user dismisses it.
    store_error: Option<String>,
    /// The conversation whose message bodies failed to download, and
    /// what kind of failure it was: the reader says so, with Retry.
    body_download_failed: Option<(i64, zmail_setup::accounts::DownloadFailure)>,
    /// The conversation whose download stopped at its batch budget with
    /// messages still to download (#641): the reader says so, with
    /// Download More.
    body_download_more: Option<i64>,
    /// What a screen reader is told about changes nothing has focus on:
    /// sync status and search result counts.
    announcer: a11y::Announcer,
    /// A transient status message; [`WorkspaceView::show_status`] clears it
    /// after a few seconds.
    status_message: Option<String>,
    /// Bumped by every status message so only the latest one's timer
    /// clears it.
    status_generation: u64,
    /// The selected thread's view, loaded once per selection or store
    /// refresh instead of on every frame.
    thread_view_cache: Option<zmail_core::ThreadView>,
    refresh_scheduled: bool,
    /// Bumped by every store refresh, so a periodic refresh that read the
    /// store in the background applies only if none ran since it started.
    refresh_generation: u64,
    /// The periodic refresh reading the store in the background, if one is
    /// (`WorkspaceView::refresh_in_background`, #625).
    background_refresh: Option<gpui::Task<()>>,
    /// Changes landed while `background_refresh` read, or what it read
    /// was dropped: the store is read again in the background when it
    /// finishes (#629).
    background_refresh_wanted: bool,
    /// A queued change that took the selection from a conversation: the
    /// change, the conversation and its mailbox, and the one selected
    /// instead, so a change that fails puts the selection back while the
    /// user has not moved it since (#629).
    selection_moved_by: Option<(u64, i64, i64, Option<i64>)>,
    /// Test instrumentation: periodic refreshes started.
    #[cfg(test)]
    periodic_refreshes: u64,
    /// Set while the user's saved theme mode forces light or dark; while
    /// unset the theme follows the system light/dark appearance.
    theme_overridden: bool,
    /// The bundled theme variants the app started with (`bootstrap.theme`
    /// is the active one).
    bundled_themes: [zmail_core::ThemeSummary; 2],
    /// The Zed theme family imported in Settings → Appearance, whose
    /// variants replace the bundled ones.
    imported_theme: Option<zmail_theme::ImportedTheme>,
    /// 12- or 24-hour clock for list and reader dates, from the locale.
    hour_cycle: zmail_core::time::HourCycle,
    /// Whether the user hid the sidebar (persisted in the UI preferences).
    sidebar_collapsed: bool,
    /// Message-list row density (persisted).
    density: zmail_core::preferences::Density,
    /// Whether the reader sits beside the list, below it, or replaces it
    /// (persisted).
    reading_pane: zmail_core::preferences::ReadingPanePosition,
    /// Which sender-safety warnings the reader shows (persisted).
    sender_warnings: zmail_core::preferences::SenderWarnings,
    /// Messages whose remote content the user chose to load ("Load remote
    /// content", ADR 0006): for this session only, never stored.
    remote_content_messages: std::collections::HashSet<i64>,
    /// Whether animations follow the system or are forced on or off
    /// (persisted).
    motion: zmail_core::preferences::MotionMode,
    /// The running read of the system's reduce-motion setting; a newer
    /// read replaces it.
    system_motion_read: gpui::Task<()>,
    /// Text size in percent (persisted); every window's rem size follows
    /// it.
    text_size: u16,
    /// The user's sidebar width (persisted); the layout clamps it to
    /// what the window fits.
    sidebar_width: f32,
    /// The user's message-list width (persisted).
    list_width: f32,
    /// The user's message-list height with the reader below it
    /// (persisted); the layout clamps it to what the window fits.
    list_height: f32,
    /// Bumped by every pane resize so only the last one's timer saves.
    pane_widths_generation: u64,
    /// Whether the sidebar is open as an overlay (when it is not a pane).
    sidebar_overlay_open: bool,
    /// The pane the single-pane layout shows.
    single_pane: layout::SinglePane,
    /// The window's content width, which the pane layout follows.
    viewport_width: f32,
    /// The window's content height, which the list's height above the
    /// reader follows.
    viewport_height: f32,
    _subscriptions: Vec<Subscription>,
}

#[cfg(test)]
mod tests {
    use gpui::WindowDecorations;

    use super::decorations_for;

    #[test]
    fn kde_gets_its_own_title_bar_and_the_rest_draw_one() {
        let is_server = |requested, desktop| {
            matches!(
                decorations_for(requested, desktop),
                WindowDecorations::Server
            )
        };
        assert!(!is_server(None, Some("GNOME")));
        assert!(!is_server(None, Some("ubuntu:GNOME")));
        assert!(!is_server(None, None));
        assert!(is_server(None, Some("KDE")));
        assert!(is_server(Some("server"), Some("GNOME")));
        assert!(!is_server(Some("client"), Some("KDE")));
    }
}
