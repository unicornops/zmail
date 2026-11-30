//! Every command the UI offers, as a GPUI action.
//!
//! Buttons dispatch these actions instead of calling view methods, and the
//! default keymap (`keymaps/default.json`) binds keys to them, so a command
//! behaves the same however it is triggered. The names are `zmail::Name`,
//! which is what the keymap file uses.
//!
//! Contexts, from the outside in (deeper contexts win when two bindings
//! share a keystroke):
//!
//! | Context | Element |
//! |---|---|
//! | `Workspace` | the window root |
//! | `Sidebar` | accounts and mailboxes |
//! | `MessageList` | threads, search results, drafts, outbox |
//! | `Reader` | the open conversation |
//! | `ComposeWindow` | a compose window's root |
//! | `Compose` | the open draft |
//! | `RecipientField` | a To, Cc or Bcc field (`showing_suggestions` while its suggestions show) |
//! | `AccountSetup` | the add-account flow |
//! | `CommandPalette` | the command palette's search field and results |
//! | `TextInput` | any text field (owned by the text input component) |
//!
//! The application commands at the top (Quit, Hide, Minimize, …) have no
//! context: [`crate::menus::init`] handles them app-wide, so they work from
//! the native macOS menu bar even when no Zmail element has focus.

use gpui::{Action, actions};

