//! The terminal UI's state and what each key, click and tick does.
//!
//! [`App`] never touches the terminal. It reads the store, changes its own
//! state, and asks the runner (`lib.rs`) for anything that leaves the
//! process as an [`Effect`]: a copy, the bell, mouse capture, opening a
//! link. Drawing is in `view.rs`. Tests drive it with events and draw it
//! on ratatui's `TestBackend`.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use zmail_actions::MailActions;
use zmail_autodiscover::Network;
use zmail_core::{
    AccountSummary, MailboxRole, MailboxSelection, SearchHit, SearchScope, SyncPhase,
    ThreadSummary, VirtualMailbox,
    preferences::{CopyClipboard, PrivacyPreferences, TerminalPreferences},
    search::{SHORT_PREFIX_SETTLE, live_query},
    text::count_noun,
    time::HourCycle,
};
use zmail_notify::NewMailBatch;
use zmail_security::{SecretStore, terminal::sanitize_line};
use zmail_store::{LocalStore, Refusal};
use zmail_sync::{SYNCS_ELSEWHERE, SyncService};

use crate::{
    accounts::{AddAccount, EditAccount, SetupEvent},
    compose::{Compose, Confirm, PathPrompt, PendingSend, Pico},
    data::{Folder, FolderRow, IndexEntry, LocalFolder, folder_rows, index_entries},
    downloads::Opening,
    links::misleading_host,
    message::{self, Conversation},
    outbox::OutboxRow,
    pane::{DrawnPane, PaneId, Point, Selection, logical_line, selected_text, word_at},
    text,
    triage::{SavePrompt, Triage},
};

/// How often the store is read again, as the GUI does.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// Conversations read into the Message Index at a time.
const INDEX_PAGE: usize = 500;
/// Clicks closer together than this count as a double or triple click.
const MULTI_CLICK: Duration = Duration::from_millis(400);
/// Lines the mouse wheel scrolls.
const WHEEL_LINES: usize = 3;
/// The narrowest terminal with room for the preview pane.
pub const PREVIEW_MIN_WIDTH: u16 = 120;
/// What the status line says with no account: `S` goes straight to Add.
pub const NO_ACCOUNTS: &str = "No accounts yet: press S to add one";

/// The current time with the viewer's UTC offset.
pub type Clock = Arc<dyn Fn() -> zmail_core::time::ZonedDateTime + Send + Sync>;

/// What the terminal and session can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Environment {
    /// Colours are allowed (`NO_COLOR` is not set).
    pub color: bool,
    /// The terminal takes UTF-8, so box drawing can be used.
    pub unicode: bool,
    /// The session runs over SSH.
    pub over_ssh: bool,
    /// Running on macOS.
    pub macos: bool,
}

impl Environment {
    /// Reads the environment: `NO_COLOR`, the locale's character set, and
    /// `SSH_CONNECTION`/`SSH_TTY`.
    pub fn detect() -> Self {
        let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .filter_map(|name| std::env::var(name).ok())
            .find(|value| !value.is_empty());
        let unicode = cfg!(windows)
            || locale.is_none_or(|locale| {
                let locale = locale.to_ascii_lowercase();
                locale.contains("utf-8") || locale.contains("utf8")
            });
        Self {
            color: !set("NO_COLOR"),
            unicode,
            over_ssh: crate::clipboard::over_ssh(),
            macos: cfg!(target_os = "macos"),
        }
    }
}

/// Something the app asks of the terminal or the system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Put this text on the clipboard.
    Copy(String),
    /// Ring the terminal bell.
    Bell,
    /// Turn mouse capture on or off.
    MouseCapture(bool),
    /// Open this (checked) address with the system's opener.
    Open(String),
    /// Clear and redraw the whole screen.
    Redraw,
    /// Hand the message text to the external editor (opt-in), and give
    /// what it saved to [`App::external_edit_done`].
    Edit {
        /// The editor and its arguments.
        command: Vec<String>,
        /// The text.
        text: String,
    },
}

/// The screens, Alpine's hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// The Main Menu.
    MainMenu,
    /// The Folder List.
    FolderList,
    /// The Message Index.
    Index,
    /// Message Text.
    Message,
    /// Setup.
    Setup,
    /// Help.
    Help,
    /// Compose, Pico-style.
    Compose,
    /// The postponed messages.
    Postponed,
    /// The Outbox.
    Outbox,
    /// Setup → Accounts, Alpine's collection list.
    Accounts,
    /// Adding an account, step by step.
    AddAccount,
    /// Changing an account.
    EditAccount,
    /// The Attachment Index: the open conversation's attachments, to save.
    Attachments,
}

/// A command: what a key or a click on the command bar does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    /// Help for this screen.
    Help,
    /// Up a level.
    Back,
    /// Open what the cursor is on.
    Select,
    /// The previous item.
    Prev,
    /// The next item.
    Next,
    /// Up a page.
    PageUp,
    /// Down a page.
    PageDown,
    /// Search (WhereIs).
    WhereIs,
    /// Group the index by conversation, or not.
    Threads,
    /// Show or hide the preview pane.
    Preview,
    /// To the Main Menu.
    MainMenu,
    /// To the Folder List.
    FolderList,
    /// To the Message Index.
    Index,
    /// To Setup.
    Setup,
    /// Compose a message (or continue a postponed one).
    Compose,
    /// Reply (asking whether to reply to all).
    Reply,
    /// Forward.
    Forward,
    /// To the Outbox.
    Outbox,
    /// Send a failed message again (the Outbox).
    Retry,
    /// Forget the keys saved for the recipient whose keys stopped a
    /// message, after a warning, and send it again (the Outbox, #649).
    ForgetKeys,
    /// Take a queued message back (the Outbox).
    CancelSend,
    /// Delete a postponed message.
    DeleteDraft,
    /// A Pico command on the Compose screen.
    Pico(Pico),
    /// The address book (a later phase).
    AddressBook,
    /// Quit, after asking.
    Quit,
    /// The next page of commands.
    OtherCmds,
    /// The next link in the message.
    NextLink,
    /// The previous link in the message.
    PrevLink,
    /// Set the mark for a keyboard selection.
    Mark,
    /// Copy the selection.
    Copy,
    /// To the first line or item.
    Home,
    /// To the last line or item.
    End,
    /// Delete to the Trash.
    Delete,
    /// Undo the last triage command.
    Undo,
    /// Archive.
    Archive,
    /// Save (move) to a folder.
    Save,
    /// Flag or unflag.
    Flag,
    /// Mark read or unread.
    ReadState,
    /// Snooze: back in the Inbox, unread, at a time picked (#138).
    Snooze,
    /// Unsnooze: back in the Inbox now (the Snoozed folder or view).
    Unsnooze,
    /// Select the message under the cursor, or not.
    ToggleSelected,
    /// Apply the next command to the selected messages.
    Apply,
    /// Complete the folder name.
    Complete,
    /// Setup → Accounts.
    Accounts,
    /// Add an account.
    AddAccount,
    /// Change the account under the cursor.
    ChangeAccount,
    /// Delete the account under the cursor (asked).
    DeleteAccount,
    /// The Attachment Index of the open conversation.
    Attachments,
    /// Save the attachment under the cursor.
    SaveAttachment,
    /// Save every attachment into a folder.
    SaveAllAttachments,
    /// Hide the sender-safety warning in view ("Looks safe").
    LooksSafe,
    /// Download the rest of the conversation, or try a failed download
    /// again (the desktop app's Download More and Retry, #665).
    DownloadMore,
    /// Unsubscribe from the mailing list of the newest message that
    /// offers it, after asking (#138).
    Unsubscribe,
    /// The command palette: every command of this screen, searchable.
    Palette,
    /// Privacy mode on or off (ADR 0010): only the message under the
    /// cursor shows its sender and subject.
    Privacy,
    /// The key itself, for a screen whose form takes keys (Add, Change):
    /// its code, and whether with Control.
    Press(KeyCode, bool),
}

impl Cmd {
    /// What the command does, in words, for the command palette.
    pub fn description(self) -> &'static str {
        match self {
            Self::Help => "Help for this screen",
            Self::Back => "Go up a level",
            Self::Select => "Open or choose what the cursor is on",
            Self::Prev => "The previous item",
            Self::Next => "The next item",
            Self::PageUp => "Up a page",
            Self::PageDown => "Down a page",
            Self::WhereIs => "Search: WhereIs",
            Self::Threads => "List conversations or single messages",
            Self::Preview => "Show or hide the preview pane",
            Self::MainMenu => "Go to the Main Menu",
            Self::FolderList => "Go to the Folder List",
            Self::Index => "Go to the Message Index",
            Self::Setup => "Go to Setup",
            Self::Compose => "Write a new message",
            Self::Reply => "Reply to the message",
            Self::Forward => "Forward the message",
            Self::Outbox => "Go to the Outbox",
            Self::Retry => "Send a failed message again",
            Self::ForgetKeys => "Forget a recipient's saved keys and send again",
            Self::CancelSend => "Take a queued message back",
            Self::DeleteDraft => "Delete the postponed message",
            Self::AddressBook => "The address book",
            Self::Quit => "Leave Zmail",
            Self::OtherCmds => "More commands on the command bar",
            Self::NextLink => "Move to the next link",
            Self::PrevLink => "Move to the previous link",
            Self::Mark => "Set the mark, to select text with the arrow keys",
            Self::Copy => "Copy the selection",
            Self::Home => "To the first line or item",
            Self::End => "To the last line or item",
            Self::Delete => "Delete: to the Trash, or for good after asking",
            Self::Undo => "Undo the last change",
            Self::Archive => "Archive the conversation",
            Self::Save => "Save (move) to a folder",
            Self::Flag => "Flag or unflag",
            Self::ReadState => "Mark read or unread",
            Self::Snooze => "Snooze: back in the Inbox, unread, at a time you pick",
            Self::Unsnooze => "Unsnooze: back in the Inbox now",
            Self::ToggleSelected => "Select the message, or not",
            Self::Apply => "Apply the next command to the selected messages",
            Self::Complete => "Complete the name",
            Self::Accounts => "Your mail accounts",
            Self::AddAccount => "Add a mail account",
            Self::ChangeAccount => "Change the account",
            Self::DeleteAccount => "Delete the account from this computer",
            Self::Attachments => "List the attachments, to save them",
            Self::SaveAttachment => "Save the attachment",
            Self::SaveAllAttachments => "Save every attachment into a folder",
            Self::LooksSafe => "Looks safe: hide the sender warning",
            Self::DownloadMore => "Download More: the rest of the conversation, or try again",
            Self::Unsubscribe => "Unsubscribe from the mailing list, after asking",
            Self::Palette => "Every command of this screen, searchable",
            Self::Privacy => "Privacy mode: hide every message but the one under the cursor",
            Self::Pico(_) | Self::Press(..) => "",
        }
    }
}

/// A command bar entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandEntry {
    /// The key shown: the built-in one, the user's (the keymap file), or
    /// none when the user's keymap took the key away.
    pub key: std::borrow::Cow<'static, str>,
    /// What it does.
    pub label: &'static str,
    /// The command.
    pub cmd: Cmd,
}

pub(crate) const fn entry(key: &'static str, label: &'static str, cmd: Cmd) -> CommandEntry {
    CommandEntry {
        key: std::borrow::Cow::Borrowed(key),
        label,
        cmd,
    }
}

/// A question or a text field on the status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prompt {
    /// "Really quit Zmail?"
    Quit,
    /// Open link `index`, after showing its address.
    OpenLink(usize),
    /// A text field.
    Text {
        /// What it is for.
        purpose: TextPurpose,
        /// What has been typed or pasted.
        input: String,
    },
    /// Which command to apply to the selected messages.
    Apply,
    /// The folder to save to.
    Save(SavePrompt),
    /// When snoozed conversations come back (#138).
    Snooze(crate::snooze::SnoozePrompt),
    /// "Reply to all recipients?"
    ReplyAll {
        /// The conversation.
        thread_id: i64,
        /// Its account.
        account_id: i64,
        /// The message replied to, or the newest.
        message_id: Option<i64>,
    },
    /// "Continue postponed composition?"
    Postponed,
    /// A question about the draft being written.
    Confirm(Confirm),
    /// A file to attach or read in, or where to save an attachment, with
    /// Tab completion.
    Path(PathPrompt),
    /// The command palette (`:`).
    Palette(crate::palette::Palette),
    /// "Replace it?" when saving an attachment over a file.
    ReplaceFile {
        /// The save prompt, to go back to.
        prompt: PathPrompt,
        /// The file that is there.
        path: std::path::PathBuf,
    },
    /// "Delete these conversations for good?", before a delete that
    /// cannot be undone.
    DeleteForGood {
        /// The conversations.
        thread_ids: Vec<i64>,
        /// How many of them go for good; the rest move to the Trash.
        permanent: usize,
    },
    /// "Unsubscribe from this list?" (#138).
    Unsubscribe {
        /// The message whose list it is.
        message_id: i64,
        /// What is offered.
        offer: Box<zmail_security::unsubscribe::Unsubscribe>,
    },
    /// "Forget the saved keys for … and send?" (#649): the warning before
    /// the keys saved for a recipient are forgotten and the message is
    /// sent again, maybe unencrypted.
    ForgetSavedKeys {
        /// The outbox job.
        job_id: i64,
        /// The recipient whose saved keys stopped it.
        recipient: String,
    },
    /// "Remove this account from this computer?"
    RemoveAccount {
        /// The account.
        account_id: i64,
        /// The unsent mail and drafts that go with it.
        lines: Vec<String>,
    },
    /// "Remove this identity from Zmail?"
    RemoveIdentity {
        /// The identity.
        identity_id: i64,
        /// Its address, filtered.
        email: String,
        /// What goes and what stays (`identity_editor::removal_text`).
        note: String,
        /// `S` removes it from the server too.
        everywhere: bool,
    },
    /// "Update the server too?" after saving an identity, or "Create it
    /// on the server too?" after adding one.
    IdentityToServer {
        /// The identity.
        identity_id: i64,
        /// Its address, filtered.
        email: String,
        /// It was added, so it is created there.
        create: bool,
    },
}

/// What a text field on the status line is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextPurpose {
    /// Searching the Message Index.
    SearchIndex,
    /// Finding text in Message Text.
    FindInMessage,
    /// Finding a folder by name.
    FindFolder,
    /// Setup's copy command.
    CopyCommand,
    /// Finding text in the body of a message being written.
    FindInBody,
    /// When the message being written is sent (Send Later).
    SendLater,
}

impl TextPurpose {
    /// The field's label.
    pub fn label(self) -> &'static str {
        match self {
            Self::SearchIndex => "WhereIs (words, from:, has:attachment, before:)",
            Self::FindInMessage => "Find in message",
            Self::FindFolder => "Folder name",
            Self::CopyCommand => "Copy command (empty for the default)",
            Self::FindInBody => "Where is",
            Self::SendLater => {
                "Send later (1 tomorrow 08:00, 2 tomorrow 13:00, 3 Monday 08:00, or a date)"
            }
        }
    }
}

