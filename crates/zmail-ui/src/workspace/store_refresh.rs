//! What a store refresh reads, apart from where it reads it (#625).
//!
//! [`WorkspaceView::refresh_from_store`] reads the store on the UI thread,
//! as the commands that change mail need: their change shows in the frame
//! they run in. The periodic refresh, which shows what a sync wrote, reads
//! the same on a background thread instead ([`read`] is `Send` work on
//! its own connection) and applies it on the UI thread, unless the user
//! changed what it was read for in the meantime. At a million
//! conversations its reads took about 110 ms, most of it counting Flagged,
//! which held up a frame every 5 s.
//!
//! The sidebar's counts ([`read_sidebar_counts`]) read every flagged
//! conversation and every reminder, so the refresh after a change leaves
//! them out and the window reads them in the background after it (#633).

use std::collections::HashMap;

use zmail_core::{
    AccountOverview, AccountSummary, DraftSummary, IdentitySummary, MailboxSelection,
    MailboxSummary, OutboxJobSummary, ThreadCounts, ThreadMarks, ThreadState, ThreadView,
    VirtualMailbox,
};
use zmail_store::LocalStore;

use super::listed_in_drafts;
use crate::ListMode;
use crate::message_list::{ReadRows, RowsToRead};

/// The workspace state a refresh starts from and decides again: which
/// account, folder and conversation are shown, and the list's selection.
/// A background read whose inputs no longer match the window's is dropped.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RefreshInputs {
    pub(crate) selected_account_id: Option<i64>,
    pub(crate) selected_mailbox_id: Option<i64>,
    pub(crate) selected_thread_id: Option<i64>,
    pub(crate) virtual_mailbox: Option<VirtualMailbox>,
    pub(crate) list_mode: ListMode,
    /// The list's multi-row selection.
    pub(crate) list_selection: Vec<i64>,
    /// Whether outbox jobs of the last session are still waiting, so every
    /// job is read to see which were sent.
    pub(crate) last_session_jobs: bool,
}

/// What a refresh read, and the selection it decided from it.
pub(crate) struct StoreRefresh {
    pub(crate) accounts: Result<Vec<AccountSummary>, String>,
    /// The quiet notice of each account whose automatic replies are on or
    /// will be.
    pub(crate) auto_reply_notices: HashMap<i64, String>,
    pub(crate) all_mailboxes: Result<Vec<MailboxSummary>, String>,
    /// The selected account's mailboxes.
    pub(crate) mailboxes: Vec<MailboxSummary>,
    pub(crate) selected_account_id: Option<i64>,
    pub(crate) selected_mailbox_id: Option<i64>,
    pub(crate) selected_thread_id: Option<i64>,
    /// The shown virtual mailbox's counts, if one is shown.
    pub(crate) virtual_counts: Option<ThreadCounts>,
    pub(crate) account: Option<AccountOverview>,
    pub(crate) identities: Vec<IdentitySummary>,
    pub(crate) unsent_drafts: Vec<DraftSummary>,
    pub(crate) drafts: Vec<DraftSummary>,
    pub(crate) outbox_jobs: Vec<OutboxJobSummary>,
    /// Every outbox job, sent ones too, when the inputs asked for them.
    pub(crate) every_outbox_job: Option<Vec<OutboxJobSummary>>,
    /// The sidebar's counts (background reads only: after a change the
    /// window reads them in the background on their own).
    pub(crate) sidebar_counts: Option<SidebarCounts>,
    /// The marks of the list's multi-row selection, if it has one.
    pub(crate) list_marks: Option<Result<Vec<ThreadMarks>, String>>,
    /// The open conversation, read for the reader (background reads only:
    /// the UI thread reads it when the reader next needs it).
    pub(crate) thread_view: Option<Option<ThreadView>>,
    /// The list's rows, read again (background reads only).
    pub(crate) rows: Option<ReadRows>,
}