actions!(
    zmail,
    [
        // ---- Application (handled app-wide) ------------------------------
        /// Quit Zmail.
        Quit,
        /// Hide Zmail (macOS).
        Hide,
        /// Hide every other application (macOS).
        HideOthers,
        /// Show every hidden application (macOS).
        ShowAll,
        /// Minimise the active window.
        Minimize,
        /// Zoom (maximise or restore) the active window.
        Zoom,
        /// Open the Settings window.
        OpenSettings,
        // ---- Workspace --------------------------------------------------
        /// Start a new message.
        NewMessage,
        /// Open the account setup form.
        AddAccount,
        /// Show the selected mailbox's conversations.
        ShowMail,
        /// Go to the inbox: the Unified Inbox when there are several
        /// accounts, else the account's Inbox.
        GoToInbox,
        /// Show the drafts list.
        ShowDrafts,
        /// Show the outbox.
        ShowOutbox,
        /// Retry sending the selected outbox message.
        RetryOutbox,
        /// Open the command palette, or close it if it is open.
        ToggleCommandPalette,
        /// Show the keyboard shortcut cheat sheet, or close it if it is
        /// open.
        ShowKeyboardShortcuts,
        /// Move focus to the search field.
        FocusSearch,
        /// Search only the folder the search started in.
        SearchInFolder,
        /// Widen the search to the folder's whole account.
        SearchInAccount,
        /// Widen the search to every account.
        SearchAllAccounts,
        /// Sync the selected account.
        SyncAccount,
        /// Sync every account.
        SyncAll,
        /// Switch between the light and dark theme.
        ToggleTheme,
        /// Switch the message list between comfortable and compact rows.
        ToggleDensity,
        /// Show or hide the sidebar.
        ToggleSidebar,
        /// Turn privacy mode on or off: while it is on, only the selected
        /// conversation shows its sender, subject and preview.
        TogglePrivacyMode,
        /// In the single-pane layout, go back from the detail pane to the
        /// list.
        GoBack,
        /// Move focus to the next pane (sidebar, list, detail).
        FocusNextPane,
        /// Move focus to the previous pane.
        FocusPreviousPane,
        /// Move focus to the next control (button, link, toggle) in the
        /// focused pane, back to the pane itself after the last.
        FocusNextControl,
        /// Move focus to the previous control (in the focused pane).
        FocusPreviousControl,
        /// Close the topmost overlay: the account form, the error banner,
        /// the status message, or search.
        Cancel,
        /// Reverse the most recent archive, delete, move, flag or read
        /// change.
        Undo,
        // ---- Lists (Sidebar, MessageList) --------------------------------
        /// Select the next row.
        SelectNext,
        /// Select the previous row.
        SelectPrevious,
        /// Select the first row.
        SelectFirst,
        /// Select the last row.
        SelectLast,
        /// Open the selected row and move focus to where it opened.
        OpenSelected,
        // ---- Message list selection --------------------------------------
        /// Add the next row to the selection.
        ExtendSelectionDown,
        /// Add the previous row to the selection.
        ExtendSelectionUp,
        /// Select every conversation in the list.
        SelectAll,
        // ---- Conversation (MessageList, Reader) --------------------------
        /// Reply to the sender of the latest message.
        Reply,
        /// Reply to everyone on the latest message.
        ReplyAll,
        /// Forward the latest message.
        Forward,
        /// Archive the selected conversation.
        Archive,
        /// Delete the selected conversation.
        Delete,
        /// Snooze the selected conversation: pick when it comes back to
        /// the Inbox, unread.
        Snooze,
        /// Bring the selected snoozed conversation back to the Inbox now.
        Unsnooze,
        /// Ask to be reminded about the selected conversation if no reply
        /// arrives by a time to pick.
        RemindIfNoReply,
        /// Cancel the selected conversation's follow-up reminder, waiting
        /// or come due.
        CancelReminder,
        /// Flag or unflag the selected conversation.
        ToggleFlag,
        /// Mark the selected conversation read or unread.
        ToggleRead,
        /// Save every attachment of the selected conversation into a folder
        /// the user picks (Save All).
        SaveAttachments,
        /// Unsubscribe from the mailing list of the open conversation's
        /// newest message that offers it, after asking (#138).
        Unsubscribe,
        // ---- Reader --------------------------------------------------------
        /// Scroll the conversation up a little.
        ScrollUp,
        /// Scroll the conversation down a little.
        ScrollDown,
        /// Scroll the conversation up a page.
        PageUp,
        /// Scroll the conversation down a page.
        PageDown,
        /// Move to the next message of the conversation.
        NextMessage,
        /// Move to the previous message of the conversation.
        PreviousMessage,
        /// Expand or collapse the current message.
        ToggleMessage,
        // ---- Forms (Compose, AccountSetup) -------------------------------
        // Tab between fields is the text input's own binding.
        /// Send the open draft.
        Send,
        /// Pick a time for the open draft to send at (Send Later).
        SendLater,
        /// Save the open draft.
        SaveDraft,
        /// Discard the open draft, after asking unless it is empty.
        DiscardDraft,
        /// Pick files to attach to the open draft.
        AddAttachment,
        /// Show the Cc field of the open draft and move focus to it.
        ShowCc,
        /// Show the Bcc field of the open draft and move focus to it.
        ShowBcc,
        /// Pick a template to insert into the open draft (#138).
        InsertTemplate,
        /// Save the open draft's subject and text as a new template.
        SaveAsTemplate,
        /// Continue the add-account flow to its next step (storing the
        /// account at the end of the server settings).
        ContinueSetup,
    ]
);

/// Move the selected conversation to a mailbox. It needs a mailbox, so it
/// comes from a button (and later the Move to… picker), not the keymap.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = zmail, no_json)]
pub struct MoveToMailbox {
    /// Destination mailbox id.
    pub mailbox_id: i64,
}

/// Reply to one message of the open conversation (its header's Reply
/// button), rather than to the latest.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = zmail, no_json)]
pub struct ReplyToMessage {
    /// Local message id.
    pub message_id: i64,
}

/// Remove one attachment from the open draft.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = zmail, no_json)]
pub struct RemoveAttachment {
    /// Draft attachment id.
    pub attachment_id: i64,
}

/// Open a received attachment with the system's default app, after a
/// warning if it is a program or script.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = zmail, no_json)]
pub struct OpenAttachment {
    /// Received attachment id.
    pub attachment_id: i64,
}

/// Save a received attachment where the user picks.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = zmail, no_json)]
pub struct SaveAttachmentAs {
    /// Received attachment id.
    pub attachment_id: i64,
}

/// Save every attachment of one message into a folder the user picks
/// (the message's More menu).
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = zmail, no_json)]
pub struct SaveMessageAttachments {
    /// Message id.
    pub message_id: i64,
}