/// Setup's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupRow {
    /// Mouse capture.
    Mouse,
    /// The new-mail bell.
    Bell,
    /// The preview pane.
    Preview,
    /// Conversation grouping.
    Threads,
    /// ASCII drawing.
    Ascii,
    /// OSC 52's clipboard.
    Clipboard,
    /// The copy command.
    CopyCommand,
    /// Starting in privacy mode (`H` turns it on and off).
    PrivacyAtStart,
    /// The external editor (opt-in).
    ExternalEditor,
}

/// Setup's rows, in order.
pub const SETUP_ROWS: [SetupRow; 9] = [
    SetupRow::Mouse,
    SetupRow::Bell,
    SetupRow::Preview,
    SetupRow::Threads,
    SetupRow::Ascii,
    SetupRow::Clipboard,
    SetupRow::CopyCommand,
    SetupRow::PrivacyAtStart,
    SetupRow::ExternalEditor,
];

/// The Main Menu's items: key, name, description, command.
/// The address book isn't in the terminal yet, so it isn't listed.
pub const MENU_ITEMS: [(&str, &str, &str, Cmd); 7] = [
    ("?", "HELP", "Get help using Zmail", Cmd::Help),
    (
        "C",
        "COMPOSE MESSAGE",
        "Compose and send a message",
        Cmd::Compose,
    ),
    (
        "I",
        "MESSAGE INDEX",
        "View messages in current folder",
        Cmd::Index,
    ),
    (
        "L",
        "FOLDER LIST",
        "Select a folder to view",
        Cmd::FolderList,
    ),
    (
        "T",
        "OUTBOX",
        "Messages waiting to send, or that failed",
        Cmd::Outbox,
    ),
    ("S", "SETUP", "Configure Zmail options", Cmd::Setup),
    ("Q", "QUIT", "Leave Zmail", Cmd::Quit),
];

/// The Message Index's state.
#[derive(Debug, Default)]
pub struct IndexState {
    /// The conversations read so far, newest first.
    pub threads: Vec<ThreadSummary>,
    /// Conversations in the folder.
    pub total: usize,
    /// The rows shown.
    pub entries: Vec<IndexEntry>,
    /// The row the cursor is on.
    pub cursor: usize,
    /// The search the index shows, instead of the folder: the WhereIs
    /// field as it is typed, then the query Enter ran.
    pub search: Option<String>,
    /// The query the rows are the results of (trimmed), or `None` for
    /// the folder. While typing it can be `search` without a short last
    /// word ([`live_query`]), or the results of earlier text.
    pub shown: Option<String>,
    /// While typing a search with a short last word: when the whole
    /// query runs, unless typing goes on ([`SHORT_PREFIX_SETTLE`]).
    pub settle_at: Option<Instant>,
    /// In the Snoozed folder or view: when each conversation listed comes
    /// back, by thread, as stored (UTC); one missing was snoozed on
    /// another device. `None` elsewhere.
    pub wake_times: Option<HashMap<i64, String>>,
}

/// Message Text's state.
#[derive(Debug)]
pub struct MessageState {
    /// The conversation.
    pub conversation: Conversation,
    /// The message to show first, for a single-message row.
    pub focus: Option<i64>,
    /// Whether the focus has been scrolled to.
    pub focused: bool,
    /// The link Tab moved to.
    pub selected_link: Option<usize>,
    /// The text Find looks for.
    pub find: Option<String>,
    /// The keyboard selection's caret, while the mark is set.
    pub caret: Option<Point>,
    /// Where each message starts on screen, as last drawn: a reply goes to
    /// the one being read.
    pub drawn_starts: Vec<(i64, usize)>,
    /// Where each sender-safety warning starts on screen, as last drawn:
    /// "Looks safe" hides the one in view.
    pub drawn_warnings: Vec<(i64, usize)>,
}

/// The mouse button's state.
#[derive(Debug, Default)]
struct MouseState {
    /// Where the left button went down: pane, cell, and how many clicks
    /// in a row it is.
    press: Option<(PaneId, Point, u8)>,
    /// The button moved since it went down.
    dragged: bool,
    /// The last press, for counting double and triple clicks.
    last_press: Option<(Instant, u16, u16, u8)>,
    /// Where the pointer is.
    position: (u16, u16),
}

/// The terminal UI.
pub struct App {
    pub(crate) store: Arc<LocalStore>,
    pub(crate) sync: Option<SyncService>,
    pub(crate) runtime: Option<tokio::runtime::Handle>,
    pub(crate) env: Environment,
    pub(crate) prefs: TerminalPreferences,
    pub(crate) clock: Clock,
    pub(crate) hour_cycle: HourCycle,
    pub(crate) version: String,

    pub(crate) screen: Screen,
    /// Where Help returns to.
    help_from: Screen,
    pub(crate) menu_cursor: usize,
    pub(crate) accounts: Vec<AccountSummary>,
    pub(crate) folders: Vec<FolderRow>,
    pub(crate) folder_cursor: usize,
    pub(crate) folder: Option<Folder>,
    pub(crate) index: IndexState,
    pub(crate) message: Option<MessageState>,
    /// The conversation the preview pane shows.
    pub(crate) preview: Option<Conversation>,
    pub(crate) setup_cursor: usize,
    pub(crate) prompt: Option<Prompt>,
    pub(crate) status: Option<String>,
    pub(crate) command_page: usize,

    /// The panes of the last frame.
    pub(crate) panes: Vec<DrawnPane>,
    /// The command bar's entries on screen, for clicks.
    pub(crate) command_targets: Vec<(ratatui::layout::Rect, Cmd)>,
    /// Each pane's first line shown.
    pub(crate) scroll: HashMap<PaneId, usize>,
    /// Panes whose cursor moved and must be scrolled into view.
    pub(crate) reveal: HashSet<PaneId>,
    pub(crate) selection: Option<Selection>,
    mouse: MouseState,
    /// The terminal size at the last frame.
    pub(crate) size: (u16, u16),

    pub(crate) effects: Vec<Effect>,
    last_refresh: Instant,
    arrivals: Option<mpsc::Receiver<NewMailBatch>>,
    /// Messages from work running elsewhere (a copy command, the server
    /// search).
    pub(crate) notices: (mpsc::Sender<Notice>, mpsc::Receiver<Notice>),
    /// The search read running off the UI thread: its query and thread.
    search_reading: Option<(String, std::thread::JoinHandle<()>)>,
    /// The query whose results, when they arrive, the status line counts
    /// (Enter on a query read off the UI thread).
    search_announce: Option<String>,
    /// Each conversation's last body download this session (#665).
    pub(crate) downloads: HashMap<i64, crate::downloads::DownloadState>,
    /// What downloads bodies: the sync service, or a fake in tests.
    pub(crate) body_downloads: Option<Arc<dyn crate::downloads::BodyDownloader>>,
    /// The conversation the preview pane last opened, so that reading it
    /// again (the store changed) is not opening it again.
    preview_thread: Option<i64>,
    quit: bool,

    /// The mail actions, the GUI's own: kept for the session, so Undo
    /// reaches a change made on any screen.
    pub(crate) actions: MailActions,
    /// The conversations selected with `;`, for Apply.
    pub(crate) selected: BTreeSet<i64>,
    /// The conversation open in Message Text and when it is marked read.
    pub(crate) mark_read: Option<(i64, Instant)>,

    /// The message being written.
    pub(crate) compose: Option<Compose>,
    /// Where Compose returns to.
    pub(crate) compose_from: Screen,
    /// Where the Outbox and the postponed messages return to.
    pub(crate) list_from: Screen,
    /// The message just sent, while `U` can take it back.
    pub(crate) pending_send: Option<PendingSend>,
    /// The section Help opens on.
    pub(crate) help_topic: Option<&'static str>,
    /// The postponed messages listed.
    pub(crate) postponed: Vec<zmail_core::DraftSummary>,
    pub(crate) postponed_cursor: usize,
    /// The Outbox's rows.
    pub(crate) outbox: Vec<OutboxRow>,
    pub(crate) outbox_cursor: usize,
    /// The folder the file browser last showed.
    pub(crate) browse_folder: Option<std::path::PathBuf>,
    /// The Compose screen's fields on screen, for clicks: the field, and
    /// the attachment for an Attchmnt row.
    pub(crate) compose_targets: Vec<(ratatui::layout::Rect, crate::compose::Field, Option<usize>)>,

    /// The keychain, for new accounts' secrets.
    pub(crate) secrets: Option<Arc<dyn SecretStore>>,
    /// What autodiscovery talks to.
    pub(crate) network: Network,
    /// The Accounts list's cursor.
    pub(crate) accounts_cursor: usize,
    /// The account being added.
    pub(crate) add: Option<AddAccount>,
    /// The account being changed.
    pub(crate) edit: Option<EditAccount>,
    /// Counts Adds and their steps, so background work for one left
    /// behind is ignored.
    pub(crate) setup_generation: u64,
    /// The connection test Add and the server settings run.
    pub(crate) sign_in_check: crate::accounts::SignInCheck,

    /// The Attachment Index.
    pub(crate) attachments: Option<crate::attachments::AttachmentList>,
    /// The folder last saved to, where the next save starts.
    pub(crate) save_folder: Option<std::path::PathBuf>,
    /// The user's keymap file.
    pub(crate) keymap: crate::keymap::UserKeymap,
    /// Privacy mode (ADR 0010), shared with the desktop app through the
    /// store: every message but the one under the cursor hides its
    /// sender and subject.
    pub(crate) privacy: PrivacyPreferences,
    /// What Proton's sign-in runs against, when not the sync service
    /// (tests install a fake: they have no Proton server).
    #[cfg(feature = "proton")]
    pub(crate) proton_backend: Option<Arc<dyn zmail_setup::proton::ProtonSide>>,
}

/// News from work running elsewhere.
#[derive(Debug)]
pub enum Notice {
    /// Show this on the status line.
    Status(String),
    /// A search read off the UI thread finished (a query with a short
    /// last word, see [`live_query`]).
    SearchRead {
        /// The query.
        query: String,
        /// The folder it searched.
        selection: MailboxSelection,
        /// Its results, or what went wrong.
        hits: Result<Vec<SearchHit>, String>,
    },
    /// The server search for this query finished.
    ServerSearchDone {
        /// The query.
        query: String,
        /// Hits it added, or what went wrong.
        result: Result<usize, String>,
    },
    /// Background work for Setup → Accounts.
    Setup(Box<SetupEvent>),
    /// A conversation's body download ended (#665).
    BodyDownload {
        /// The conversation.
        thread_id: i64,
        /// What it stored, or what went wrong.
        result: Result<zmail_sync::BodyDownload, crate::downloads::DownloadError>,
    },
    /// An account's Snoozed folder was made on the server, or couldn't
    /// be, for a snooze waiting on it.
    SnoozedFolder {
        /// The conversations to snooze.
        thread_ids: Vec<i64>,
        /// Until when.
        wake: zmail_core::time::Stamp,
        /// What went wrong, if it was not made.
        result: Result<(), String>,
    },
}

/// What [`App::new`] needs.
pub struct AppOptions {
    /// The open store.
    pub store: Arc<LocalStore>,
    /// The sync service, when there is one (not in tests).
    pub sync: Option<SyncService>,
    /// The runtime for background work (the server search).
    pub runtime: Option<tokio::runtime::Handle>,
    /// What the terminal can do.
    pub env: Environment,
    /// The current time.
    pub clock: Clock,
    /// 12- or 24-hour times.
    pub hour_cycle: HourCycle,
    /// Zmail's version, for the title bar.
    pub version: String,
    /// New-mail batches from the TUI notifier.
    pub arrivals: Option<mpsc::Receiver<NewMailBatch>>,
    /// The keychain, where new accounts' secrets go. `None` (the
    /// fixture) can't add accounts.
    pub secrets: Option<Arc<dyn SecretStore>>,
    /// What autodiscovery talks to; `None` is the real network. Tests
    /// pass fakes.
    pub network: Option<Network>,
}

impl App {
    /// Opens on the Main Menu with the store's accounts and folders read.
    pub fn new(options: AppOptions) -> Self {
        let saved = options.store.ui_preferences().unwrap_or_default();
        let prefs = saved.terminal;
        // Privacy mode starts on when it was on, or Setup says to start in
        // it; that is saved, so turning it off later is the user's.
        let mut privacy = saved.privacy;
        if privacy.starts_on() && !privacy.on {
            privacy.on = true;
            let _ = options
                .store
                .update_ui_preferences(|preferences| preferences.privacy.on = true);
        }
        let actions = MailActions::new(options.store.clone());
        let body_downloads =
            crate::downloads::sync_downloads(options.sync.as_ref(), options.runtime.as_ref());
        let mut app = Self {
            store: options.store,
            sync: options.sync,
            runtime: options.runtime,
            env: options.env,
            prefs,
            clock: options.clock,
            hour_cycle: options.hour_cycle,
            version: options.version,
            screen: Screen::MainMenu,
            help_from: Screen::MainMenu,
            menu_cursor: 2,
            accounts: Vec::new(),
            folders: Vec::new(),
            folder_cursor: 0,
            folder: None,
            index: IndexState::default(),
            message: None,
            preview: None,
            setup_cursor: 0,
            prompt: None,
            status: None,
            command_page: 0,
            panes: Vec::new(),
            command_targets: Vec::new(),
            scroll: HashMap::new(),
            reveal: HashSet::new(),
            selection: None,
            mouse: MouseState::default(),
            size: (80, 24),
            effects: Vec::new(),
            last_refresh: Instant::now(),
            arrivals: options.arrivals,
            notices: mpsc::channel(),
            search_reading: None,
            search_announce: None,
            downloads: HashMap::new(),
            body_downloads,
            preview_thread: None,
            quit: false,
            actions,
            selected: BTreeSet::new(),
            mark_read: None,
            compose: None,
            compose_from: Screen::MainMenu,
            list_from: Screen::MainMenu,
            pending_send: None,
            help_topic: None,
            postponed: Vec::new(),
            postponed_cursor: 0,
            outbox: Vec::new(),
            outbox_cursor: 0,
            browse_folder: None,
            compose_targets: Vec::new(),
            secrets: options.secrets,
            network: options.network.unwrap_or_else(Network::system),
            accounts_cursor: 0,
            add: None,
            edit: None,
            setup_generation: 0,
            sign_in_check: crate::accounts::SignInCheck::default(),
            attachments: None,
            save_folder: None,
            keymap: crate::keymap::UserKeymap::default(),
            privacy,
            #[cfg(feature = "proton")]
            proton_backend: None,
        };
        app.load_folders();
        app.open_default_folder();
        if app.accounts.is_empty() {
            app.status = Some(NO_ACCOUNTS.to_owned());
        }
        app
    }

    /// Quits without asking, as a confirmed Quit does: a message being
    /// written keeps its last keystrokes. Also for SIGTERM and SIGHUP.
    pub fn quit_now(&mut self) {
        if let Err(error) = self.save_compose() {
            self.report(error);
        }
        self.quit = true;
    }