/// The sidebar's counts, which grow with the flagged conversations and
/// the reminders in the store.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SidebarCounts {
    /// Unread conversations in Flagged.
    pub(crate) flagged_unread: usize,
    /// The Reminders view's counts, which show or hide its row.
    pub(crate) reminders: ThreadCounts,
}

/// Reads the sidebar's counts.
pub(crate) fn read_sidebar_counts(store: &LocalStore) -> SidebarCounts {
    SidebarCounts {
        flagged_unread: store
            .selection_counts(&MailboxSelection::Virtual(VirtualMailbox::Flagged))
            .map(|counts| counts.unread_threads)
            .unwrap_or_default(),
        reminders: store
            .selection_counts(&MailboxSelection::Virtual(VirtualMailbox::Reminders))
            .unwrap_or_default(),
    }
}

/// What a background read needs besides the inputs: the open conversation,
/// the list's rows and the sidebar's counts are read with the rest, so the
/// UI thread does not read them again.
pub(crate) struct ReadAlso {
    pub(crate) rows: RowsToRead,
}

/// Reads the store for a refresh from `inputs`, deciding the account,
/// folder and conversation to show as the window would.
pub(crate) fn read(
    store: &LocalStore,
    inputs: &RefreshInputs,
    also: Option<&ReadAlso>,
) -> StoreRefresh {
    let error = |error: anyhow::Error| error.to_string();
    let accounts = store.list_accounts().map_err(error);
    let listed_accounts = accounts.as_deref().unwrap_or_default();

    let now = zmail_core::time::now();
    let auto_reply_notices = store
        .auto_replies()
        .unwrap_or_default()
        .into_iter()
        .filter(|(account_id, _)| {
            listed_accounts.iter().any(|account| {
                account.id == *account_id && account.protocol == zmail_core::ProtocolKind::Jmap
            })
        })
        .filter_map(|(account_id, reply)| {
            zmail_setup::auto_reply::notice(&reply, &now).map(|notice| (account_id, notice))
        })
        .collect();

    let all_mailboxes = store.list_all_mailboxes().map_err(error);
    let listed_mailboxes = all_mailboxes.as_deref().unwrap_or_default();

    let mut selected_account_id = inputs
        .selected_account_id
        .filter(|selected_id| {
            listed_accounts
                .iter()
                .any(|account| account.id == *selected_id)
        })
        .or_else(|| listed_accounts.first().map(|account| account.id));
    let mut selected_mailbox_id = inputs.selected_mailbox_id;
    let mut selected_thread_id = inputs.selected_thread_id;

    // A virtual mailbox acts on the open thread's account and mailbox.
    let virtual_counts = inputs.virtual_mailbox.map(|virtual_mailbox| {
        let selection = MailboxSelection::Virtual(virtual_mailbox);
        let counts = store.selection_counts(&selection).unwrap_or_default();
        let open = open_thread_still_listed(store, inputs, &selection)
            .map(|thread| (thread.id, thread.account_id, thread.mailbox_id))
            .or_else(|| {
                store
                    .first_selection_thread(&selection)
                    .ok()
                    .flatten()
                    .map(|row| (row.id, row.account_id, row.mailbox_id))
            });
        selected_thread_id = open.map(|(thread_id, _, _)| thread_id);
        if let Some((_, account_id, mailbox_id)) = open {
            selected_account_id = Some(account_id);
            selected_mailbox_id = Some(mailbox_id);
        }
        counts
    });

    let account = selected_account_id
        .and_then(|account_id| store.account_overview(account_id).ok().flatten());
    let identities = selected_account_id
        .and_then(|account_id| store.list_identities(account_id).ok())
        .unwrap_or_default();
    let mailboxes: Vec<MailboxSummary> = listed_mailboxes
        .iter()
        .filter(|mailbox| Some(mailbox.account_id) == selected_account_id)
        .cloned()
        .collect();
    // Drafts and the outbox are Favourites: every account's. Sent
    // messages leave both (and are not read at all, so the refresh
    // does not grow with every message sent).
    let unsent_drafts = store.list_unsent_drafts(None).unwrap_or_default();
    let drafts = unsent_drafts
        .iter()
        .filter(|draft| listed_in_drafts(draft.state))
        .cloned()
        .collect();
    let outbox_jobs = store.list_unsent_outbox_jobs(None).unwrap_or_default();
    // The Outbox's list leaves sent jobs out; only until the last
    // session's few are settled is every job read.
    let every_outbox_job = inputs
        .last_session_jobs
        .then(|| store.list_outbox_jobs(None).unwrap_or_default());

    selected_mailbox_id = selected_mailbox_id
        .filter(|selected_id| mailboxes.iter().any(|mailbox| mailbox.id == *selected_id))
        .or_else(|| mailboxes.first().map(|mailbox| mailbox.id));
    let mailbox_selection = |mailbox_id: Option<i64>| match inputs.virtual_mailbox {
        Some(virtual_mailbox) => Some(MailboxSelection::Virtual(virtual_mailbox)),
        None => mailbox_id
            .and_then(|mailbox_id| mailboxes.iter().find(|mailbox| mailbox.id == mailbox_id))
            .map(|mailbox| MailboxSelection::Mailbox {
                account_id: mailbox.account_id,
                mailbox_id: mailbox.id,
            }),
    };

    if inputs.virtual_mailbox.is_none() {
        let open = mailbox_selection(selected_mailbox_id)
            .and_then(|selection| open_thread_still_listed(store, inputs, &selection));
        selected_thread_id = match open {
            // An open search hit that moved (on another device, say)
            // stays open in the folder it went to.
            Some(thread) if Some(thread.account_id) == selected_account_id => {
                selected_mailbox_id = Some(thread.mailbox_id);
                Some(thread.id)
            }
            _ => None,
        };
        if selected_thread_id.is_none() {
            selected_thread_id = selected_mailbox_id
                .and_then(|mailbox_id| store.first_thread_id(mailbox_id).ok().flatten());
        }
    }

    // Selected threads that left the list (moved out of the shown
    // mailbox, or gone) drop out of the selection.
    let list_marks = (!inputs.list_selection.is_empty()).then(|| {
        let shown = (inputs.list_mode == ListMode::Mail)
            .then(|| mailbox_selection(selected_mailbox_id))
            .flatten();
        store
            .thread_marks(&inputs.list_selection, shown.as_ref())
            .map_err(error)
    });

    let (thread_view, rows, sidebar_counts) = match also {
        Some(also) => (
            Some(
                selected_thread_id
                    .and_then(|thread_id| store.thread_view(thread_id).ok().flatten()),
            ),
            Some(also.rows.read(store)),
            Some(read_sidebar_counts(store)),
        ),
        None => (None, None, None),
    };

    StoreRefresh {
        accounts,
        auto_reply_notices,
        all_mailboxes,
        mailboxes,
        selected_account_id,
        selected_mailbox_id,
        selected_thread_id,
        virtual_counts,
        account,
        identities,
        unsent_drafts,
        drafts,
        outbox_jobs,
        every_outbox_job,
        sidebar_counts,
        list_marks,
        thread_view,
        rows,
    }
}

/// The open conversation, while the list it was opened from still shows
/// it: `shown` (a mailbox or virtual mailbox) lists it, or, for a search
/// result, it still exists. The store is asked about that one
/// conversation, so one opened deep in a large folder stays open
/// whichever rows are loaded, at a cost that does not grow with the
/// folder.
fn open_thread_still_listed(
    store: &LocalStore,
    inputs: &RefreshInputs,
    shown: &MailboxSelection,
) -> Option<ThreadState> {
    let thread_id = inputs.selected_thread_id?;
    let listed = inputs.list_mode == ListMode::Search
        || store.selection_contains(shown, thread_id).unwrap_or(false);
    if !listed {
        return None;
    }
    store.thread_state(thread_id).ok().flatten()
}