/// Hide a message's sender-safety banner ("Looks safe"). The choice is
/// stored with the message; other messages from the sender still warn.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = zmail, no_json)]
pub struct DismissSenderWarning {
    /// Message id.
    pub message_id: i64,
}

/// Retry on the reader's "Couldn't download this message" banner, and
/// Download More on its "More to download" banner: fetch the
/// conversation's missing message bodies again.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = zmail, no_json)]
pub struct RetryDownload {
    /// Thread id.
    pub thread_id: i64,
}

/// "Load remote content" on a message's remote-content banner: allows it
/// for that message until Zmail quits (ADR 0006).
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = zmail, no_json)]
pub struct LoadRemoteContent {
    /// Message id.
    pub message_id: i64,
}

/// "Always for this sender" on a message's remote-content banner: stores
/// the choice for the message's sender on its account.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = zmail, no_json)]
pub struct AlwaysLoadRemoteContent {
    /// Message id.
    pub message_id: i64,
}

/// "Block" on the banner of a sender whose remote content always loads:
/// undoes "Always for this sender".
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = zmail, no_json)]
pub struct BlockRemoteContent {
    /// Message id.
    pub message_id: i64,
}

/// Send the open draft from another of the account's identities.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = zmail, no_json)]
pub struct SelectIdentity {
    /// Identity id.
    pub identity_id: i64,
}

/// Insert one template into the open draft: the template picker's rows
/// and the palette's Insert Template entries.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = zmail, no_json)]
pub struct ApplyTemplate {
    /// Template id.
    pub template_id: i64,
}

/// Actions the default keymap leaves unbound, and why.
#[cfg(test)]
pub(crate) const ACTIONS_WITHOUT_KEYS: &[(&str, &str)] = &[
    ("zmail::MoveToMailbox", "needs a mailbox argument"),
    (
        "zmail::Unsnooze",
        "a command of the Snoozed view; the menus and the palette reach it",
    ),
    (
        "zmail::RemindIfNoReply",
        "the reader, the menus and the palette reach it",
    ),
    (
        "zmail::CancelReminder",
        "a command of a conversation with a reminder; the menus and the palette reach it",
    ),
    ("zmail::ReplyToMessage", "needs a message argument"),
    ("zmail::RemoveAttachment", "needs an attachment argument"),
    ("zmail::SelectIdentity", "needs an identity argument"),
    ("zmail::ApplyTemplate", "needs a template argument"),
    (
        "zmail::SaveAsTemplate",
        "rarely used; Message → Save as Template… and the template picker's own row",
    ),
    ("zmail::OpenAttachment", "needs an attachment argument"),
    ("zmail::SaveAttachmentAs", "needs an attachment argument"),
    ("zmail::SaveMessageAttachments", "needs a message argument"),
    (
        "zmail::DismissSenderWarning",
        "needs a message argument; it is the banner's Looks safe button",
    ),
    (
        "zmail::LoadRemoteContent",
        "needs a message argument; it is the remote-content banner's button",
    ),
    (
        "zmail::RetryDownload",
        "needs a conversation argument; it is the download-failed banner's button",
    ),
    (
        "zmail::AlwaysLoadRemoteContent",
        "needs a message argument; it is the remote-content banner's button",
    ),
    (
        "zmail::BlockRemoteContent",
        "needs a message argument; it is the remote-content banner's button",
    ),
    (
        "zmail::Unsubscribe",
        "rarely used, and always asks first; the Message menu, the palette and the reader",
    ),
    (
        "zmail::ToggleDensity",
        "a View menu setting, rarely switched; no key to collide with",
    ),
    (
        "zmail::GoToInbox",
        "the Gmail keymap's g i; otherwise the sidebar and the palette's Go to Inbox",
    ),
    (
        "zmail::ShowAll",
        "the macOS menu bar has no standard key for it",
    ),
    (
        "zmail::Zoom",
        "the macOS menu bar has no standard key for it",
    ),
];