    /// Whether the user has quit.
    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// The effects asked for since the last call.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// The settings in use.
    pub fn preferences(&self) -> &TerminalPreferences {
        &self.prefs
    }

    /// A sender for notices from work started elsewhere.
    pub fn notice_sender(&self) -> mpsc::Sender<Notice> {
        self.notices.0.clone()
    }

    /// How long the event loop may wait for input before calling
    /// [`App::tick`].
    pub fn tick_interval(&self) -> Duration {
        let interval = if self.search_reading.is_some() {
            // A search's results show as soon as they are read.
            Duration::from_millis(16)
        } else if self.mouse.press.is_some() {
            // Keep scrolling while a drag rests past a pane's edge.
            Duration::from_millis(50)
        } else {
            Duration::from_millis(250)
        };
        match self.index.settle_at {
            // The whole search runs on time once typing pauses.
            Some(at) => interval.min(at.saturating_duration_since(Instant::now())),
            None => interval,
        }
    }

    /// The current time.
    pub(crate) fn now(&self) -> zmail_core::time::ZonedDateTime {
        (self.clock)()
    }

    // ------------------------------------------------------------------
    // Reading the store
    // ------------------------------------------------------------------

    fn load_folders(&mut self) {
        self.accounts = self.store.list_accounts().unwrap_or_default();
        match folder_rows(&self.store, &self.accounts) {
            Ok(rows) => self.folders = rows,
            Err(error) => self.report(error),
        }
    }

    /// The folder the GUI last showed, or the first one.
    fn open_default_folder(&mut self) {
        let last = self
            .store
            .ui_preferences()
            .ok()
            .and_then(|preferences| preferences.last_mailbox);
        let position = last
            .and_then(|last| self.folder_position(&last))
            .or_else(|| {
                self.folder_position(&MailboxSelection::Virtual(VirtualMailbox::Unified(
                    MailboxRole::Inbox,
                )))
            })
            .or_else(|| {
                self.folders
                    .iter()
                    .position(|row| matches!(row, FolderRow::Folder(_)))
            });
        if let Some(position) = position {
            self.folder_cursor = position;
            if let Some(FolderRow::Folder(folder)) = self.folders.get(position) {
                self.folder = Some(folder.clone());
                self.load_index(None);
            }
        }
    }

    fn folder_position(&self, selection: &MailboxSelection) -> Option<usize> {
        self.folders.iter().position(
            |row| matches!(row, FolderRow::Folder(folder) if folder.selection == *selection),
        )
    }

    /// Reads the index again, keeping the cursor on the row it was on
    /// (`keep`, else the same thread).
    pub(crate) fn load_index(&mut self, keep: Option<(i64, Option<i64>)>) {
        let Some(folder) = self.folder.clone() else {
            self.index = IndexState::default();
            return;
        };
        let keep = keep.or_else(|| {
            self.index
                .entries
                .get(self.index.cursor)
                .map(|entry| (entry.thread_id, entry.message_id))
        });
        let result = match self.index.search.clone() {
            Some(text) => {
                let text = text.trim();
                let live = live_query(text);
                if live == text {
                    self.search_entries(&folder, text)
                } else if self.index.settle_at.is_some() {
                    // Still typing: the search without its short last
                    // word, or the rows as they are while that is all.
                    if live.is_empty() {
                        Ok(())
                    } else {
                        self.search_entries(&folder, live)
                    }
                } else {
                    // The whole query, off the UI thread: the rows stay
                    // until its results arrive.
                    self.search_off_thread(&folder, text.to_owned());
                    Ok(())
                }
            }
            None => {
                self.index.shown = None;
                self.index.settle_at = None;
                self.folder_entries(&folder)
            }
        };
        match result {
            Ok(()) => {}
            Err(error) => self.report(error),
        }
        self.index_loaded(&folder, keep);
    }

    /// The rows changed: reads when snoozed ones come back, and puts the
    /// cursor on the row it was on (`keep`), else the first.
    fn index_loaded(&mut self, folder: &Folder, keep: Option<(i64, Option<i64>)>) {
        self.index.wake_times = None;
        if folder.snoozed {
            self.read_wake_times(0);
        }
        self.index.cursor = keep
            .and_then(|(thread_id, message_id)| {
                self.index
                    .entries
                    .iter()
                    .position(|entry| {
                        entry.thread_id == thread_id
                            && (message_id.is_none() || entry.message_id == message_id)
                    })
                    .or_else(|| {
                        self.index
                            .entries
                            .iter()
                            .position(|entry| entry.thread_id == thread_id)
                    })
            })
            .unwrap_or(0)
            .min(self.index.entries.len().saturating_sub(1));
    }

    fn folder_entries(&mut self, folder: &Folder) -> anyhow::Result<()> {
        let wanted = self.index.threads.len().max(INDEX_PAGE);
        let threads = self
            .store
            .list_selection_threads(&folder.selection, 0..wanted)?;
        self.index.total = self
            .store
            .selection_counts(&folder.selection)?
            .total_threads;
        self.index.entries = index_entries(&self.store, &threads, self.prefs.group_threads)?;
        self.index.threads = threads;
        Ok(())
    }

    /// Reads when the index's conversations from row `from` on come back.
    fn read_wake_times(&mut self, from: usize) {
        let ids: Vec<i64> = self.index.entries[from.min(self.index.entries.len())..]
            .iter()
            .map(|entry| entry.thread_id)
            .collect();
        match self.store.snooze_wake_times(&ids) {
            Ok(times) => self
                .index
                .wake_times
                .get_or_insert_with(HashMap::new)
                .extend(times),
            Err(error) => self.report(error),
        }
    }

    fn search_entries(&mut self, folder: &Folder, query: &str) -> anyhow::Result<()> {
        let hits = if query.trim().is_empty() {
            Vec::new()
        } else {
            self.store.search_threads_in(
                &SearchScope::Folder(folder.selection),
                query,
                INDEX_PAGE,
            )?
        };
        self.show_hits(query.trim(), &hits);
        Ok(())
    }

    fn show_hits(&mut self, query: &str, hits: &[SearchHit]) {
        self.index.threads.clear();
        self.index.total = hits.len();
        self.index.entries = hits.iter().map(IndexEntry::from_hit).collect();
        self.index.shown = Some(query.to_owned());
    }

    /// Reads `query`'s results in `folder` on a thread of its own, for a
    /// query with a short last word (see [`live_query`]), which can take
    /// a second over a million conversations. They show when they arrive
    /// ([`Notice::SearchRead`]), unless the search has changed since.
    fn search_off_thread(&mut self, folder: &Folder, query: String) {
        if self
            .search_reading
            .as_ref()
            .is_some_and(|(reading, _)| *reading == query)
        {
            return;
        }
        let store = self.store.clone();
        let notices = self.notices.0.clone();
        let selection = folder.selection;
        let read = query.clone();
        let spawned = std::thread::Builder::new()
            .name("zmail-tui-search".to_owned())
            .spawn(move || {
                let hits = store
                    .search_threads_in(&SearchScope::Folder(selection), &read, INDEX_PAGE)
                    .map_err(|error| format!("{error:#}"));
                let _ = notices.send(Notice::SearchRead {
                    query: read,
                    selection,
                    hits,
                });
            });
        match spawned {
            Ok(thread) => self.search_reading = Some((query, thread)),
            Err(error) => self.report(error.into()),
        }
    }

    /// A search read off the UI thread finished: its results show if the
    /// search is still the one in this folder.
    fn search_read(
        &mut self,
        query: String,
        selection: MailboxSelection,
        hits: Result<Vec<SearchHit>, String>,
    ) {
        if self
            .search_reading
            .as_ref()
            .is_some_and(|(reading, _)| *reading == query)
        {
            self.search_reading = None;
        }
        let Some(folder) = self.folder.clone() else {
            return;
        };
        if folder.selection != selection
            || self.index.search.as_deref().map(str::trim) != Some(query.as_str())
        {
            return;
        }
        match hits {
            Ok(hits) => {
                let keep = self
                    .index
                    .entries
                    .get(self.index.cursor)
                    .map(|entry| (entry.thread_id, entry.message_id));
                self.show_hits(&query, &hits);
                self.index_loaded(&folder, keep);
                if self.search_announce.as_deref() == Some(query.as_str()) {
                    self.search_announce = None;
                    self.announce_search(&query);
                }
            }
            Err(error) => self.report(anyhow::anyhow!(error)),
        }
    }

    /// Says on the status line how many conversations the search found.
    fn announce_search(&mut self, query: &str) {
        self.status = Some(format!(
            "{} for \"{query}\". Esc shows the whole folder",
            count_noun(self.index.entries.len(), "match", "matches")
        ));
    }

    /// Runs the whole search once typing has paused for
    /// [`SHORT_PREFIX_SETTLE`] (the event loop passes the time).
    pub(crate) fn search_if_settled(&mut self, now: Instant) {
        if self.index.settle_at.is_some_and(|at| now >= at) {
            self.index.settle_at = None;
            self.load_index(None);
        }
    }

    /// Waits for the search read off the UI thread, then takes its
    /// results as the event loop would.
    #[cfg(test)]
    pub(crate) fn wait_for_search(&mut self) {
        if let Some((_, thread)) = self.search_reading.take() {
            thread.join().expect("the search thread finishes");
        }
        self.tick();
    }

    /// Reads more of the folder when the cursor nears the end of what is
    /// loaded.
    fn load_more_if_needed(&mut self) {
        if self.index.search.is_some()
            || self.index.threads.len() >= self.index.total
            || self.index.cursor + 50 < self.index.entries.len()
        {
            return;
        }
        let Some(folder) = self.folder.clone() else {
            return;
        };
        let from = self.index.threads.len();
        match self
            .store
            .list_selection_threads(&folder.selection, from..from + INDEX_PAGE)
            .and_then(|more| {
                let entries = index_entries(&self.store, &more, self.prefs.group_threads)?;
                Ok((more, entries))
            }) {
            Ok((more, entries)) => {
                let from = self.index.entries.len();
                self.index.threads.extend(more);
                self.index.entries.extend(entries);
                if folder.snoozed {
                    self.read_wake_times(from);
                }
            }
            Err(error) => self.report(error),
        }
    }

    /// Reads the store again: accounts, folders, the index, and the open
    /// conversation when it changed. Runs every [`REFRESH_INTERVAL`].
    pub fn refresh(&mut self) {
        self.last_refresh = Instant::now();
        let current = self.folder.as_ref().map(|folder| folder.selection);
        self.load_folders();
        if let Some(selection) = current {
            match self.folder_position(&selection) {
                Some(position) => {
                    if let Some(FolderRow::Folder(folder)) = self.folders.get(position) {
                        self.folder = Some(folder.clone());
                    }
                    if !self
                        .folders
                        .get(self.folder_cursor)
                        .is_some_and(FolderRow::selectable)
                    {
                        self.folder_cursor = position;
                    }
                }
                // The folder is gone (the account was removed).
                None => {
                    self.folder = None;
                    self.open_default_folder();
                }
            }
        } else {
            self.open_default_folder();
        }
        self.folder_cursor = self.folder_cursor.min(self.folders.len().saturating_sub(1));
        if !matches!(
            self.prompt,
            Some(Prompt::Text {
                purpose: TextPurpose::SearchIndex,
                ..
            })
        ) {
            self.load_index(None);
        }
        let stale = self.message.as_ref().and_then(|state| {
            let conversation = &state.conversation;
            let count = self
                .store
                .thread_state(conversation.thread_id)
                .ok()
                .flatten()
                .map(|thread| thread.messages.len());
            (count != Some(conversation.message_count) || conversation.missing_bodies)
                .then_some((conversation.thread_id, conversation.account_id))
        });
        if let Some((thread_id, account_id)) = stale {
            self.reload_message(thread_id, account_id);
        }
        // Read the preview again too: its conversation may have grown.
        self.preview = None;
        match self.screen {
            Screen::Outbox => self.load_outbox(),
            Screen::Postponed => self.load_postponed(),
            _ => {}
        }
    }

    /// Reads a conversation, and downloads its missing bodies when
    /// `opening` calls for it ([`App::download_if_needed`]).
    fn load_conversation(
        &mut self,
        thread_id: i64,
        account_id: i64,
        opening: Opening,
    ) -> Option<Conversation> {
        let zone = self.now().time_zone().clone();
        match message::load(&self.store, thread_id, account_id, &zone, self.hour_cycle) {
            Ok(Some(conversation)) => {
                if conversation.missing_bodies {
                    self.download_if_needed(account_id, thread_id, opening);
                }
                Some(conversation)
            }
            Ok(None) => None,
            Err(error) => {
                self.report(error);
                None
            }
        }
    }

    pub(crate) fn reload_message(&mut self, thread_id: i64, account_id: i64) {
        match self.load_conversation(thread_id, account_id, Opening::Reread) {
            Some(conversation) => {
                if let Some(state) = self.message.as_mut() {
                    state.conversation = conversation;
                }
            }
            None => {
                self.message = None;
                if self.screen == Screen::Message {
                    self.screen = Screen::Index;
                    self.status = Some("That conversation is gone".to_owned());
                }
            }
        }
    }

    /// The conversation for the preview pane, read when the cursor moves.
    pub(crate) fn preview_conversation(&mut self) -> Option<&Conversation> {
        let entry = self.index.entries.get(self.index.cursor)?.clone();
        if self
            .preview
            .as_ref()
            .is_none_or(|preview| preview.thread_id != entry.thread_id)
        {
            // The cursor moved onto it: opening it. Read again (the store
            // changed): not.
            let opening = if self.preview_thread == Some(entry.thread_id) {
                Opening::Reread
            } else {
                Opening::Opened
            };
            self.preview_thread = Some(entry.thread_id);
            self.preview = self.load_conversation(entry.thread_id, entry.account_id, opening);
        }
        self.preview.as_ref()
    }

    /// Whether the preview pane shows, for a terminal `width` wide.
    pub(crate) fn preview_shown(&self, width: u16) -> bool {
        self.screen == Screen::Index && self.prefs.preview_pane && width >= PREVIEW_MIN_WIDTH
    }

    /// The address of link `link` of the open conversation.
    fn link_url(&self, link: usize) -> Option<String> {
        self.message
            .as_ref()
            .and_then(|state| state.conversation.links.get(link))
            .map(|link| link.url.clone())
    }

    /// Shows what went wrong on the status line, filtered (it may quote a
    /// server). A store refusal is said in the window's plain sentence
    /// instead of the store's text, which names ids and states.
    pub(crate) fn report(&mut self, error: anyhow::Error) {
        self.status = Some(match Refusal::of(&error) {
            Some(refusal) => status_sentence(refusal.sentence()),
            None => sanitize_line(&format!("{error:#}")),
        });
    }

    /// [`Self::report`] for what Send hit: a draft that can't be changed
    /// any more has been queued or sent already, and says so.
    pub(crate) fn report_send(&mut self, error: anyhow::Error) {
        match Refusal::of(&error) {
            Some(refusal) => self.status = Some(status_sentence(refusal.send_sentence())),
            None => self.report(error),
        }
    }

    /// The status line's right side: who syncs, and how it goes.
    pub(crate) fn sync_note(&self) -> Option<String> {
        if self.sync.as_ref().is_some_and(|sync| !sync.runs_sync()) {
            return Some(SYNCS_ELSEWHERE.to_owned());
        }
        if let Some(account) = self.accounts.iter().find(|account| {
            matches!(
                account.sync_status.phase,
                SyncPhase::Connecting | SyncPhase::Discovering | SyncPhase::Syncing
            )
        }) {
            return Some(format!("Syncing {}…", sanitize_line(&account.display_name)));
        }
        self.accounts
            .iter()
            .find(|account| account.sync_status.phase == SyncPhase::Failed)
            .map(|account| format!("{}: sync failed", sanitize_line(&account.display_name)))
    }

    // ------------------------------------------------------------------
    // Time passing
    // ------------------------------------------------------------------

    /// Called after every event and at least every
    /// [`App::tick_interval`]: reads the store every [`REFRESH_INTERVAL`],
    /// reports new mail and finished background work, and keeps a drag
    /// past a pane's edge scrolling.
    pub fn tick(&mut self) {
        let batches: Vec<NewMailBatch> = self
            .arrivals
            .as_ref()
            .map(|arrivals| arrivals.try_iter().collect())
            .unwrap_or_default();
        let mut refresh = self.last_refresh.elapsed() >= REFRESH_INTERVAL;
        for batch in batches {
            self.new_mail(&batch);
            refresh = true;
        }
        while let Ok(notice) = self.notices.1.try_recv() {
            match notice {
                Notice::Status(status) => self.status = Some(status),
                Notice::SearchRead {
                    query,
                    selection,
                    hits,
                } => self.search_read(query, selection, hits),
                Notice::Setup(event) => {
                    // A step that moved on shows its field.
                    self.reveal
                        .extend([PaneId::AddAccount, PaneId::EditAccount]);
                    self.setup_event(*event);
                }
                Notice::SnoozedFolder {
                    thread_ids,
                    wake,
                    result,
                } => self.snoozed_folder_made(thread_ids, wake, result),
                Notice::BodyDownload { thread_id, result } => {
                    self.download_finished(thread_id, result);
                }
                Notice::ServerSearchDone { query, result } => {
                    if self.index.search.as_deref() == Some(query.as_str()) {
                        self.load_index(None);
                    }
                    self.status = Some(match result {
                        Ok(0) => "The server search found nothing more".to_owned(),
                        Ok(found) => format!(
                            "The server search found {}",
                            count_noun(found, "more conversation", "more conversations")
                        ),
                        Err(error) => format!("Server search failed: {}", sanitize_line(&error)),
                    });
                }
            }
        }
        // A search thread that ended without a word (it cannot, short of
        // a panic) stops the quick ticks.
        if self
            .search_reading
            .as_ref()
            .is_some_and(|(_, thread)| thread.is_finished())
        {
            self.search_reading = None;
        }
        self.search_if_settled(Instant::now());
        if refresh {
            self.refresh();
            self.refresh_add_progress();
        }
        self.mark_read_if_due();
        self.autosave_if_due();
        self.expire_pending_send();
        self.drag_past_edge();
    }

    fn new_mail(&mut self, batch: &NewMailBatch) {
        let count = batch.arrivals.len();
        if count == 0 {
            return;
        }
        let mut status = format!(
            "{} in {}",
            count_noun(count, "new message", "new messages"),
            sanitize_line(&batch.account)
        );
        // Privacy mode leaves the subject out, as the desktop app's
        // notifications do.
        if let Some(newest) = batch.arrivals.first().filter(|_| !self.privacy.on) {
            status.push_str(": ");
            status.push_str(&sanitize_line(&newest.subject));
        }
        self.status = Some(status);
        if self.prefs.bell {
            self.effects.push(Effect::Bell);
        }
    }

    // ------------------------------------------------------------------
    // Events
    // ------------------------------------------------------------------

    /// Handles one terminal event.
    pub fn handle_event(&mut self, event: Event) {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.on_key(key),
            Event::Mouse(mouse) => self.on_mouse(mouse),
            Event::Paste(text) => self.on_paste(&text),
            Event::Resize(width, height) => {
                if self.size != (width, height) {
                    // A form's field being edited stays in view.
                    self.reveal
                        .extend([PaneId::AddAccount, PaneId::EditAccount]);
                }
                self.size = (width, height);
            }
            _ => {}
        }
    }

    fn on_paste(&mut self, pasted: &str) {
        // A paste is text for the focused field, never commands.
        match self.prompt.as_mut() {
            Some(Prompt::Text { input, purpose }) => {
                input.push_str(&sanitize_line(pasted));
                let purpose = *purpose;
                self.text_changed(purpose);
            }
            Some(Prompt::Save(save)) if save.picker.is_none() => {
                save.input.push_str(&sanitize_line(pasted));
                save.edited();
            }
            Some(Prompt::Path(path)) => {
                path.field.input.push_str(&sanitize_line(pasted));
                path.field.edited();
            }
            Some(Prompt::Palette(_)) => self.palette_paste(pasted),
            Some(Prompt::Snooze(_)) => self.snooze_paste(pasted),
            None if self.screen == Screen::Compose => self.compose_paste(pasted),
            None if self.screen == Screen::AddAccount => self.add_paste(pasted),
            None if self.screen == Screen::EditAccount => self.edit_paste(pasted),
            _ => self.status = Some("Pasting works in text fields only".to_owned()),
        }
    }

    fn on_key(&mut self, key: KeyEvent) {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.prompt.is_some() {
            self.prompt_key(key);
            return;
        }
        self.status = None;
        if control && key.code == KeyCode::Char('l') {
            self.effects.push(Effect::Redraw);
            return;
        }
        if matches!(self.screen, Screen::AddAccount | Screen::EditAccount)
            && self.form_page_key(key)
        {
            return;
        }
        // Compose takes every key: letters are text there. So do Add and
        // Change, whose forms have text fields.
        match self.screen {
            Screen::Compose => return self.compose_key(key),
            Screen::AddAccount => return self.add_key(key),
            Screen::EditAccount => return self.edit_key(key),
            _ => {}
        }
        // The keyboard selection in Message Text takes the arrow keys.
        if self.keyboard_selection_key(key) {
            return;
        }
        if key.code == KeyCode::Esc {
            let mut cleared = self.selection.take().is_some();
            if let Some(state) = self.message.as_mut() {
                cleared |= state.find.take().is_some() | state.selected_link.take().is_some();
            }
            if cleared {
                return;
            }
            // Search results are left as `<` leaves them.
            if self.screen == Screen::Index && self.index.search.is_some() {
                return self.back();
            }
            self.status = Some(self.leaving_hint("Esc"));
            return;
        }
        // The user's keymap first: a key it binds is the user's.
        if let Some(bound) = self.keymap.lookup(self.screen, crate::keymap::Key::of(key)) {
            if let Some(cmd) = bound {
                self.run_bound(cmd);
            }
            return;
        }
        if let Some(cmd) = self.command_for(key) {
            self.run(cmd);
        } else if control && key.code == KeyCode::Char('c') {
            self.status = Some(self.leaving_hint("Ctrl-C"));
        }
    }

    /// Add's and Change's forms: PageUp and PageDown scroll the form to
    /// read what is above or below it, and any other key brings the field
    /// being edited back into view, however small the terminal. True when
    /// the key was a page key, handled here.
    fn form_page_key(&mut self, key: KeyEvent) -> bool {
        let pane = if self.screen == Screen::AddAccount {
            PaneId::AddAccount
        } else if self
            .edit
            .as_ref()
            .is_some_and(|edit| edit.form.is_none() && edit.auto_reply_form.is_none())
        {
            PaneId::EditAccount
        } else {
            // The identity form has its own text area.
            return false;
        };
        let direction = match key.code {
            KeyCode::PageUp => -1,
            KeyCode::PageDown => 1,
            _ => {
                self.reveal.insert(pane);
                return false;
            }
        };
        let height = self.pane(pane).map_or(10, DrawnPane::height).max(2);
        self.scroll_pane(pane, direction * (height as isize - 1));
        true
    }

    /// What the status line says when `pressed`, a key that cancels or
    /// quits elsewhere, does nothing on this screen: how to go back and
    /// how to quit, with the user's keys.
    fn leaving_hint(&self, pressed: &str) -> String {
        let back = (self.screen != Screen::MainMenu)
            .then(|| self.key_label(self.screen, Cmd::Back, "<"))
            .filter(|key| !key.is_empty())
            .map(|key| format!("{key} goes back"));
        let quit = Some(self.key_label(self.screen, Cmd::Quit, "Q"))
            .filter(|key| !key.is_empty())
            .map(|key| format!("{key} quits"));
        let how: Vec<String> = back.into_iter().chain(quit).collect();
        if how.is_empty() {
            format!("{pressed} does nothing here")
        } else {
            format!("{pressed} does nothing here: {}", how.join(", "))
        }
    }

    /// The command `key` gives on this screen. Letters work in either case.
    pub(crate) fn command_for(&self, key: KeyEvent) -> Option<Cmd> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let in_message = self.screen == Screen::Message;
        let triage = matches!(self.screen, Screen::Index | Screen::Message);
        if control {
            return match key.code {
                KeyCode::Char(' ' | '@') if in_message => Some(Cmd::Mark),
                KeyCode::Char('c') if self.selection.is_some() => Some(Cmd::Copy),
                _ => None,
            };
        }
        let cmd = match key.code {
            KeyCode::Char(ch) => match ch.to_ascii_lowercase() {
                '?' => Cmd::Help,
                '<' | ',' => Cmd::Back,
                '>' | '.' => Cmd::Select,
                'p' => Cmd::Prev,
                'n' => Cmd::Next,
                '-' => Cmd::PageUp,
                ' ' => Cmd::PageDown,
                'w' => Cmd::WhereIs,
                '/' => Cmd::Threads,
                'v' if in_message => Cmd::Attachments,
                'x' if self.shows_sender_warning() => Cmd::LooksSafe,
                'g' if triage && self.can_download_more() => Cmd::DownloadMore,
                ':' if self.palette_available() => Cmd::Palette,
                'v' => Cmd::Preview,
                'm' => Cmd::MainMenu,
                'l' => Cmd::FolderList,
                'i' => Cmd::Index,
                'q' => Cmd::Quit,
                'h' => Cmd::Privacy,
                'o' => Cmd::OtherCmds,
                'y' => Cmd::Copy,
                's' if self.screen == Screen::MainMenu => Cmd::Setup,
                'a' if self.screen == Screen::Setup => Cmd::Accounts,
                'a' if self.screen == Screen::Accounts => Cmd::AddAccount,
                'c' if self.screen == Screen::Accounts => Cmd::ChangeAccount,
                'd' if self.screen == Screen::Accounts => Cmd::DeleteAccount,
                't' if self.screen == Screen::MainMenu => Cmd::Outbox,
                // Compose wherever C is free.
                'c' if !matches!(self.screen, Screen::Setup | Screen::Help | Screen::Accounts) => {
                    Cmd::Compose
                }
                'r' if triage => Cmd::Reply,
                'f' if triage => Cmd::Forward,
                'r' if self.screen == Screen::Outbox => Cmd::Retry,
                'f' if self.screen == Screen::Outbox => Cmd::ForgetKeys,
                'd' if self.screen == Screen::Outbox => Cmd::CancelSend,
                'd' if self.screen == Screen::Postponed => Cmd::DeleteDraft,
                // Undo, and Undo Send while its delay lasts.
                'u' | 'z' if triage || self.can_undo_send() => Cmd::Undo,
                // Triage, in the Message Index and Message Text.
                'd' if triage => Cmd::Delete,
                'e' if triage => Cmd::Archive,
                's' if triage => Cmd::Save,
                '*' if triage => Cmd::Flag,
                'k' if triage => Cmd::ReadState,
                'b' if triage => Cmd::Snooze,
                ';' if self.screen == Screen::Index => Cmd::ToggleSelected,
                'a' if self.screen == Screen::Index => Cmd::Apply,
                's' if self.screen == Screen::Attachments => Cmd::SaveAttachment,
                'a' if self.screen == Screen::Attachments => Cmd::SaveAllAttachments,
                _ => return None,
            },
            KeyCode::Enter | KeyCode::Right => Cmd::Select,
            KeyCode::Left => Cmd::Back,
            KeyCode::Up => Cmd::Prev,
            KeyCode::Down => Cmd::Next,
            KeyCode::PageUp => Cmd::PageUp,
            KeyCode::PageDown => Cmd::PageDown,
            KeyCode::Tab if in_message => Cmd::NextLink,
            KeyCode::BackTab if in_message => Cmd::PrevLink,
            KeyCode::Home => Cmd::Home,
            KeyCode::End => Cmd::End,
            _ => return None,
        };
        Some(cmd)
    }

    /// The command bar's entries for this screen, every page, with the
    /// user's keys: a command the keymap file binds shows the user's key,
    /// and one whose key the file took away shows none (the palette still
    /// runs it; the bar leaves it out).
    pub fn commands(&self) -> Vec<CommandEntry> {
        let mut entries = self.builtin_commands();
        if self.prompt.is_some() {
            return entries;
        }
        for entry in &mut entries {
            if let Some(key) = self.keymap.key_for(self.screen, entry.cmd) {
                entry.key = key.label().into();
            } else if self.keymap.shadows(self.screen, &entry.key, entry.cmd) {
                entry.key = "".into();
            }
        }
        entries
    }

    /// The command bar's entries for this screen with the built-in keys.
    pub(crate) fn builtin_commands(&self) -> Vec<CommandEntry> {
        use Cmd::*;
        match self.prompt {
            Some(Prompt::Quit) => {
                return vec![entry("Y", "Yes", Select), entry("N", "No", Back)];
            }
            Some(Prompt::OpenLink(link)) => {
                let open = if self
                    .link_url(link)
                    .is_some_and(|url| crate::links::is_mailto(&url))
                {
                    "WriteEmail"
                } else {
                    "Open"
                };
                return vec![
                    entry("Y", open, Select),
                    entry("C", "Copy", Copy),
                    entry("N", "Cancel", Back),
                ];
            }
            Some(Prompt::Text { .. }) => {
                return vec![entry("Ret", "Accept", Select), entry("Esc", "Cancel", Back)];
            }
            Some(Prompt::Apply) => {
                return vec![
                    entry("D", "Delete", Delete),
                    entry("E", "Archive", Archive),
                    entry("S", "Save", Save),
                    entry("*", "Flag", Flag),
                    entry("K", "Read/Unrd", ReadState),
                    entry("B", "Snooze", Snooze),
                    entry(";", "UnselAll", ToggleSelected),
                    entry("^C", "Cancel", Back),
                ];
            }
            Some(Prompt::Save(SavePrompt {
                picker: Some(_), ..
            })) => {
                return vec![
                    entry("Ret", "[Select]", Select),
                    entry("P", "Prev", Prev),
                    entry("N", "Next", Next),
                    entry("Esc", "Back", Back),
                ];
            }
            Some(Prompt::Save(_)) => {
                return vec![
                    entry("Ret", "Save", Select),
                    entry("Tab", "Complete", Complete),
                    entry("^T", "To Fldrs", FolderList),
                    entry("Esc", "Cancel", Back),
                ];
            }
            Some(Prompt::ReplyAll { .. } | Prompt::Postponed) => {
                return vec![
                    entry("Y", "Yes", Select),
                    entry("N", "No", Back),
                    entry("^C", "Cancel", Pico(crate::compose::Pico::Cancel)),
                ];
            }
            Some(Prompt::RemoveIdentity {
                everywhere: true, ..
            }) => {
                return vec![
                    entry("Y", "FromZmail", Select),
                    entry(
                        "S",
                        "AndServer",
                        Press(crossterm::event::KeyCode::Char('s'), false),
                    ),
                    entry("N", "No", Back),
                ];
            }
            Some(Prompt::Unsubscribe { ref offer, .. }) => {
                return crate::unsubscribe::prompt_commands(offer);
            }
            Some(
                Prompt::Confirm(_)
                | Prompt::ForgetSavedKeys { .. }
                | Prompt::RemoveAccount { .. }
                | Prompt::RemoveIdentity { .. }
                | Prompt::IdentityToServer { .. },
            ) => {
                return vec![entry("Y", "Yes", Select), entry("N", "No", Back)];
            }
            Some(Prompt::Path(ref path)) if path.purpose.saves() => {
                return vec![
                    entry("Ret", "Save", Select),
                    entry("Tab", "Complete", Complete),
                    entry("Esc", "Cancel", Back),
                ];
            }
            Some(Prompt::Snooze(_)) => {
                return vec![
                    entry("Ret", "Snooze", Select),
                    entry("Up", "Prev", Prev),
                    entry("Down", "Next", Next),
                    entry("Esc", "Cancel", Back),
                ];
            }
            Some(Prompt::Palette(_)) => {
                return vec![
                    entry("Ret", "Run", Select),
                    entry("Up", "Prev", Prev),
                    entry("Down", "Next", Next),
                    entry("Esc", "Cancel", Back),
                ];
            }
            Some(Prompt::ReplaceFile { .. }) => {
                return vec![entry("Y", "Replace", Select), entry("N", "No", Back)];
            }
            Some(Prompt::DeleteForGood { .. }) => {
                return vec![entry("Y", "Delete", Select), entry("N", "No", Back)];
            }
            Some(Prompt::Path(ref path)) => {
                return vec![
                    entry(
                        "Ret",
                        match path.purpose {
                            crate::compose::PathPurpose::Attach => "Attach",
                            crate::compose::PathPurpose::ReadFile => "Insert",
                            crate::compose::PathPurpose::SaveAttachment(_)
                            | crate::compose::PathPurpose::SaveAll => "Save",
                        },
                        Select,
                    ),
                    entry("Tab", "Complete", Complete),
                    entry("^T", "Browse", Pico(crate::compose::Pico::Browse)),
                    entry("Esc", "Cancel", Back),
                ];
            }
            None => {}
        }
        match self.screen {
            Screen::Compose => return self.compose_commands(),
            Screen::Accounts | Screen::AddAccount | Screen::EditAccount => {
                return self.accounts_commands();
            }
            _ => {}
        }
        let current = self.index.entries.get(self.index.cursor);
        let flag = if current.is_some_and(|entry| entry.flagged) {
            "Unflag"
        } else {
            "Flag"
        };
        let read = if current.is_some_and(|entry| entry.unread) {
            "MarkRead"
        } else {
            "MarkUnread"
        };
        match self.screen {
            Screen::MainMenu => vec![
                entry("?", "Help", Help),
                entry("P", "PrevCmd", Prev),
                entry(">", "[Select]", Select),
                entry("N", "NextCmd", Next),
                entry("L", "FldrList", FolderList),
                entry("I", "Index", Index),
                entry("S", "Setup", Setup),
                entry("C", "Compose", Compose),
                entry("T", "Outbox", Outbox),
                entry("H", "Privacy", Privacy),
                entry(":", "Commands", Palette),
                entry("Q", "Quit", Quit),
            ],
            Screen::FolderList => vec![
                entry("?", "Help", Help),
                entry("<", "Main Menu", Back),
                entry(">", "[ViewFldr]", Select),
                entry("P", "PrevFldr", Prev),
                entry("N", "NextFldr", Next),
                entry("-", "PrevPage", PageUp),
                entry("Spc", "NextPage", PageDown),
                entry("W", "WhereIs", WhereIs),
                entry("M", "Main Menu", MainMenu),
                entry("I", "Index", Index),
                entry("C", "Compose", Compose),
                entry("H", "Privacy", Privacy),
                entry(":", "Commands", Palette),
                entry("Q", "Quit", Quit),
            ],
            Screen::Index => vec![
                entry("?", "Help", Help),
                // Esc clears the search too.
                if self.index.search.is_some() {
                    entry("<", "ClrSearch", Back)
                } else {
                    entry("<", "FldrList", Back)
                },
                entry(">", "[ViewMsg]", Select),
                entry("P", "PrevMsg", Prev),
                entry("N", "NextMsg", Next),
                entry("-", "PrevPage", PageUp),
                entry("Spc", "NextPage", PageDown),
                entry("D", "Delete", Delete),
                entry("U", "Undo", Undo),
                entry("R", "Reply", Reply),
                entry("F", "Forward", Forward),
                entry("E", "Archive", Archive),
                entry("S", "Save", Save),
                entry("W", "WhereIs", WhereIs),
                entry("*", flag, Flag),
                entry("K", read, ReadState),
                entry("B", "Snooze", Snooze),
                entry(";", "Select", ToggleSelected),
                entry("A", "Apply", Apply),
                entry(
                    "/",
                    if self.prefs.group_threads {
                        "Ungroup"
                    } else {
                        "Group"
                    },
                    Threads,
                ),
                entry("V", "Preview", Preview),
                entry("C", "Compose", Compose),
                entry("M", "Main Menu", MainMenu),
                entry("Y", "Copy", Copy),
                entry("H", "Privacy", Privacy),
                entry(":", "Commands", Palette),
                entry("Q", "Quit", Quit),
            ]
            .into_iter()
            .chain(self.download_more_entry())
            .chain(self.unsnooze_entry())
            .collect(),
            Screen::Message => {
                let mut entries = vec![
                    entry("?", "Help", Help),
                    entry("<", "MsgIndex", Back),
                    entry("P", "PrevMsg", Prev),
                    entry("N", "NextMsg", Next),
                    entry("-", "PrevPage", PageUp),
                    entry("Spc", "NextPage", PageDown),
                    entry("D", "Delete", Delete),
                    entry("U", "Undo", Undo),
                    entry("R", "Reply", Reply),
                    entry("F", "Forward", Forward),
                    entry("E", "Archive", Archive),
                    entry("S", "Save", Save),
                    entry("*", flag, Flag),
                    entry("K", read, ReadState),
                    entry("B", "Snooze", Snooze),
                    entry("W", "WhereIs", WhereIs),
                    entry("Tab", "NextLink", NextLink),
                    entry("Ret", "OpenLink", Select),
                    entry("V", "ViewAttch", Attachments),
                    entry("^Spc", "Mark", Mark),
                    entry("Y", "Copy", Copy),
                    entry("C", "Compose", Compose),
                    entry("M", "Main Menu", MainMenu),
                    entry("L", "FldrList", FolderList),
                    entry("H", "Privacy", Privacy),
                    entry(":", "Commands", Palette),
                    entry("Q", "Quit", Quit),
                ];
                // On the first page while a warning shows.
                if self.shows_sender_warning() {
                    entries.insert(
                        2,
                        entry(crate::warnings::LOOKS_SAFE_KEY, "LooksSafe", LooksSafe),
                    );
                }
                // On the first page too while there is more to download.
                if let Some(download) = self.download_more_entry() {
                    entries.insert(2, download);
                }
                // No key of its own: the palette runs it (#138).
                if self.can_unsubscribe() {
                    entries.push(entry("", "Unsubscribe", Unsubscribe));
                }
                entries.extend(self.unsnooze_entry());
                entries
            }
            Screen::Setup => vec![
                entry("?", "Help", Help),
                entry("<", "Main Menu", Back),
                entry(">", "[Change]", Select),
                entry("P", "Prev", Prev),
                entry("N", "Next", Next),
                entry("A", "Accounts", Accounts),
                entry(":", "Commands", Palette),
                entry("Q", "Quit", Quit),
            ],
            Screen::Help => vec![
                entry("<", "Back", Back),
                entry("-", "PrevPage", PageUp),
                entry("Spc", "NextPage", PageDown),
                entry("M", "Main Menu", MainMenu),
                entry(":", "Commands", Palette),
                entry("Q", "Quit", Quit),
            ],
            Screen::Postponed => vec![
                entry("?", "Help", Help),
                entry("<", "Back", Back),
                entry(">", "[Continue]", Select),
                entry("P", "PrevMsg", Prev),
                entry("N", "NextMsg", Next),
                entry("D", "Delete", DeleteDraft),
                entry("M", "Main Menu", MainMenu),
                entry("H", "Privacy", Privacy),
                entry(":", "Commands", Palette),
                entry("Q", "Quit", Quit),
            ],
            Screen::Attachments => vec![
                entry("?", "Help", Help),
                entry("<", "MsgText", Back),
                entry(">", "[Save]", Select),
                entry("P", "PrevAttch", Prev),
                entry("N", "NextAttch", Next),
                entry("S", "Save", SaveAttachment),
                entry("A", "SaveAll", SaveAllAttachments),
                entry("C", "Compose", Compose),
                entry("M", "Main Menu", MainMenu),
                entry("H", "Privacy", Privacy),
                entry(":", "Commands", Palette),
                entry("Q", "Quit", Quit),
            ],
            Screen::Outbox => vec![
                entry("?", "Help", Help),
                entry("<", "Back", Back),
                entry(">", "[Details]", Select),
                entry("P", "PrevMsg", Prev),
                entry("N", "NextMsg", Next),
                entry("R", "Retry", Retry),
                // A message stopped over a recipient's keys has failed, so
                // it can't be taken back: `F` takes `D`'s place.
                if self.outbox.get(self.outbox_cursor).is_some_and(|row| {
                    zmail_core::key_change::stopped_over_keys(&row.job).is_some()
                }) {
                    entry("F", "ForgetKeys", ForgetKeys)
                } else {
                    entry("D", "TakeBack", CancelSend)
                },
                entry("C", "Compose", Compose),
                entry("M", "Main Menu", MainMenu),
                entry("H", "Privacy", Privacy),
                entry(":", "Commands", Palette),
                entry("Q", "Quit", Quit),
            ],
            // Answered above.
            Screen::Compose | Screen::Accounts | Screen::AddAccount | Screen::EditAccount => {
                Vec::new()
            }
        }
    }

    /// How many command-bar slots fit, and the commands on the current
    /// page (with `O OTHER CMDS` last when there are more pages).
    pub fn command_bar(&self, width: u16) -> Vec<CommandEntry> {
        let columns = usize::from(width / 13).clamp(2, 8);
        let slots = columns * 2;
        let all: Vec<CommandEntry> = self
            .commands()
            .into_iter()
            .filter(|entry| !entry.key.is_empty())
            .collect();
        if all.len() <= slots {
            return all;
        }
        let per_page = slots - 1;
        let pages = all.len().div_ceil(per_page);
        let page = self.command_page % pages;
        let mut shown: Vec<CommandEntry> = all
            .into_iter()
            .skip(page * per_page)
            .take(per_page)
            .collect();
        shown.push(entry("O", "OTHER CMDS", Cmd::OtherCmds));
        shown
    }

    /// Runs a command on the current screen.
    pub fn run(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Help => {
                if self.screen != Screen::Help {
                    self.help_from = self.screen;
                    self.goto(Screen::Help);
                }
            }
            Cmd::Back => self.back(),
            Cmd::Select => self.select(),
            Cmd::Prev => self.step(-1),
            Cmd::Next => self.step(1),
            Cmd::PageUp => self.page(-1),
            Cmd::PageDown => self.page(1),
            Cmd::WhereIs => self.where_is(),
            Cmd::Threads if self.screen == Screen::Index => self.toggle_threads(),
            Cmd::Preview if self.screen == Screen::Index => self.toggle_preview(),
            Cmd::Threads | Cmd::Preview => {}
            Cmd::Privacy => self.toggle_privacy(),
            Cmd::MainMenu => self.goto(Screen::MainMenu),
            Cmd::FolderList => self.goto(Screen::FolderList),
            Cmd::Index => {
                if self.folder.is_some() {
                    self.goto(Screen::Index);
                } else {
                    self.status = Some("Choose a folder first".to_owned());
                    self.goto(Screen::FolderList);
                }
            }
            // With no account yet, Setup is where one is added: straight
            // to Add.
            Cmd::Setup if self.accounts.is_empty() && self.screen == Screen::MainMenu => {
                self.goto(Screen::Setup);
                self.open_accounts();
                self.add_account();
            }
            Cmd::Setup => self.goto(Screen::Setup),
            Cmd::Accounts => self.open_accounts(),
            Cmd::AddAccount => self.add_account(),
            Cmd::ChangeAccount => self.change_account(),
            Cmd::DeleteAccount => self.delete_account(),
            Cmd::Attachments if self.screen == Screen::Message => self.open_attachments(),
            Cmd::SaveAttachment if self.screen == Screen::Attachments => self.ask_save_attachment(),
            Cmd::SaveAllAttachments if self.screen == Screen::Attachments => {
                self.ask_save_all_attachments()
            }
            Cmd::Attachments | Cmd::SaveAttachment | Cmd::SaveAllAttachments => {}
            Cmd::LooksSafe if self.screen == Screen::Message => self.looks_safe(),
            Cmd::LooksSafe => {}
            Cmd::DownloadMore if matches!(self.screen, Screen::Index | Screen::Message) => {
                self.download_more();
            }
            Cmd::DownloadMore => {}
            Cmd::Unsubscribe if self.screen == Screen::Message => self.unsubscribe(),
            Cmd::Unsubscribe => {}
            Cmd::Palette if self.palette_available() => self.open_palette(),
            Cmd::Palette => {}
            Cmd::Press(code, control) => {
                let modifiers = if control {
                    KeyModifiers::CONTROL
                } else {
                    KeyModifiers::NONE
                };
                self.on_key(KeyEvent::new(code, modifiers));
            }
            Cmd::Compose => self.compose(),
            Cmd::Reply => self.reply(),
            Cmd::Forward => self.forward(),
            Cmd::Outbox => self.open_outbox(),
            Cmd::Retry => self.retry_outbox(),
            Cmd::ForgetKeys => self.ask_forget_saved_keys(),
            Cmd::CancelSend => self.cancel_outbox(),
            Cmd::DeleteDraft => self.delete_postponed(),
            Cmd::Pico(pico) => self.pico(pico),
            Cmd::AddressBook => {
                self.status = Some("The address book isn't in the terminal yet".to_owned());
            }
            Cmd::Quit => self.prompt = Some(Prompt::Quit),
            Cmd::OtherCmds => self.command_page += 1,
            Cmd::NextLink => self.move_link(1),
            Cmd::PrevLink => self.move_link(-1),
            Cmd::Mark => self.set_mark(),
            Cmd::Copy => self.copy_selection(),
            Cmd::Delete => self.triage(Triage::Delete),
            Cmd::Archive => self.triage(Triage::Archive),
            Cmd::Save => self.triage(Triage::Save),
            Cmd::Flag => self.triage(Triage::Flag),
            Cmd::ReadState => self.triage(Triage::ReadState),
            Cmd::Snooze => self.triage(Triage::Snooze),
            Cmd::Unsnooze if self.shows_snoozed() => self.triage(Triage::Unsnooze),
            Cmd::Unsnooze => {}
            Cmd::Undo => self.undo(),
            Cmd::ToggleSelected => {
                let row = self.index.cursor;
                self.toggle_selected(row);
                // On to the next message, as Alpine's select does.
                self.move_index(1);
            }
            Cmd::Apply => self.apply(),
            Cmd::Complete => {}
            Cmd::Home | Cmd::End => {
                let by = if cmd == Cmd::Home {
                    -(isize::MAX / 2)
                } else {
                    isize::MAX / 2
                };
                match self.screen {
                    Screen::Message => self.scroll_pane(PaneId::Message, by),
                    Screen::Help => self.scroll_pane(PaneId::Help, by),
                    _ => self.step(by),
                }
            }
        }
    }

    pub(crate) fn goto(&mut self, screen: Screen) {
        if self.screen != screen {
            self.selection = None;
            self.command_page = 0;
        }
        self.screen = screen;
        match screen {
            Screen::FolderList => {
                self.reveal.insert(PaneId::Folders);
            }
            Screen::Index => {
                self.reveal.insert(PaneId::Index);
            }
            Screen::Help => {
                self.scroll.insert(PaneId::Help, 0);
            }
            Screen::Outbox => {
                self.reveal.insert(PaneId::Outbox);
            }
            Screen::Postponed => {
                self.reveal.insert(PaneId::Postponed);
            }
            Screen::Accounts => {
                self.reveal.insert(PaneId::Accounts);
            }
            Screen::Attachments => {
                self.reveal.insert(PaneId::Attachments);
            }
            Screen::AddAccount => {
                self.reveal.insert(PaneId::AddAccount);
            }
            Screen::EditAccount => {
                self.reveal.insert(PaneId::EditAccount);
            }
            _ => {}
        }
    }

    fn back(&mut self) {
        match self.screen {
            Screen::MainMenu => {}
            Screen::FolderList | Screen::Setup => self.goto(Screen::MainMenu),
            Screen::Accounts => self.goto(Screen::Setup),
            Screen::Index => {
                if self.index.search.take().is_some() {
                    self.load_index(None);
                    self.status = Some("Showing the whole folder again".to_owned());
                } else {
                    self.goto(Screen::FolderList);
                }
            }
            Screen::Message => {
                self.message = None;
                self.goto(Screen::Index);
            }
            Screen::Attachments => {
                self.attachments = None;
                self.goto(Screen::Message);
            }
            Screen::Help => self.goto(self.help_from),
            Screen::Postponed | Screen::Outbox => {
                let back = match self.list_from {
                    Screen::Postponed | Screen::Outbox | Screen::Help | Screen::Compose => {
                        Screen::MainMenu
                    }
                    screen => screen,
                };
                self.goto(back);
            }
            // Compose is left with ^O, ^C or ^X, Add and Change with Esc.
            Screen::Compose | Screen::AddAccount | Screen::EditAccount => {}
        }
    }

    fn select(&mut self) {
        match self.screen {
            Screen::MainMenu => {
                if let Some((_, _, _, cmd)) = MENU_ITEMS.get(self.menu_cursor) {
                    self.run(*cmd);
                }
            }
            Screen::FolderList => self.open_folder(self.folder_cursor),
            Screen::Index => self.open_entry(self.index.cursor),
            Screen::Message => {
                if let Some(link) = self.message.as_ref().and_then(|state| state.selected_link) {
                    self.prompt = Some(Prompt::OpenLink(link));
                }
            }
            Screen::Setup => self.change_setting(self.setup_cursor),
            Screen::Accounts => self.change_account(),
            Screen::Postponed => self.continue_postponed(),
            Screen::Outbox => self.outbox_details(),
            Screen::Attachments => self.ask_save_attachment(),
            Screen::Help | Screen::Compose | Screen::AddAccount | Screen::EditAccount => {}
        }
    }

    /// Moves the cursor (or in Message Text, to the next conversation).
    fn step(&mut self, by: isize) {
        match self.screen {
            Screen::MainMenu => {
                self.menu_cursor = offset(self.menu_cursor, by, MENU_ITEMS.len());
            }
            Screen::FolderList => {
                // Home and End: the first or last folder.
                if by.unsigned_abs() >= self.folders.len() {
                    let folders = self
                        .folders
                        .iter()
                        .enumerate()
                        .filter(|(_, row)| row.selectable())
                        .map(|(index, _)| index);
                    let end = if by < 0 { folders.min() } else { folders.max() };
                    if let Some(end) = end {
                        self.folder_cursor = end;
                        self.reveal.insert(PaneId::Folders);
                    }
                    return;
                }
                // Skip collection titles and gaps.
                let mut cursor = self.folder_cursor;
                loop {
                    let next = offset(cursor, by, self.folders.len());
                    if next == cursor {
                        break;
                    }
                    cursor = next;
                    if self.folders.get(cursor).is_some_and(FolderRow::selectable) {
                        self.folder_cursor = cursor;
                        break;
                    }
                }
                self.reveal.insert(PaneId::Folders);
            }
            Screen::Index => self.move_index(by),
            Screen::Message => {
                let before = self.index.cursor;
                self.move_index(by);
                if self.index.cursor == before {
                    self.status = Some(
                        if by > 0 {
                            "Already on the last message"
                        } else {
                            "Already on the first message"
                        }
                        .to_owned(),
                    );
                } else {
                    self.open_entry(self.index.cursor);
                }
            }
            Screen::Setup => self.setup_cursor = offset(self.setup_cursor, by, SETUP_ROWS.len()),
            Screen::Help => self.scroll_pane(PaneId::Help, by),
            Screen::Postponed => {
                self.postponed_cursor = offset(self.postponed_cursor, by, self.postponed.len());
                self.reveal.insert(PaneId::Postponed);
            }
            Screen::Outbox => {
                self.outbox_cursor = offset(self.outbox_cursor, by, self.outbox.len());
                self.reveal.insert(PaneId::Outbox);
            }
            Screen::Accounts => {
                self.accounts_cursor = offset(self.accounts_cursor, by, self.accounts.len());
                self.reveal.insert(PaneId::Accounts);
            }
            Screen::Attachments => {
                if let Some(list) = self.attachments.as_mut() {
                    list.cursor = offset(list.cursor, by, list.rows.len());
                }
                self.reveal.insert(PaneId::Attachments);
            }
            Screen::Compose | Screen::AddAccount | Screen::EditAccount => {}
        }
    }

    pub(crate) fn move_index(&mut self, by: isize) {
        self.index.cursor = offset(self.index.cursor, by, self.index.entries.len());
        self.reveal.insert(PaneId::Index);
        self.load_more_if_needed();
    }

    fn page(&mut self, direction: isize) {
        let pane = match self.screen {
            Screen::Message => PaneId::Message,
            Screen::Help => PaneId::Help,
            Screen::Index => PaneId::Index,
            Screen::FolderList => PaneId::Folders,
            _ => return,
        };
        let height = self.pane(pane).map_or(10, |pane| pane.height()).max(2);
        let by = direction * (height as isize - 1);
        match pane {
            PaneId::Index => self.move_index(by),
            PaneId::Folders => self.step(by),
            _ => self.scroll_pane(pane, by),
        }
    }

    pub(crate) fn pane(&self, id: PaneId) -> Option<&DrawnPane> {
        self.panes.iter().find(|pane| pane.id == id)
    }

    fn scroll_pane(&mut self, id: PaneId, by: isize) {
        let lines = self.pane(id).map_or(0, |pane| pane.lines.len());
        let height = self.pane(id).map_or(1, DrawnPane::height);
        let scroll = self.scroll.entry(id).or_default();
        *scroll = offset(*scroll, by, lines.saturating_sub(height) + 1);
    }

    fn open_folder(&mut self, position: usize) {
        if let Some(FolderRow::Local(local)) = self.folders.get(position) {
            self.folder_cursor = position;
            return match local {
                LocalFolder::Postponed { .. } => self.open_postponed(),
                LocalFolder::Outbox { .. } => self.open_outbox(),
            };
        }
        let Some(FolderRow::Folder(folder)) = self.folders.get(position).cloned() else {
            return;
        };
        self.folder_cursor = position;
        let changed = self.folder.as_ref().map(|folder| folder.selection) != Some(folder.selection);
        self.folder = Some(folder.clone());
        if changed {
            self.index = IndexState::default();
            self.preview = None;
            // A selection belongs to its folder, as in Alpine.
            self.selected.clear();
            self.scroll.insert(PaneId::Index, 0);
            self.load_index(None);
        }
        self.status = Some(format!(
            "Folder \"{}\" opened with {}",
            folder.name,
            count_noun(self.index.total, "conversation", "conversations")
        ));
        self.goto(Screen::Index);
    }

    pub(crate) fn open_entry(&mut self, position: usize) {
        let Some(entry) = self.index.entries.get(position).cloned() else {
            self.status = Some("No messages here".to_owned());
            return;
        };
        self.index.cursor = position;
        let Some(conversation) =
            self.load_conversation(entry.thread_id, entry.account_id, Opening::Opened)
        else {
            self.status = Some("That conversation is gone".to_owned());
            return;
        };
        self.message = Some(MessageState {
            conversation,
            focus: entry.message_id,
            focused: entry.message_id.is_none(),
            selected_link: None,
            find: None,
            caret: None,
            drawn_starts: Vec::new(),
            drawn_warnings: Vec::new(),
        });
        self.scroll.insert(PaneId::Message, 0);
        self.goto(Screen::Message);
        // Read once it has stayed open as long as the GUI waits.
        self.mark_read = Some((
            entry.thread_id,
            Instant::now() + zmail_actions::MARK_READ_DELAY,
        ));
    }

    fn toggle_threads(&mut self) {
        self.prefs.group_threads = !self.prefs.group_threads;
        self.save_preferences();
        self.load_index(None);
        self.status = Some(
            if self.prefs.group_threads {
                "Listing conversations"
            } else {
                "Listing single messages"
            }
            .to_owned(),
        );
    }

    fn toggle_preview(&mut self) {
        self.prefs.preview_pane = !self.prefs.preview_pane;
        self.save_preferences();
        self.status = Some(if !self.prefs.preview_pane {
            "Preview pane off".to_owned()
        } else if self.size.0 < PREVIEW_MIN_WIDTH {
            format!("The preview pane shows in terminals {PREVIEW_MIN_WIDTH} columns or wider")
        } else {
            "Preview pane on".to_owned()
        });
    }

    /// Turns privacy mode on or off and saves it for both frontends.
    fn toggle_privacy(&mut self) {
        self.privacy.on = !self.privacy.on;
        self.save_privacy();
        self.status = Some(if self.privacy.on {
            "Privacy mode on: only the message under the cursor shows its sender and subject"
                .to_owned()
        } else {
            "Privacy mode off".to_owned()
        });
    }

    fn save_privacy(&mut self) {
        let privacy = self.privacy;
        if let Err(error) = self
            .store
            .update_ui_preferences(move |preferences| preferences.privacy = privacy)
        {
            self.report(error);
        }
    }

    fn save_preferences(&mut self) {
        let terminal = self.prefs.clone();
        if let Err(error) = self
            .store
            .update_ui_preferences(move |preferences| preferences.terminal = terminal)
        {
            self.report(error);
        }
    }

    fn change_setting(&mut self, row: usize) {
        let Some(setting) = SETUP_ROWS.get(row).copied() else {
            return;
        };
        self.setup_cursor = row;
        match setting {
            SetupRow::Mouse => {
                self.prefs.mouse = !self.prefs.mouse;
                self.effects.push(Effect::MouseCapture(self.prefs.mouse));
            }
            SetupRow::Bell => self.prefs.bell = !self.prefs.bell,
            SetupRow::Preview => self.prefs.preview_pane = !self.prefs.preview_pane,
            SetupRow::Threads => {
                self.prefs.group_threads = !self.prefs.group_threads;
                self.load_index(None);
            }
            SetupRow::Ascii => self.prefs.ascii = !self.prefs.ascii,
            SetupRow::ExternalEditor => {
                self.prefs.external_editor = !self.prefs.external_editor;
                self.status = Some(if self.prefs.external_editor {
                    "External editor on: ^_ in Compose. The draft is unencrypted in a temporary \
                     file while the editor is open"
                        .to_owned()
                } else {
                    "External editor off".to_owned()
                });
            }
            SetupRow::Clipboard => {
                self.prefs.copy_clipboard = match self.prefs.copy_clipboard {
                    CopyClipboard::System => CopyClipboard::Primary,
                    CopyClipboard::Primary => CopyClipboard::System,
                };
            }
            SetupRow::CopyCommand => {
                self.prompt = Some(Prompt::Text {
                    purpose: TextPurpose::CopyCommand,
                    input: self.prefs.copy_command.clone().unwrap_or_default(),
                });
                return;
            }
            SetupRow::PrivacyAtStart => {
                self.privacy.start_on = !self.privacy.start_on;
                return self.save_privacy();
            }
        }
        self.save_preferences();
    }

    fn where_is(&mut self) {
        let purpose = match self.screen {
            Screen::Index => TextPurpose::SearchIndex,
            Screen::Message => TextPurpose::FindInMessage,
            Screen::FolderList => TextPurpose::FindFolder,
            _ => return,
        };
        let input = match purpose {
            TextPurpose::SearchIndex => self.index.search.clone().unwrap_or_default(),
            TextPurpose::FindInMessage => self
                .message
                .as_ref()
                .and_then(|state| state.find.clone())
                .unwrap_or_default(),
            _ => String::new(),
        };
        self.prompt = Some(Prompt::Text { purpose, input });
    }

    fn move_link(&mut self, by: isize) {
        let Some(state) = self.message.as_mut() else {
            return;
        };
        let count = state.conversation.links.len();
        if count == 0 {
            self.status = Some("This message has no links".to_owned());
            return;
        }
        state.selected_link = Some(match state.selected_link {
            None if by > 0 => 0,
            None => count - 1,
            Some(link) => (link as isize + by).rem_euclid(count as isize) as usize,
        });
        let link = state.selected_link.unwrap_or_default();
        self.status = Some(format!(
            "Link [{}]: {}  (Enter opens it)",
            link + 1,
            sanitize_line(&state.conversation.links[link].url)
        ));
        self.reveal.insert(PaneId::Message);
    }

    // ------------------------------------------------------------------
    // Prompts
    // ------------------------------------------------------------------

    fn prompt_key(&mut self, key: KeyEvent) {
        let Some(prompt) = self.prompt.clone() else {
            return;
        };
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match prompt {
            Prompt::Quit => match key.code {
                KeyCode::Char('y' | 'Y') => self.quit_now(),
                _ => {
                    self.prompt = None;
                    self.status = None;
                }
            },
            Prompt::OpenLink(link) => {
                self.prompt = None;
                let Some(url) = self.link_url(link) else {
                    return;
                };
                match key.code {
                    KeyCode::Char('y' | 'Y') | KeyCode::Enter if crate::links::is_mailto(&url) => {
                        self.compose_mailto(&url);
                    }
                    KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                        self.effects.push(Effect::Open(url));
                        self.status = Some("Opening the link".to_owned());
                    }
                    KeyCode::Char('c' | 'C') => {
                        self.status = Some(format!(
                            "Copied {}",
                            count_noun(url.chars().count(), "character", "characters")
                        ));
                        self.effects.push(Effect::Copy(url));
                    }
                    _ => self.status = None,
                }
            }
            Prompt::Apply => {
                self.prompt = None;
                let command = match key.code {
                    KeyCode::Char(ch) => match ch.to_ascii_lowercase() {
                        'd' => Triage::Delete,
                        'e' => Triage::Archive,
                        's' => Triage::Save,
                        '*' => Triage::Flag,
                        'k' => Triage::ReadState,
                        'b' => Triage::Snooze,
                        ';' => return self.unselect_all(),
                        _ => return,
                    },
                    _ => return,
                };
                let thread_ids = self.selected.iter().copied().collect();
                self.triage_threads(command, thread_ids);
            }
            Prompt::Save(save) => self.save_key(save, key),
            Prompt::Snooze(snooze) => self.snooze_key(snooze, key),
            Prompt::Path(path) => self.path_key(path, key),
            Prompt::Palette(palette) => self.palette_key(palette, key),
            Prompt::DeleteForGood { thread_ids, .. } => {
                self.delete_for_good_key(&thread_ids, key);
            }
            Prompt::ReplaceFile { prompt, path } => {
                self.prompt = None;
                let replace = matches!(key.code, KeyCode::Char('y' | 'Y'));
                self.replace_file_key(prompt, path, replace);
            }
            Prompt::ReplyAll {
                thread_id,
                account_id,
                message_id,
            } => {
                self.prompt = None;
                match key.code {
                    KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                        self.start_reply(thread_id, account_id, message_id, true);
                    }
                    KeyCode::Char('n' | 'N') => {
                        self.start_reply(thread_id, account_id, message_id, false);
                    }
                    _ => self.status = Some("Reply cancelled".to_owned()),
                }
            }
            Prompt::Postponed => {
                self.prompt = None;
                match key.code {
                    KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                        let drafts = self.postponed_drafts();
                        match drafts.as_slice() {
                            [only] => {
                                self.open_compose(only.id, false, crate::compose::Field::Body)
                            }
                            _ => self.open_postponed(),
                        }
                    }
                    KeyCode::Char('n' | 'N') => self.new_message(),
                    _ => {}
                }
            }
            Prompt::Confirm(confirm) => {
                self.prompt = None;
                let yes = matches!(key.code, KeyCode::Char('y' | 'Y'));
                match confirm {
                    Confirm::Send if yes => self.send(),
                    Confirm::Send if matches!(key.code, KeyCode::Char('l' | 'L')) => {
                        self.prompt = Some(Prompt::Text {
                            purpose: TextPurpose::SendLater,
                            input: String::new(),
                        });
                    }
                    Confirm::Cancel if yes => self.abandon(),
                    Confirm::DeleteDraft(draft_id) if yes => self.delete_draft(draft_id),
                    Confirm::Send => self.status = Some("Not sent".to_owned()),
                    Confirm::Cancel | Confirm::DeleteDraft(_) => {}
                }
            }
            Prompt::Unsubscribe { message_id, offer } => {
                self.prompt = None;
                self.unsubscribe_answer(message_id, *offer, key.code);
            }
            Prompt::ForgetSavedKeys { job_id, recipient } => {
                self.prompt = None;
                if matches!(key.code, KeyCode::Char('y' | 'Y')) {
                    self.forget_saved_keys(job_id, &recipient);
                } else {
                    self.status = Some("Nothing forgotten".to_owned());
                }
            }
            Prompt::RemoveAccount { account_id, .. } => {
                self.prompt = None;
                if matches!(key.code, KeyCode::Char('y' | 'Y')) {
                    self.remove_account_now(account_id);
                } else {
                    self.status = Some("Nothing removed".to_owned());
                }
            }
            Prompt::RemoveIdentity {
                identity_id,
                email,
                everywhere,
                ..
            } => {
                self.prompt = None;
                match key.code {
                    KeyCode::Char('y' | 'Y') => self.remove_identity_now(identity_id, &email),
                    KeyCode::Char('s' | 'S') if everywhere => self
                        .identity_on_server(identity_id, crate::identities::ServerChange::Remove),
                    _ => self.status = Some("Nothing removed".to_owned()),
                }
            }
            Prompt::IdentityToServer {
                identity_id,
                email,
                create,
            } => {
                self.prompt = None;
                let yes = matches!(key.code, KeyCode::Char('y' | 'Y'));
                self.identity_to_server_answer(identity_id, &email, create, yes);
            }
            Prompt::Text { purpose, mut input } => {
                match key.code {
                    KeyCode::Esc => return self.cancel_text(purpose),
                    KeyCode::Char('c' | 'g') if control => return self.cancel_text(purpose),
                    KeyCode::Enter => return self.accept_text(purpose, input),
                    KeyCode::Backspace => {
                        input.pop();
                    }
                    KeyCode::Char('u') if control => input.clear(),
                    KeyCode::Char(ch) if !control && !ch.is_control() => input.push(ch),
                    _ => return,
                }
                self.prompt = Some(Prompt::Text { purpose, input });
                self.text_changed(purpose);
            }
        }
    }

    /// Incremental search: the index follows the field as it is typed.
    fn text_changed(&mut self, purpose: TextPurpose) {
        if purpose != TextPurpose::SearchIndex {
            return;
        }
        let Some(Prompt::Text { input, .. }) = &self.prompt else {
            return;
        };
        let query = input.clone();
        let text = query.trim();
        let live = live_query(text);
        // A short last word waits for typing to pause.
        self.index.settle_at = (live != text).then(|| Instant::now() + SHORT_PREFIX_SETTLE);
        // Nothing to read when that already shows, or is only a short word.
        let unchanged =
            !text.is_empty() && (live.is_empty() || self.index.shown.as_deref() == Some(live));
        self.index.search = (!text.is_empty()).then_some(query);
        if unchanged {
            return;
        }
        self.load_index(None);
        self.index.cursor = 0;
        self.reveal.insert(PaneId::Index);
    }

    fn cancel_text(&mut self, purpose: TextPurpose) {
        self.prompt = None;
        if purpose == TextPurpose::SearchIndex && self.index.search.take().is_some() {
            self.load_index(None);
        }
    }

    fn accept_text(&mut self, purpose: TextPurpose, input: String) {
        self.prompt = None;
        let query = input.trim().to_owned();
        match purpose {
            TextPurpose::SearchIndex => {
                if query.is_empty() {
                    self.index.search = None;
                    self.load_index(None);
                    return;
                }
                self.index.search = Some(query.clone());
                self.index.settle_at = None;
                self.load_index(None);
                if live_query(&query) == query {
                    self.announce_search(&query);
                } else {
                    // Read off the UI thread: counted when it arrives.
                    self.search_announce = Some(query.clone());
                    self.status = Some(format!("Searching for \"{query}\"\u{2026}"));
                }
                self.search_server(query);
            }
            TextPurpose::FindInMessage => self.find_in_message(query),
            TextPurpose::FindFolder => self.find_folder(&query),
            TextPurpose::CopyCommand => {
                self.prefs.copy_command = (!query.is_empty()).then_some(query);
                self.save_preferences();
            }
            TextPurpose::SendLater => self.send_later(input),
            TextPurpose::FindInBody => {
                if let Some(compose) = self.compose.as_mut()
                    && !query.is_empty()
                    && !compose.find(&query)
                {
                    self.status = Some(format!("\"{query}\" isn't in the text"));
                }
            }
        }
    }

    /// The server search fallback, in the background, for the accounts
    /// the folder covers. Its hits land in the store, and the index reads
    /// them when it finishes.
    fn search_server(&mut self, query: String) {
        let (Some(sync), Some(runtime), Some(folder)) =
            (self.sync.clone(), self.runtime.clone(), self.folder.clone())
        else {
            return;
        };
        let accounts: Vec<i64> = match folder.account_id {
            Some(account_id) => vec![account_id],
            None => self.accounts.iter().map(|account| account.id).collect(),
        };
        let notices = self.notices.0.clone();
        runtime.spawn(async move {
            let mut found = 0;
            let mut failure = None;
            for account_id in accounts {
                match sync
                    .search_server_in_and_wait(account_id, Some(folder.selection), &query)
                    .await
                {
                    Ok(report) => found += report.hits.saturating_sub(report.unresolved),
                    Err(error) => failure = Some(format!("{error:#}")),
                }
            }
            let result = match failure {
                Some(error) if found == 0 => Err(error),
                _ => Ok(found),
            };
            let _ = notices.send(Notice::ServerSearchDone { query, result });
        });
    }

    fn find_in_message(&mut self, query: String) {
        let Some(state) = self.message.as_mut() else {
            return;
        };
        if query.is_empty() {
            state.find = None;
            return;
        }
        state.find = Some(query.clone());
        let needle = query.to_lowercase();
        let Some(pane) = self.panes.iter().find(|pane| pane.id == PaneId::Message) else {
            return;
        };
        let from = self.scroll.get(&PaneId::Message).copied().unwrap_or(0) + 1;
        let lines = &pane.lines;
        let found = (from..lines.len())
            .chain(0..from.min(lines.len()))
            .find(|&line| lines[line].text().to_lowercase().contains(&needle));
        match found {
            Some(line) => {
                self.scroll.insert(PaneId::Message, line.saturating_sub(2));
            }
            None => self.status = Some(format!("\"{query}\" isn't in this message")),
        }
    }

    fn find_folder(&mut self, query: &str) {
        let needle = query.to_lowercase();
        let count = self.folders.len();
        let found = (1..=count)
            .map(|step| (self.folder_cursor + step) % count.max(1))
            .find(|&position| {
                matches!(&self.folders[position], FolderRow::Folder(folder)
                    if folder.name.to_lowercase().contains(&needle))
            });
        match found {
            Some(position) => {
                self.folder_cursor = position;
                self.reveal.insert(PaneId::Folders);
            }
            None => self.status = Some(format!("No folder named \"{query}\"")),
        }
    }

    // ------------------------------------------------------------------
    // Selection and copy
    // ------------------------------------------------------------------

    fn set_mark(&mut self) {
        let Some(state) = self.message.as_mut() else {
            return;
        };
        if state.caret.take().is_some() {
            self.selection = None;
            self.status = Some("Mark cleared".to_owned());
            return;
        }
        let line = self.scroll.get(&PaneId::Message).copied().unwrap_or(0);
        let point = Point { line, column: 0 };
        state.caret = Some(point);
        self.selection = Some(Selection {
            pane: PaneId::Message,
            anchor: point,
            head: point,
        });
        self.status = Some("Mark set: the arrow keys select, y or Ctrl-C copies".to_owned());
    }

    /// Arrow keys move the caret while the mark is set; `true` when the
    /// key was used.
    fn keyboard_selection_key(&mut self, key: KeyEvent) -> bool {
        if self.screen != Screen::Message {
            return false;
        }
        let Some(caret) = self.message.as_ref().and_then(|state| state.caret) else {
            return false;
        };
        let lines = self
            .pane(PaneId::Message)
            .map_or(0, |pane| pane.lines.len());
        let width = self
            .pane(PaneId::Message)
            .map_or(1, |pane| usize::from(pane.area.width));
        let mut caret = caret;
        match key.code {
            KeyCode::Left if caret.column > 0 => caret.column -= 1,
            KeyCode::Left if caret.line > 0 => {
                caret.line -= 1;
                caret.column = width.saturating_sub(1);
            }
            KeyCode::Right if caret.column + 1 < width => caret.column += 1,
            KeyCode::Right if caret.line + 1 < lines => {
                caret.line += 1;
                caret.column = 0;
            }
            KeyCode::Up => caret.line = caret.line.saturating_sub(1),
            KeyCode::Down => caret.line = (caret.line + 1).min(lines.saturating_sub(1)),
            KeyCode::Home => caret.column = 0,
            KeyCode::End => caret.column = width.saturating_sub(1),
            KeyCode::Left | KeyCode::Right => {}
            KeyCode::Esc => {
                if let Some(state) = self.message.as_mut() {
                    state.caret = None;
                }
                self.selection = None;
                return true;
            }
            _ => return false,
        }
        if let Some(state) = self.message.as_mut() {
            state.caret = Some(caret);
        }
        if let Some(selection) = self.selection.as_mut() {
            selection.head = caret;
        }
        // Keep the caret on screen.
        let height = self.pane(PaneId::Message).map_or(1, DrawnPane::height);
        let scroll = self.scroll.entry(PaneId::Message).or_default();
        if caret.line < *scroll {
            *scroll = caret.line;
        } else if caret.line >= *scroll + height {
            *scroll = caret.line + 1 - height;
        }
        true
    }

    fn copy_selection(&mut self) {
        let Some(selection) = self.selection else {
            if self.screen == Screen::Message {
                self.status =
                    Some("Select text first: drag, or Ctrl-Space and the arrow keys".to_owned());
            }
            return;
        };
        let Some(pane) = self.pane(selection.pane) else {
            return;
        };
        let (start, end) = selection.ordered();
        let text = selected_text(&pane.lines, start, end);
        if let Some(state) = self.message.as_mut() {
            state.caret = None;
        }
        if text.is_empty() {
            return;
        }
        self.status = Some(format!(
            "Copied {}",
            count_noun(text.chars().count(), "character", "characters")
        ));
        self.effects.push(Effect::Copy(text));
    }

    // ------------------------------------------------------------------
    // The mouse
    // ------------------------------------------------------------------

    fn on_mouse(&mut self, mouse: MouseEvent) {
        // Shift leaves the mouse to the terminal's own selection; most
        // terminals don't even report it.
        if mouse.modifiers.contains(KeyModifiers::SHIFT) {
            return;
        }
        // While a question is asked, only its answers on the command bar
        // can be clicked.
        if self.prompt.is_some() {
            if self.picker_mouse(mouse) || self.snooze_mouse(mouse) || self.palette_mouse(mouse) {
                return;
            }
            if let MouseEventKind::Down(MouseButton::Left) = mouse.kind
                && let Some(cmd) = self.command_at(mouse.column, mouse.row)
            {
                if let Cmd::Pico(pico) = cmd {
                    return self.prompt_key(pico.key());
                }
                let field = matches!(
                    self.prompt,
                    Some(
                        Prompt::Text { .. } | Prompt::Save(_) | Prompt::Path(_) | Prompt::Snooze(_)
                    )
                );
                let answer = match cmd {
                    Cmd::Select if field => KeyCode::Enter,
                    Cmd::Select => KeyCode::Char('y'),
                    Cmd::Copy => KeyCode::Char('c'),
                    Cmd::Complete => KeyCode::Tab,
                    Cmd::FolderList => {
                        return self
                            .prompt_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
                    }
                    Cmd::Prev => KeyCode::Up,
                    Cmd::Next => KeyCode::Down,
                    Cmd::Delete => KeyCode::Char('d'),
                    Cmd::Archive => KeyCode::Char('e'),
                    Cmd::Save => KeyCode::Char('s'),
                    Cmd::Flag => KeyCode::Char('*'),
                    Cmd::ReadState => KeyCode::Char('k'),
                    Cmd::Snooze => KeyCode::Char('b'),
                    Cmd::ToggleSelected => KeyCode::Char(';'),
                    _ if field || self.prompt == Some(Prompt::Apply) => KeyCode::Esc,
                    _ => KeyCode::Char('n'),
                };
                self.prompt_key(KeyEvent::new(answer, KeyModifiers::NONE));
            }
            return;
        }
        let (x, y) = (mouse.column, mouse.row);
        if self.screen == Screen::Compose {
            return self.compose_mouse(mouse);
        }
        self.mouse.position = (x, y);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => self.mouse_down(x, y),
            MouseEventKind::Drag(MouseButton::Left) => self.mouse_drag(x, y),
            MouseEventKind::Up(MouseButton::Left) => self.mouse_up(x, y),
            MouseEventKind::ScrollUp => self.wheel(x, y, -1),
            MouseEventKind::ScrollDown => self.wheel(x, y, 1),
            _ => {}
        }
    }

    /// The command bar entry at (`x`, `y`).
    fn command_at(&self, x: u16, y: u16) -> Option<Cmd> {
        self.command_targets
            .iter()
            .find(|(area, _)| area.contains(ratatui::layout::Position { x, y }))
            .map(|(_, cmd)| *cmd)
    }

    fn mouse_down(&mut self, x: u16, y: u16) {
        if let Some(cmd) = self.command_at(x, y) {
            self.status = None;
            self.run(cmd);
            return;
        }
        let Some(pane) = self.panes.iter().find(|pane| pane.contains(x, y)) else {
            return;
        };
        let (id, point) = (pane.id, pane.point_at(x, y));
        let now = Instant::now();
        // Clicks on the index's marker column each select or unselect,
        // however quick.
        let marker = id == PaneId::Index && point.column < crate::view::MARKER_WIDTH;
        let clicks = match self.mouse.last_press {
            Some((at, last_x, last_y, clicks))
                if !marker
                    && now.duration_since(at) < MULTI_CLICK
                    && (last_x, last_y) == (x, y) =>
            {
                clicks % 3 + 1
            }
            _ => 1,
        };
        self.mouse.last_press = Some((now, x, y, clicks));
        self.mouse.press = Some((id, point, clicks));
        self.mouse.dragged = false;
        self.selection = match clicks {
            2 => self.word_selection(id, point),
            3 => self.line_selection(id, point),
            _ => None,
        };
    }

    fn word_selection(&self, id: PaneId, point: Point) -> Option<Selection> {
        let text = self.pane(id)?.lines.get(point.line)?.text();
        let (start, end) = word_at(&text, point.column)?;
        Some(Selection {
            pane: id,
            anchor: Point {
                line: point.line,
                column: start,
            },
            head: Point {
                line: point.line,
                column: end,
            },
        })
    }

    fn line_selection(&self, id: PaneId, point: Point) -> Option<Selection> {
        let pane = self.pane(id)?;
        let (first, last) = logical_line(&pane.lines, point.line);
        Some(Selection {
            pane: id,
            anchor: Point {
                line: first,
                column: 0,
            },
            head: Point {
                line: last,
                column: usize::MAX / 2,
            },
        })
    }

    fn mouse_drag(&mut self, x: u16, y: u16) {
        let Some((id, anchor, _)) = self.mouse.press else {
            return;
        };
        let Some(pane) = self.pane(id) else {
            return;
        };
        // Past the top or bottom edge, the pane scrolls.
        let top = pane.area.y;
        let bottom = pane.area.y + pane.area.height;
        if y < top {
            self.scroll_pane(id, -1);
        } else if y >= bottom {
            self.scroll_pane(id, 1);
        }
        self.extend_drag(id, anchor, x, y);
    }

    fn extend_drag(&mut self, id: PaneId, anchor: Point, x: u16, y: u16) {
        let Some(pane) = self.pane(id) else {
            return;
        };
        let scroll = self.scroll.get(&id).copied().unwrap_or(pane.scroll);
        let shown = DrawnPane {
            scroll,
            ..pane.clone()
        };
        let head = shown.point_at(x, y);
        self.mouse.dragged = true;
        self.selection = Some(Selection {
            pane: id,
            anchor,
            head,
        });
    }

    /// While a drag rests past a pane's top or bottom edge, keep
    /// scrolling.
    fn drag_past_edge(&mut self) {
        let Some((id, anchor, _)) = self.mouse.press else {
            return;
        };
        if !self.mouse.dragged {
            return;
        }
        let (x, y) = self.mouse.position;
        let Some(pane) = self.pane(id) else {
            return;
        };
        if y < pane.area.y {
            self.scroll_pane(id, -1);
        } else if y >= pane.area.y + pane.area.height {
            self.scroll_pane(id, 1);
        } else {
            return;
        }
        self.extend_drag(id, anchor, x, y);
    }

    fn mouse_up(&mut self, x: u16, y: u16) {
        let Some((id, point, clicks)) = self.mouse.press.take() else {
            return;
        };
        if self.mouse.dragged || clicks > 1 {
            // Copy on select, as Zellij's `copy_on_select`.
            self.copy_selection();
            return;
        }
        if self.pane(id).is_none_or(|pane| !pane.contains(x, y)) {
            return;
        }
        self.click(id, point);
    }

    /// A single click on `point` of pane `id`.
    fn click(&mut self, id: PaneId, point: Point) {
        self.selection = None;
        let Some(line) = self.pane(id).and_then(|pane| pane.lines.get(point.line)) else {
            return;
        };
        let target = line.target;
        let link = line
            .links
            .iter()
            .find(|(cells, _)| cells.contains(&point.column))
            .map(|(_, link)| *link);
        match id {
            PaneId::Menu => {
                if let Some(item) = target {
                    self.menu_cursor = item;
                    self.select();
                }
            }
            PaneId::Folders => {
                if let Some(row) = target {
                    self.open_folder(row);
                }
            }
            PaneId::Index => {
                if let Some(row) = target {
                    let width = self.size.0;
                    if point.column < crate::view::MARKER_WIDTH {
                        // The marker column selects, as `;` does.
                        self.toggle_selected(row);
                    } else if self.preview_shown(width) && self.index.cursor != row {
                        self.index.cursor = row;
                    } else {
                        self.open_entry(row);
                    }
                }
            }
            PaneId::Message => {
                if let Some(link) = link {
                    if let Some(state) = self.message.as_mut() {
                        state.selected_link = Some(link);
                    }
                    self.prompt = Some(Prompt::OpenLink(link));
                }
            }
            PaneId::Preview => {
                if link.is_some() {
                    // Links open from Message Text, where they are numbered
                    // for the keyboard too.
                    self.open_entry(self.index.cursor);
                }
            }
            PaneId::Setup => {
                if let Some(row) = target {
                    self.change_setting(row);
                }
            }
            PaneId::Postponed => {
                if let Some(row) = target {
                    self.postponed_cursor = row;
                    self.continue_postponed();
                }
            }
            PaneId::Outbox => {
                if let Some(row) = target {
                    self.outbox_cursor = row;
                    self.outbox_details();
                }
            }
            PaneId::Accounts => {
                if let Some(row) = target {
                    self.accounts_cursor = row;
                }
            }
            PaneId::Attachments => {
                if let (Some(row), Some(list)) = (target, self.attachments.as_mut()) {
                    list.cursor = row;
                }
            }
            PaneId::AddAccount => {
                if let (Some(row), Some(add)) = (target, self.add.as_mut()) {
                    if add.step == crate::accounts::Step::Method {
                        add.method_cursor = row;
                    } else {
                        add.focus = row;
                    }
                }
            }
            PaneId::EditAccount => {
                if let (Some(row), Some(edit)) = (target, self.edit.as_mut()) {
                    edit.cursor = row;
                }
            }
            PaneId::Help | PaneId::Picker | PaneId::Palette => {}
        }
    }

    fn wheel(&mut self, x: u16, y: u16, direction: isize) {
        let Some(id) = self
            .panes
            .iter()
            .find(|pane| pane.contains(x, y))
            .map(|pane| pane.id)
        else {
            return;
        };
        let by = direction * WHEEL_LINES as isize;
        match id {
            PaneId::Index => self.move_index(by),
            PaneId::Folders => self.step(by),
            PaneId::Menu => self.step(direction),
            PaneId::Setup => {
                self.setup_cursor = offset(self.setup_cursor, direction, SETUP_ROWS.len())
            }
            PaneId::Message | PaneId::Preview | PaneId::Help => self.scroll_pane(id, by),
            PaneId::Postponed | PaneId::Outbox | PaneId::Accounts | PaneId::Attachments => {
                self.step(direction)
            }
            PaneId::AddAccount | PaneId::EditAccount => self.scroll_pane(id, by),
            PaneId::Picker | PaneId::Palette => {}
        }
    }

    /// The question or field on the status line, as text.
    pub(crate) fn prompt_text(&self) -> Option<String> {
        Some(match self.prompt.as_ref()? {
            Prompt::Quit => "Really quit Zmail? (y/n)".to_owned(),
            Prompt::OpenLink(link) => {
                let link = self.message.as_ref()?.conversation.links.get(*link)?;
                let warning = misleading_host(&link.text, &link.url)
                    .map(|shown| format!(" The link text shows {shown}, but it goes elsewhere."))
                    .unwrap_or_default();
                if crate::links::is_mailto(&link.url) {
                    // The desktop app's link dialog, in its words.
                    format!(
                        "Write to {}? It opens a new message in Zmail.{warning} \
                         (y write, c copy, n cancel)",
                        sanitize_line(&link.url)
                    )
                } else {
                    format!(
                        "Open {}?{warning} (y open, c copy, n cancel)",
                        sanitize_line(&link.url)
                    )
                }
            }
            Prompt::Text { purpose, input } => format!("{}: {input}", purpose.label()),
            Prompt::Apply => format!(
                "Apply to {}: D delete, E archive, S save, * flag, K read/unread, B snooze",
                count_noun(self.selected.len(), "conversation", "conversations")
            ),
            Prompt::Save(save) => save.label(),
            Prompt::Snooze(snooze) => snooze.label(),
            Prompt::ReplyAll { .. } => "Reply to all recipients? (y/n, ^C cancels)".to_owned(),
            Prompt::Postponed => "Continue postponed composition? (y/n, ^C cancels)".to_owned(),
            Prompt::Confirm(Confirm::Send) => "Send message? (y/n, l later)".to_owned(),
            Prompt::Confirm(Confirm::Cancel) => {
                "Cancel message? y deletes it, n keeps writing (^O postpones it)".to_owned()
            }
            Prompt::Confirm(Confirm::DeleteDraft(_)) => {
                "Delete this postponed message? (y/n)".to_owned()
            }
            Prompt::Path(path) => path.label(),
            Prompt::Palette(palette) => format!(": {}", palette.query),
            Prompt::ReplaceFile { path, .. } => format!(
                "{} is already there. Replace it? (y/n)",
                sanitize_line(
                    &path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                )
            ),
            Prompt::DeleteForGood {
                thread_ids,
                permanent,
            } => crate::triage::delete_for_good_question(*permanent, thread_ids.len()),
            Prompt::Unsubscribe { offer, .. } => crate::unsubscribe::question(offer),
            Prompt::ForgetSavedKeys { recipient, .. } => crate::outbox::forget_question(recipient),
            Prompt::RemoveAccount { account_id, lines } => self.remove_question(*account_id, lines),
            Prompt::RemoveIdentity {
                email,
                note,
                everywhere: false,
                ..
            } => format!("Remove {email}? {note} (y/n)"),
            Prompt::RemoveIdentity { email, note, .. } => format!(
                "Remove {email}? {note} (y from Zmail, s from Zmail and the server, n keeps it)"
            ),
            Prompt::IdentityToServer {
                email,
                create: false,
                ..
            } => format!("Saved {email}. Update the server too? (y/n)"),
            Prompt::IdentityToServer { email, .. } => {
                format!("Added {email}. Create it on the server too? (y/n)")
            }
        })
    }

    /// The title bar's right side: the folder, and where the cursor is.
    pub(crate) fn title_detail(&self) -> String {
        let folder = self
            .folder
            .as_ref()
            .map(|folder| folder.name.clone())
            .unwrap_or_default();
        let position = match self.screen {
            Screen::Index | Screen::Message if !self.index.entries.is_empty() => {
                let noun = if self.prefs.group_threads || self.index.search.is_some() {
                    "Conv"
                } else {
                    "Msg"
                };
                let total = if self.prefs.group_threads || self.index.search.is_some() {
                    self.index.total.max(self.index.entries.len())
                } else {
                    self.index.entries.len()
                };
                format!("  {noun} {} of {total}", self.index.cursor + 1)
            }
            _ => String::new(),
        };
        let folder = match &self.index.search {
            Some(query) if matches!(self.screen, Screen::Index | Screen::Message) => {
                format!("Search \"{}\" in {folder}", text::truncate(query, 24, "…"))
            }
            _ if folder.is_empty() => String::new(),
            _ => format!("Folder: {folder}"),
        };
        format!("{folder}{position}")
    }
}

/// `position` moved `by`, kept within `0..len`.
fn offset(position: usize, by: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    (position as isize + by).clamp(0, len as isize - 1) as usize
}

/// A sentence as the status line says it, which ends without a full stop.
fn status_sentence(sentence: &str) -> String {
    sentence.strip_suffix('.').unwrap_or(sentence).to_owned()
}
