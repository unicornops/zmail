//! The message-list pane: threads, search results, drafts or the outbox.
//!
//! [`MessageListView`] is its own entity with its own focus handle and the
//! `MessageList` key context. The shell pushes what to show with
//! [`MessageListView::set_state`]; the list reports what the user picked as
//! [`MessageListEvent`]s.
//!
//! Thread rows are paged out of the local store on demand (the mailbox can
//! be large), and the loaded page is cached: rendering, including the
//! re-render a hover causes, never queries the store. The shell calls
//! [`MessageListView::reload_rows`] after a store refresh, which re-reads
//! the cached page and only re-renders when it changed.

mod context_menu;
mod header;
mod quick_actions;
mod row;
mod selection;
mod states;

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, MouseButton, MouseDownEvent, Pixels, Point, Render, Role, ScrollStrategy,
    SharedString, Subscription, UniformListScrollHandle, Window, div, prelude::*, rgb,
    uniform_list,
};
use std::sync::Arc;
use zmail_core::{
    AccountColor, DraftSummary, MailboxRole, MailboxSelection, MailboxSummary, OutboxJobSummary,
    SearchHit, ThreadCounts, ThreadFilter, ThreadSummary, VirtualMailbox,
    key_change::{
        EncryptionKeyMissing, PinnedKeyChanged, forget_saved_keys_title, forget_saved_keys_warning,
        grouped_fingerprint,
    },
    preferences::Density,
    time::HourCycle,
};
use zmail_store::LocalStore;

pub(crate) use self::row::{outbox_status, scheduled_status};
pub(crate) use self::selection::ListSelection;
use self::selection::{OpenMovePicker, row_colors};
use crate::ListMode;
use crate::a11y::{A11yFlags, AccessibleExt};
use crate::actions::{
    AddAccount, OpenSelected, SelectFirst, SelectLast, SelectNext, SelectPrevious,
};
use crate::components::{Button, ButtonSize, HitTargetExt, Menu, Modal, ModalState};
use crate::drag::DraggedThreads;
use crate::mail_actions::{MailActions, Pending, PendingWrite};
use crate::search::{SearchFilter, SearchHighlighter, SearchScopeState};
use crate::styles::{
    DensityTokens, TYPE_BODY_STRONG, TYPE_CAPTION, TextScale, TypeStyleExt, UiColors,
};
use crate::widgets::{empty_state, toolbar_button};

use self::row::{MessageRow, RowAccount, follow_up_row, row_content, row_shell, snoozed_row};

/// The key context the list sets.
pub(crate) const KEY_CONTEXT: &str = "MessageList";

/// Rows loaded beyond the visible range, so small scrolls and arrow keys
/// stay inside the cached page.
const ROW_PAGE_PADDING: usize = 50;

/// The thread list Mail mode shows: one mailbox, or a virtual mailbox
/// across accounts (the Unified Inbox, Flagged, Sent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListMailbox {
    /// Which threads to list; rows are read with
    /// `LocalStore::list_selection_threads`.
    pub(crate) selection: MailboxSelection,
    /// The mailbox's (or virtual mailbox's) name.
    pub(crate) name: String,
    /// A single mailbox's role (Inbox, Sent, …), for its empty state.
    pub(crate) role: Option<MailboxRole>,
    pub(crate) total_threads: usize,
    pub(crate) unread_threads: usize,
}

/// An account as list rows name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AccountLabel {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) color: AccountColor,
}

/// What the shell shows in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MessageListState {
    pub(crate) mode: ListMode,
    pub(crate) has_accounts: bool,
    pub(crate) mailbox: Option<ListMailbox>,
    /// Every account, to name the account each row of a cross-account
    /// list comes from (see [`MessageListState::row_account`]).
    pub(crate) accounts: Vec<AccountLabel>,
    /// The user's own addresses, shown as "me".
    pub(crate) own_addresses: Vec<String>,
    pub(crate) selected_thread_id: Option<i64>,
    pub(crate) search_results: Vec<SearchHit>,
    /// The query that produced `search_results`.
    pub(crate) search_query: String,
    /// Whether the store has more results than `search_results` holds:
    /// scrolling near the end asks for the next page.
    pub(crate) search_has_more: bool,
    /// Whether the server search fallback for the query is still running.
    pub(crate) searching_server: bool,
    /// Where the search looks, for the header's scope control.
    pub(crate) search_scope: SearchScopeState,
    /// The drafts Drafts lists.
    pub(crate) drafts: Vec<DraftSummary>,
    /// Every draft not sent yet, which the Outbox rows take their
    /// recipients and subject from.
    pub(crate) unsent_drafts: Vec<DraftSummary>,
    pub(crate) selected_draft_id: Option<i64>,
    pub(crate) outbox_jobs: Vec<OutboxJobSummary>,
    pub(crate) selected_outbox_job_id: Option<i64>,
    /// Comfortable (three-line) or compact (one-line) rows.
    pub(crate) density: Density,
    /// Privacy mode (ADR 0010): every row but the selected one hides its
    /// details ([`MessageRow::hidden`]).
    pub(crate) privacy_mode: bool,
    /// The multi-row selection (see `selection.rs`).
    pub(crate) selection: ListSelection,
    /// Every account's mailboxes, for Move to….
    pub(crate) mailboxes: Vec<MailboxSummary>,
    /// An account the list shows is syncing for the first time, so an
    /// empty list is still filling: it shows skeleton rows.
    pub(crate) first_sync: bool,
}

impl MessageListState {
    /// Whether the list shows snoozed conversations: the Snoozed view
    /// across accounts or an account's Snoozed folder. Its rows say when
    /// each comes back, and its menus offer Unsnooze.
    pub(crate) fn shows_snoozed(&self) -> bool {
        self.mode == ListMode::Mail
            && self.mailbox.as_ref().is_some_and(|mailbox| {
                mailbox.role == Some(MailboxRole::Snoozed)
                    || mailbox.selection
                        == MailboxSelection::Virtual(VirtualMailbox::Unified(MailboxRole::Snoozed))
            })
    }

    /// Whether the list is the Reminders view (#138): its rows say when
    /// each waiting reminder comes due, and its menus offer Cancel
    /// Reminder.
    pub(crate) fn shows_reminders(&self) -> bool {
        self.mode == ListMode::Mail
            && self.mailbox.as_ref().is_some_and(|mailbox| {
                mailbox.selection == MailboxSelection::Virtual(VirtualMailbox::Reminders)
            })
    }

    /// The account a thread row comes from, shown only in lists that span
    /// accounts (the Unified Inbox, Flagged, Sent).
    pub(crate) fn row_account(&self, account_id: i64) -> Option<&AccountLabel> {
        let spans_accounts = matches!(
            self.mailbox.as_ref().map(|mailbox| mailbox.selection),
            Some(MailboxSelection::Virtual(_))
        );
        self.accounts
            .iter()
            .find(|account| spans_accounts && account.id == account_id)
    }
}

impl Default for MessageListState {
    fn default() -> Self {
        Self {
            mode: ListMode::Mail,
            has_accounts: false,
            mailbox: None,
            accounts: Vec::new(),
            own_addresses: Vec::new(),
            selected_thread_id: None,
            search_results: Vec::new(),
            search_query: String::new(),
            search_has_more: false,
            searching_server: false,
            search_scope: SearchScopeState::default(),
            drafts: Vec::new(),
            unsent_drafts: Vec::new(),
            selected_draft_id: None,
            outbox_jobs: Vec::new(),
            selected_outbox_job_id: None,
            density: Density::default(),
            privacy_mode: false,
            selection: ListSelection::default(),
            mailboxes: Vec::new(),
            first_sync: false,
        }
    }
}

/// What the user did in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MessageListEvent {
    /// A thread or search result was clicked or reached with the arrows.
    OpenThread { thread_id: i64, mailbox_id: i64 },
    /// More than one thread or search result is now selected, with the
    /// cursor on `thread_id`.
    SelectThreads {
        thread_ids: Vec<i64>,
        thread_id: i64,
        mailbox_id: i64,
    },
    /// A draft was clicked or reached with the arrows.
    OpenDraft(i64),
    /// An outbox message was clicked or reached with the arrows.
    SelectOutboxJob(i64),
    /// An outbox row's Retry now was clicked.
    RetryOutboxJob(i64),
    /// An outbox row's Re-authenticate was clicked: the server refused the
    /// account's sign-in.
    ReauthenticateAccount(i64),
    /// The user trusted a recipient's new key in an outbox row's key
    /// change dialog: the job, and the fingerprint the dialog showed.
    TrustNewKey { job_id: i64, fingerprint: String },
    /// The user chose to forget the keys Zmail saved for the recipient
    /// whose keys stopped an outbox message: the job, and the address the
    /// dialog showed.
    ForgetSavedKeys { job_id: i64, recipient: String },
    /// Enter: move on to the detail pane.
    Activate,
    /// A thread, search result or draft row was clicked (after its open
    /// event). The single-pane layout shows the detail pane on it.
    RowClicked,
    /// A row's Delete quick action: the shell deletes the thread, asking
    /// first when it would go for good.
    DeleteThread(i64),
    /// A search filter chip was chosen: the shell edits the query.
    FilterSearch(SearchFilter),
    /// The search results are scrolled near their end and the store has
    /// more: the shell reads the next page.
    LoadMoreResults,
    /// Reading the rows failed.
    Error(String),
}

/// The cached page of thread rows.
#[derive(Debug, Clone)]
struct RowPage {
    selection: MailboxSelection,
    filter: ThreadFilter,
    start: usize,
    rows: Vec<ThreadSummary>,
}

impl RowPage {
    fn covers(
        &self,
        selection: &MailboxSelection,
        filter: ThreadFilter,
        range: &Range<usize>,
    ) -> bool {
        self.selection == *selection
            && self.filter == filter
            && range.start >= self.start
            && range.end <= self.start + self.rows.len()
    }
}

/// A cached page of rows as a background store refresh reads it again:
/// what it lists, and which of its rows.
#[derive(Debug, Clone, PartialEq)]
struct PageToRead {
    selection: MailboxSelection,
    filter: ThreadFilter,
    range: Range<usize>,
}

/// The rows a background store refresh reads again for the list (#625):
/// its cached pages (the one on screen and row 0, which it measures), and
/// the filtered count while a filter is on. The list as it stands when the
/// refresh starts; rows read for a list that has moved on since are not
/// used.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RowsToRead {
    pages: [Option<PageToRead>; 2],
    filtered: Option<(MailboxSelection, ThreadFilter)>,
}

impl RowsToRead {
    /// Reads the rows from `store`, on any thread.
    pub(crate) fn read(&self, store: &LocalStore) -> ReadRows {
        let pages = self.pages.clone().map(|page| {
            page.map(|page| {
                store
                    .list_filtered_threads(&page.selection, page.filter, page.range)
                    .map_err(|error| error.to_string())
            })
        });
        let filtered_total = self.filtered.map(|(selection, filter)| {
            store
                .filtered_counts(&selection, filter)
                .map(|counts| counts.total_threads)
                .map_err(|error| error.to_string())
        });
        ReadRows {
            read_for: self.clone(),
            pages,
            filtered_total,
        }
    }
}

/// What [`RowsToRead::read`] read, for [`MessageListView::stage_read_rows`].
pub(crate) struct ReadRows {
    read_for: RowsToRead,
    pages: [Option<Result<Vec<ThreadSummary>, String>>; 2],
    filtered_total: Option<Result<usize, String>>,
}

pub(crate) struct MessageListView {
    focus_handle: FocusHandle,
    store: Arc<LocalStore>,
    /// Quick actions change mail through the same service (and undo
    /// stack) as every other command.
    mail_actions: Entity<MailActions>,
    /// The conversation changes queued and not yet written: rows read
    /// from the store show as they leave them (#629).
    pending_writes: Rc<RefCell<Pending>>,
    hour_cycle: HourCycle,
    state: MessageListState,
    /// The header's filter (All, Unread, Flagged, Has attachments). It
    /// resets to All when another mailbox is shown.
    filter: ThreadFilter,
    /// How many threads the filter leaves, when it is not All.
    filtered_total: Option<usize>,
    /// The open filter menu and the subscription that closes it.
    filter_menu: Option<(Entity<Menu>, Subscription)>,
    /// Set when a press on the filter button closed the open menu, so the
    /// click that follows does not reopen it.
    swallow_filter_click: bool,
    /// How many search results the list had when it last asked for more,
    /// so it asks once per page.
    asked_for_more_at: Option<usize>,
    /// The open search date menu, like `filter_menu`.
    date_menu: Option<(Entity<Menu>, Subscription)>,
    /// Like `swallow_filter_click`, for the date chip.
    swallow_date_click: bool,
    /// The thread row under the pointer: it shows quick actions in place
    /// of its date.
    hovered_thread: Option<i64>,
    page: Option<RowPage>,
    /// The first row, apart from `page`: the list renders row 0 on every
    /// frame to measure the row height, which would otherwise evict the
    /// page on screen whenever the list is scrolled away from the top.
    first_row: Option<RowPage>,
    /// Where the selected thread was last seen, so the arrow keys do not
    /// have to search the mailbox for it.
    selected_index_hint: Option<(i64, usize)>,
    thread_scroll: UniformListScrollHandle,
    /// Where Shift-click and Shift+arrows extend the selection from.
    selection_anchor: Option<usize>,
    /// The open Move to… picker, where the context menu opened it (or
    /// `None` below the bulk bar's button), and its subscriptions.
    move_picker: Option<OpenMovePicker>,
    /// The open row context menu, where it opened, and its subscription.
    context_menu: Option<(Entity<Menu>, Point<Pixels>, Subscription)>,
    /// The outbox job whose recipient key change the dialog shows.
    key_change: Option<(i64, PinnedKeyChanged)>,
    key_change_modal: ModalState,
    /// The key change dialog's Cancel, focused when it opens (the body
    /// holds the forget button, which must not be the first control).
    key_change_cancel: FocusHandle,
    /// The outbox job whose recipient has no key to encrypt to.
    saved_keys: Option<(i64, EncryptionKeyMissing)>,
    saved_keys_modal: ModalState,
    saved_keys_cancel: FocusHandle,
    /// Rows a background store refresh read, for the next `set_state`,
    /// which takes them with the counts read with them.
    staged_rows: Option<ReadRows>,
    /// The outbox job and recipient whose saved keys the user chose to
    /// forget, while the warning that the message may then go unencrypted
    /// waits for an answer (#649).
    forget_keys: Option<(i64, String)>,
    forget_keys_modal: ModalState,
    /// The warning's Cancel, focused when it opens.
    forget_keys_cancel: FocusHandle,
    /// Test instrumentation: renders and store queries for rows.
    #[cfg(test)]
    pub(crate) counters: crate::pane::RenderCounters,
}

impl EventEmitter<MessageListEvent> for MessageListView {}

impl Focusable for MessageListView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl MessageListView {
    pub(crate) fn new(
        store: Arc<LocalStore>,
        mail_actions: Entity<MailActions>,
        hour_cycle: HourCycle,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            store,
            pending_writes: mail_actions.read(cx).pending_handle(),
            mail_actions,
            hour_cycle,
            state: MessageListState::default(),
            filter: ThreadFilter::All,
            filtered_total: None,
            filter_menu: None,
            swallow_filter_click: false,
            asked_for_more_at: None,
            date_menu: None,
            swallow_date_click: false,
            hovered_thread: None,
            page: None,
            first_row: None,
            selected_index_hint: None,
            thread_scroll: UniformListScrollHandle::new(),
            selection_anchor: None,
            move_picker: None,
            key_change: None,
            key_change_modal: ModalState::new(cx),
            key_change_cancel: cx.focus_handle(),
            saved_keys: None,
            saved_keys_modal: ModalState::new(cx),
            saved_keys_cancel: cx.focus_handle(),
            forget_keys: None,
            forget_keys_modal: ModalState::new(cx),
            forget_keys_cancel: cx.focus_handle(),
            context_menu: None,
            staged_rows: None,
            #[cfg(test)]
            counters: Default::default(),
        }
    }

    /// The thread rows' scroll handle (the performance runs scroll it).
    #[cfg(test)]
    pub(crate) fn thread_scroll(&self) -> &UniformListScrollHandle {
        &self.thread_scroll
    }

    /// What the list shows now.
    #[cfg(test)]
    pub(crate) fn state(&self) -> &MessageListState {
        &self.state
    }

    /// The ids of the cached page's rows, from its first.
    #[cfg(test)]
    pub(crate) fn cached_page(&self) -> (usize, Vec<i64>) {
        self.page.as_ref().map_or((0, Vec::new()), |page| {
            (page.start, page.rows.iter().map(|row| row.id).collect())
        })
    }

    /// The cached page's row for `thread_id`, as the list draws it.
    #[cfg(test)]
    pub(crate) fn cached_row(&self, thread_id: i64) -> Option<&ThreadSummary> {
        self.page
            .as_ref()
            .and_then(|page| page.rows.iter().find(|row| row.id == thread_id))
    }

    /// What a background store refresh should read again for the list.
    pub(crate) fn rows_to_read(&self) -> RowsToRead {
        let page = |page: &Option<RowPage>| {
            page.as_ref().map(|page| PageToRead {
                selection: page.selection,
                filter: page.filter,
                range: page.start..page.start + page.rows.len().max(1),
            })
        };
        RowsToRead {
            pages: [page(&self.page), page(&self.first_row)],
            filtered: self
                .state
                .mailbox
                .as_ref()
                .filter(|_| self.filter != ThreadFilter::All)
                .map(|mailbox| (mailbox.selection, self.filter)),
        }
    }

    /// Keeps the rows a background store refresh read for the next
    /// [`Self::set_state`], which the shell calls next with the counts read
    /// with them. They replace the cached rows then, so the list does not
    /// read them again on the UI thread, unless the list has moved on.
    pub(crate) fn stage_read_rows(&mut self, rows: ReadRows) {
        self.staged_rows = Some(rows);
    }

    /// Replaces the cached rows and the filtered count with `read`. Returns
    /// whether anything shown changed.
    fn take_read_rows(&mut self, read: ReadRows, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        let [page, first_row] = read.pages;
        for (slot, spec, rows) in [
            (&mut self.page, &read.read_for.pages[0], page),
            (&mut self.first_row, &read.read_for.pages[1], first_row),
        ] {
            let (Some(spec), Some(rows)) = (spec, rows) else {
                continue;
            };
            match rows {
                Ok(mut rows) => {
                    self.pending_writes.borrow().patch_rows(
                        &spec.selection,
                        spec.filter,
                        &mut rows,
                        &self.state.mailboxes,
                    );
                    changed |= slot.as_ref().is_none_or(|page| page.rows != rows);
                    *slot = Some(RowPage {
                        selection: spec.selection,
                        filter: spec.filter,
                        start: spec.range.start,
                        rows,
                    });
                }
                Err(error) => {
                    *slot = None;
                    cx.emit(MessageListEvent::Error(error));
                }
            }
        }
        if let Some(total) = read.filtered_total {
            let total = total
                .map_err(|error| cx.emit(MessageListEvent::Error(error)))
                .ok();
            changed |= total != self.filtered_total;
            self.filtered_total = total;
        }
        changed
    }

    /// Replaces what the list shows; re-renders only when it changed.
    pub(crate) fn set_state(&mut self, state: MessageListState, cx: &mut Context<Self>) {
        // Rows a background refresh read, if they are still the rows the
        // list caches.
        let read_rows = self
            .staged_rows
            .take()
            .filter(|read| read.read_for == self.rows_to_read());
        if self.state == state {
            if let Some(read) = read_rows
                && self.take_read_rows(read, cx)
            {
                cx.notify();
            }
            return;
        }
        let mailbox_changed = self.state.mailbox.as_ref().map(|mailbox| mailbox.selection)
            != state.mailbox.as_ref().map(|mailbox| mailbox.selection);
        let counts_changed = self.state.mailbox != state.mailbox;
        // Opening a search result from another account moves the shell to
        // that account's mailbox, but the list still shows the same
        // results: its menus and scroll position stay.
        let rows_changed = mailbox_changed
            && !(self.state.mode == ListMode::Search && state.mode == ListMode::Search);
        // The shell cleared the selection (Escape, or a change took the
        // rows away): Shift extends from the selected row again.
        if self.state.selection.is_multiple() && !state.selection.is_multiple() {
            self.selection_anchor = None;
        }
        // Another search's results start at the top; the next page of the
        // same search keeps the scroll position.
        let new_search = state.mode == ListMode::Search
            && (self.state.mode != ListMode::Search
                || self.state.search_query != state.search_query);
        if new_search {
            self.asked_for_more_at = None;
            self.thread_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        if state.mode != ListMode::Search {
            self.date_menu = None;
        }
        self.state = state;
        if mailbox_changed {
            self.filter = ThreadFilter::All;
            self.filter_menu = None;
        }
        match read_rows {
            // Read with these counts: the cached rows are current.
            Some(read) if !mailbox_changed => {
                self.take_read_rows(read, cx);
            }
            _ if mailbox_changed || counts_changed => {
                self.page = None;
                self.first_row = None;
                self.count_filtered(cx);
            }
            _ => {}
        }
        if rows_changed {
            self.selected_index_hint = None;
            self.selection_anchor = None;
            self.move_picker = None;
            self.context_menu = None;
            self.thread_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// Re-reads the cached page of thread rows after a store refresh and
    /// re-renders only if a row changed.
    pub(crate) fn reload_rows(&mut self, cx: &mut Context<Self>) {
        // A change can move a thread in or out of the filter without
        // changing the mailbox's counts.
        if self.filter != ThreadFilter::All {
            let before = self.filtered_total;
            self.count_filtered(cx);
            if self.filtered_total != before {
                cx.notify();
            }
        }
        let mut changed = false;
        for page in [self.page.as_mut(), self.first_row.as_mut()]
            .into_iter()
            .flatten()
        {
            let range = page.start..page.start + page.rows.len().max(1);
            match read_rows(
                &self.store,
                &self.pending_writes.borrow(),
                &self.state.mailboxes,
                &page.selection,
                page.filter,
                range,
            ) {
                Ok(rows) if rows != page.rows => {
                    page.rows = rows;
                    changed = true;
                }
                Ok(_) => {}
                Err(error) => {
                    cx.emit(MessageListEvent::Error(error.to_string()));
                    return;
                }
            }
        }
        if changed {
            cx.notify();
        }
    }

    /// Rows in `range` of the selected mailbox, from the cached page when
    /// it covers them.
    fn thread_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<ThreadSummary> {
        let Some(selection) = self.state.mailbox.as_ref().map(|mailbox| mailbox.selection) else {
            return Vec::new();
        };
        let covers = |page: &Option<RowPage>| {
            page.as_ref()
                .is_some_and(|page| page.covers(&selection, self.filter, &range))
        };
        if covers(&self.first_row) && !covers(&self.page) {
            return self
                .first_row
                .as_ref()
                .map(|page| page.rows.clone())
                .unwrap_or_default();
        }
        if !covers(&self.page) {
            // Measuring row 0 away from the top reads just that row.
            let measuring = range == (0..1) && self.page.is_some();
            let (start, end) = if measuring {
                (0, 1)
            } else {
                let total = self.thread_count();
                (
                    range.start.saturating_sub(ROW_PAGE_PADDING),
                    (range.end + ROW_PAGE_PADDING).min(total.max(range.end)),
                )
            };
            #[cfg(test)]
            {
                self.counters.queries += 1;
            }
            match read_rows(
                &self.store,
                &self.pending_writes.borrow(),
                &self.state.mailboxes,
                &selection,
                self.filter,
                start..end,
            ) {
                Ok(rows) => {
                    let page = RowPage {
                        selection,
                        filter: self.filter,
                        start,
                        rows,
                    };
                    if measuring {
                        let rows = page.rows.clone();
                        self.first_row = Some(page);
                        return rows;
                    }
                    self.page = Some(page);
                }
                Err(error) => {
                    // Rendering never clears an error; only the user
                    // dismisses it.
                    cx.emit(MessageListEvent::Error(error.to_string()));
                    return Vec::new();
                }
            }
        }
        let Some(page) = self.page.as_ref() else {
            return Vec::new();
        };
        let from = range.start.saturating_sub(page.start).min(page.rows.len());
        let to = range.end.saturating_sub(page.start).min(page.rows.len());
        page.rows[from..to].to_vec()
    }

    /// The row at `index` of the list shown, as the changes still queued
    /// leave it.
    pub(crate) fn row_at(&mut self, index: usize, cx: &mut Context<Self>) -> Option<ThreadSummary> {
        self.thread_rows(index..index + 1, cx).into_iter().next()
    }

    /// Shows queued change `write` in the cached rows at once (#629): a
    /// row it changes shows as it leaves it, or goes when it takes it out
    /// of the list, and the filtered count moves with it. `mailbox` is the
    /// list's mailbox with the counts the change leaves it: the rows
    /// cached are those of these counts, so the next [`Self::set_state`]
    /// keeps them rather than reading the page again. Reads nothing.
    pub(crate) fn show_queued_write(
        &mut self,
        write: &PendingWrite,
        mailbox: Option<ListMailbox>,
        cx: &mut Context<Self>,
    ) {
        if self.state.mode == ListMode::Mail
            && let (Some(shown), Some(mailbox)) = (self.state.mailbox.as_mut(), mailbox)
            && shown.selection == mailbox.selection
        {
            *shown = mailbox;
        }
        let mut changed = false;
        let mut removed = false;
        {
            let pending = self.pending_writes.borrow();
            for page in [self.page.as_mut(), self.first_row.as_mut()]
                .into_iter()
                .flatten()
            {
                let before = page.rows.len();
                changed |= pending.patch_rows(
                    &page.selection,
                    page.filter,
                    &mut page.rows,
                    &self.state.mailboxes,
                );
                removed |= page.rows.len() != before;
            }
        }
        if removed {
            self.selected_index_hint = None;
        }
        if let (Some(total), Some(mailbox)) = (self.filtered_total, self.state.mailbox.as_ref()) {
            let mut counts = ThreadCounts {
                total_threads: total,
                unread_threads: 0,
            };
            write.patch_counts(
                &mailbox.selection,
                self.filter,
                &mut counts,
                &self.state.mailboxes,
            );
            changed |= counts.total_threads != total;
            self.filtered_total = Some(counts.total_threads);
        }
        if changed {
            cx.notify();
        }
    }

    /// Row geometry for the chosen density and text size.
    fn density_tokens(&self, cx: &App) -> DensityTokens {
        DensityTokens::for_density(self.state.density).scaled(TextScale::get(cx).0)
    }

    // -----------------------------------------------------------------------
    // Keyboard selection
    // -----------------------------------------------------------------------

    fn row_count(&self) -> usize {
        match self.state.mode {
            ListMode::Mail => self.thread_count(),
            ListMode::Search => self.state.search_results.len(),
            ListMode::Drafts => self.state.drafts.len(),
            ListMode::Outbox => self.state.outbox_jobs.len(),
        }
    }

    fn current_index(&mut self, cx: &mut Context<Self>) -> Option<usize> {
        match self.state.mode {
            ListMode::Mail => {
                let selected = self.state.selected_thread_id?;
                if let Some((id, index)) = self.selected_index_hint
                    && id == selected
                {
                    return Some(index);
                }
                if let Some(page) = self.page.as_ref()
                    && let Some(position) = page.rows.iter().position(|row| row.id == selected)
                {
                    return Some(page.start + position);
                }
                // Not in the cached page: look through the start of the
                // mailbox, which is where the selection usually is.
                let count = self.row_count().min(1000);
                self.thread_rows(0..count, cx)
                    .iter()
                    .position(|row| row.id == selected)
            }
            ListMode::Search => {
                let selected = self.state.selected_thread_id?;
                self.state
                    .search_results
                    .iter()
                    .position(|hit| hit.thread_id == selected)
            }
            ListMode::Drafts => {
                let selected = self.state.selected_draft_id?;
                self.state
                    .drafts
                    .iter()
                    .position(|draft| draft.id == selected)
            }
            ListMode::Outbox => {
                let selected = self.state.selected_outbox_job_id?;
                self.state
                    .outbox_jobs
                    .iter()
                    .position(|job| job.id == selected)
            }
        }
    }

    /// The selected thread's row in the mailbox, so the shell can select
    /// the row that takes its place when it leaves the list.
    pub(crate) fn selected_row_index(&mut self, cx: &mut Context<Self>) -> Option<usize> {
        if self.state.mode != ListMode::Mail {
            return None;
        }
        if self.state.selection.is_multiple() {
            return self
                .first_selected_index()
                .or_else(|| self.current_index(cx));
        }
        self.current_index(cx)
    }

    fn select_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.row_count() {
            return;
        }
        // Moving without Shift leaves a single selected row.
        self.state.selection.thread_ids.clear();
        self.selection_anchor = Some(index);
        match self.state.mode {
            ListMode::Mail => {
                let Some(thread) = self.thread_rows(index..index + 1, cx).into_iter().next() else {
                    return;
                };
                self.selected_index_hint = Some((thread.id, index));
                self.thread_scroll
                    .scroll_to_item(index, ScrollStrategy::Nearest);
                self.state.selected_thread_id = Some(thread.id);
                cx.emit(MessageListEvent::OpenThread {
                    thread_id: thread.id,
                    mailbox_id: thread.mailbox_id,
                });
            }
            ListMode::Search => {
                let Some(hit) = self.state.search_results.get(index) else {
                    return;
                };
                let (thread_id, mailbox_id) = (hit.thread_id, hit.mailbox_id);
                self.thread_scroll
                    .scroll_to_item(index, ScrollStrategy::Nearest);
                self.state.selected_thread_id = Some(thread_id);
                cx.emit(MessageListEvent::OpenThread {
                    thread_id,
                    mailbox_id,
                });
            }
            ListMode::Drafts => {
                let Some(draft_id) = self.state.drafts.get(index).map(|draft| draft.id) else {
                    return;
                };
                self.state.selected_draft_id = Some(draft_id);
                cx.emit(MessageListEvent::OpenDraft(draft_id));
            }
            ListMode::Outbox => {
                let Some(job_id) = self.state.outbox_jobs.get(index).map(|job| job.id) else {
                    return;
                };
                self.state.selected_outbox_job_id = Some(job_id);
                cx.emit(MessageListEvent::SelectOutboxJob(job_id));
            }
        }
        cx.notify();
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.select_adjacent(true, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.select_adjacent(false, cx);
    }

    /// Selects and opens the next (or previous) row, as Down and Up do.
    /// The workspace calls it for the Gmail keymap's j and k in the
    /// reader, which move through the list behind the conversation.
    pub(crate) fn select_adjacent(&mut self, forward: bool, cx: &mut Context<Self>) {
        let current = self.current_index(cx);
        let index = match (current, forward) {
            (Some(index), true) => index + 1,
            (Some(index), false) => index.saturating_sub(1),
            (None, _) => 0,
        };
        self.select_index(index, cx);
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.select_index(0, cx);
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(last) = self.row_count().checked_sub(1) {
            self.select_index(last, cx);
        }
    }

    fn open_selected(&mut self, _: &OpenSelected, window: &mut Window, cx: &mut Context<Self>) {
        // On a button in a row (Retry now), Enter presses the button.
        if !self.focus_handle.is_focused(window) {
            cx.propagate();
            return;
        }
        cx.emit(MessageListEvent::Activate);
    }
}

// ---------------------------------------------------------------------------
// Render
// ---------------------------------------------------------------------------

impl Render for MessageListView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.counters.renders += 1;
        }
        let colors = *cx.global::<UiColors>();
        let focused = self.focus_handle.contains_focused(window, cx);
        div()
            .id("message-list")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .accessible(Role::Pane, "Message list")
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::open_selected))
            .on_action(cx.listener(Self::extend_selection_down))
            .on_action(cx.listener(Self::extend_selection_up))
            .on_action(cx.listener(Self::select_all))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(colors.surface))
            .border_r_1()
            .border_color(rgb(colors.border))
            .child(self.render_header(focused, &colors, cx))
            .children(self.render_bulk_bar(&colors, cx))
            .children(self.render_row_overlays())
            .child(match self.state.mode {
                ListMode::Mail => self.render_threads(&colors, cx),
                ListMode::Search => self.render_search_results(&colors, cx),
                ListMode::Drafts => self.render_drafts(&colors, focused, cx),
                ListMode::Outbox => self.render_outbox(&colors, focused, cx),
            })
            .children(self.render_key_change_dialog(cx))
            .children(self.render_saved_keys_dialog(cx))
            .children(self.render_forget_keys_dialog(cx))
    }
}

impl MessageListView {
    fn render_threads(&mut self, colors: &UiColors, cx: &mut Context<Self>) -> AnyElement {
        let colors = *colors;
        let thread_count = self.thread_count();
        if !self.state.has_accounts {
            let focus_handle = self.focus_handle.clone();
            return empty_state(
                "No accounts yet",
                "Use Add Account to configure IMAP or JMAP directly in the app.",
                "user-plus",
                Some(
                    toolbar_button(
                        "Set Up Account",
                        Some("plus"),
                        colors.button_background,
                        colors.border,
                        colors.foreground,
                        move |_, window, cx| focus_handle.dispatch_action(&AddAccount, window, cx),
                    )
                    .into_any_element(),
                ),
                &colors,
            );
        }
        if thread_count == 0 && self.filter != ThreadFilter::All {
            return self.render_filtered_empty(&colors, cx);
        }
        if thread_count == 0 && self.state.first_sync {
            return self.render_skeleton(cx);
        }
        if thread_count == 0 {
            return self.render_empty_mailbox(&colors);
        }

        let (title, _) = self.header_text();
        div()
            .id("thread-list")
            .accessible(Role::ListBox, title)
            .a11y_flags(A11yFlags {
                multiselectable: true,
                ..A11yFlags::default()
            })
            .flex_1()
            .overflow_hidden()
            .child(
                uniform_list(
                    "threads",
                    thread_count,
                    cx.processor(move |this, range: Range<usize>, window, cx| {
                        let focused = this.focus_handle.contains_focused(window, cx);
                        this.render_thread_rows(range, &colors, focused, cx)
                    }),
                )
                .track_scroll(&self.thread_scroll)
                .h_full(),
            )
            .into_any_element()
    }

    fn render_thread_rows(
        &mut self,
        range: Range<usize>,
        colors: &UiColors,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Stateful<gpui::Div>> {
        let start = range.start;
        let count = self.thread_count();
        let threads = self.thread_rows(range, cx);
        let now = zmail_core::time::now();
        // In the Snoozed view each row says when it comes back.
        let wake_times = self.state.shows_snoozed().then(|| {
            let ids = threads.iter().map(|thread| thread.id).collect::<Vec<_>>();
            self.store.snooze_wake_times(&ids).unwrap_or_default()
        });
        // A conversation whose follow-up reminder came due says so; in the
        // Reminders view a waiting one says when it comes due.
        let follow_ups = {
            let ids = threads.iter().map(|thread| thread.id).collect::<Vec<_>>();
            self.store.follow_up_states(&ids).unwrap_or_default()
        };
        let in_reminders = self.state.shows_reminders();
        let density = self.density_tokens(cx);
        let own_addresses = self
            .state
            .own_addresses
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();

        threads
            .into_iter()
            .enumerate()
            .map(|(offset, thread)| {
                let index = start + offset;
                let thread_id = thread.id;
                let row_id = thread_row_id(thread_id);
                let is_selected = self.is_thread_selected(thread_id);
                let dragged = self.dragged_threads(thread.id, thread.account_id, thread.mailbox_id);
                let mut row = MessageRow::thread(
                    row_id.clone(),
                    &thread,
                    &own_addresses,
                    &now,
                    self.hour_cycle,
                );
                row.account = self
                    .state
                    .row_account(thread.account_id)
                    .map(|account| RowAccount {
                        id: account.id,
                        name: account.name.clone(),
                        color: account.color,
                    });
                if let Some(wake) = wake_times.as_ref() {
                    snoozed_row(&mut row, wake.get(&thread_id), &now, self.hour_cycle);
                }
                follow_up_row(
                    &mut row,
                    follow_ups.get(&thread_id),
                    in_reminders,
                    &now,
                    self.hour_cycle,
                );
                let row = self.hide_unless_selected(row, thread_id);

                // The hovered row shows quick actions for that row; the
                // selection hooks act on the selection.
                let quick_actions = (self.hovered_thread == Some(thread_id))
                    .then(|| self.quick_actions(thread_id, &row, cx));

                let cursor = focused && self.state.selected_thread_id == Some(thread_id);
                row_shell(row_id, is_selected, focused, density, colors)
                    .hit_target(move || format!("thread-row-{index}"))
                    .map(|this| row.accessible(this, is_selected, cursor, index, count))
                    .on_hover(cx.listener(move |this, hovered, _, cx| {
                        this.set_hovered_thread(thread_id, *hovered, cx);
                    }))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.click_thread_row(index, event.modifiers(), cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.open_context_menu(index, event.position, window, cx);
                        }),
                    )
                    .on_drag(dragged, |dragged: &DraggedThreads, _, _, cx| {
                        cx.new(|_| dragged.clone())
                    })
                    .child(row_content(
                        row,
                        quick_actions,
                        density,
                        &row_colors(is_selected, focused, colors),
                    ))
            })
            .collect()
    }

    fn render_search_results(&self, colors: &UiColors, cx: &mut Context<Self>) -> AnyElement {
        if self.state.search_results.is_empty() {
            return self.render_no_results(colors);
        }
        let colors = *colors;
        // Rows are paged like a mailbox's: the list draws only what is in
        // view, and asks for the next page as the end comes near.
        div()
            .id("search-results-list")
            .accessible(Role::ListBox, "Search results")
            .a11y_flags(A11yFlags {
                multiselectable: true,
                ..A11yFlags::default()
            })
            .flex_1()
            .overflow_hidden()
            .child(
                uniform_list(
                    "search-results",
                    self.state.search_results.len(),
                    cx.processor(move |this, range: Range<usize>, window, cx| {
                        let focused = this.focus_handle.contains_focused(window, cx);
                        this.render_search_rows(range, &colors, focused, cx)
                    }),
                )
                .track_scroll(&self.thread_scroll)
                .h_full(),
            )
            .into_any_element()
    }

    fn render_search_rows(
        &mut self,
        range: Range<usize>,
        colors: &UiColors,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Stateful<gpui::Div>> {
        let loaded = self.state.search_results.len();
        if self.state.search_has_more
            && range.end + ROW_PAGE_PADDING >= loaded
            && self.asked_for_more_at != Some(loaded)
        {
            self.asked_for_more_at = Some(loaded);
            cx.emit(MessageListEvent::LoadMoreResults);
        }
        let now = zmail_core::time::now();
        let density = self.density_tokens(cx);
        let highlighter = SearchHighlighter::new(&self.state.search_query);
        // Results from several accounts name their account, as rows of
        // the Unified Inbox do.
        let first_account = self.state.search_results.first().map(|hit| hit.account_id);
        let spans_accounts = self
            .state
            .search_results
            .iter()
            .any(|hit| Some(hit.account_id) != first_account);
        let start = range.start;
        let end = range.end.min(loaded);
        self.state.search_results[start.min(end)..end]
            .iter()
            .enumerate()
            .map(|(offset, hit)| {
                let index = start + offset;
                let thread_id = hit.thread_id;
                let row_id = search_row_id(thread_id);
                let is_selected = self.is_thread_selected(thread_id);
                let mut row = MessageRow::search_hit(
                    row_id.clone(),
                    hit,
                    &highlighter,
                    &now,
                    self.hour_cycle,
                );
                if spans_accounts {
                    row.account = self
                        .state
                        .accounts
                        .iter()
                        .find(|account| account.id == hit.account_id)
                        .map(|account| RowAccount {
                            id: account.id,
                            name: account.name.clone(),
                            color: account.color,
                        });
                }
                let row = self.hide_unless_selected(row, thread_id);
                let quick_actions = (self.hovered_thread == Some(thread_id))
                    .then(|| self.quick_actions(thread_id, &row, cx));
                // A hit says where it is, so it can be dragged to one of
                // its account's folders.
                let dragged = self.dragged_threads(thread_id, hit.account_id, hit.mailbox_id);

                let cursor = focused && self.state.selected_thread_id == Some(thread_id);
                row_shell(row_id, is_selected, focused, density, colors)
                    .debug_selector(move || format!("search-row-{thread_id}"))
                    .map(|this| row.accessible(this, is_selected, cursor, index, loaded))
                    .on_hover(cx.listener(move |this, hovered, _, cx| {
                        this.set_hovered_thread(thread_id, *hovered, cx);
                    }))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.click_thread_row(index, event.modifiers(), cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.open_context_menu(index, event.position, window, cx);
                        }),
                    )
                    .on_drag(dragged, |dragged: &DraggedThreads, _, _, cx| {
                        cx.new(|_| dragged.clone())
                    })
                    .child(row_content(
                        row,
                        quick_actions,
                        density,
                        &row_colors(is_selected, focused, colors),
                    ))
            })
            .collect()
    }

    fn render_drafts(
        &self,
        colors: &UiColors,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.state.drafts.is_empty() {
            return self.render_no_drafts(colors);
        }
        let now = zmail_core::time::now();
        let density = self.density_tokens(cx);
        let count = self.state.drafts.len();
        div()
            .id("drafts-list")
            .accessible(Role::ListBox, "Drafts")
            .flex_1()
            .overflow_y_scroll()
            .children(self.state.drafts.iter().enumerate().map(|(index, draft)| {
                let draft_id = draft.id;
                let row_id = draft_row_id(draft_id);
                let is_selected = Some(draft_id) == self.state.selected_draft_id;
                let row = MessageRow::draft(row_id.clone(), draft, &now, self.hour_cycle)
                    .hidden_when(self.state.privacy_mode && !is_selected);

                row_shell(row_id, is_selected, focused, density, colors)
                    .debug_selector(move || format!("draft-row-{draft_id}"))
                    .map(|this| {
                        row.accessible(this, is_selected, focused && is_selected, index, count)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.selected_draft_id = Some(draft_id);
                        cx.emit(MessageListEvent::OpenDraft(draft_id));
                        cx.emit(MessageListEvent::RowClicked);
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.open_draft_context_menu(index, event.position, window, cx);
                        }),
                    )
                    .child(row_content(
                        row,
                        None,
                        density,
                        &row_colors(is_selected, focused, colors),
                    ))
            }))
            .into_any_element()
    }

    fn render_outbox(
        &self,
        colors: &UiColors,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.state.outbox_jobs.is_empty() {
            return self.render_empty_outbox(colors);
        }
        let now = zmail_core::time::now();
        let density = self.density_tokens(cx);
        let count = self.state.outbox_jobs.len();
        div()
            .id("outbox-list")
            .accessible(Role::ListBox, "Outbox")
            .flex_1()
            .overflow_y_scroll()
            .children(
                self.state
                    .outbox_jobs
                    .iter()
                    .enumerate()
                    .map(|(index, job)| {
                        let job_id = job.id;
                        let row_id = outbox_row_id(job_id);
                        let is_selected = Some(job_id) == self.state.selected_outbox_job_id;
                        let draft = self
                            .state
                            .unsent_drafts
                            .iter()
                            .find(|draft| draft.id == job.draft_id);
                        let row = MessageRow::outbox_job(
                            row_id.clone(),
                            job,
                            draft,
                            &now,
                            self.hour_cycle,
                        )
                        .hidden_when(self.state.privacy_mode && !is_selected);
                        // A message waiting for a retry, or one that gave up,
                        // offers Retry now where the date goes; one refused
                        // for the account's sign-in offers Re-authenticate.
                        let status = outbox_status(job, &now, self.hour_cycle);
                        let retry = if status.needs_reauth {
                            Some(self.reauthenticate_button(job.account_id, &row_id, cx))
                        } else if let Some(change) = status.key_change {
                            Some(self.trust_key_button(job_id, change, &row_id, cx))
                        } else if let Some(missing) = status.saved_keys {
                            Some(self.saved_keys_button(job_id, missing, &row_id, cx))
                        } else {
                            status
                                .can_retry
                                .then(|| self.retry_now_button(job_id, &row_id, cx))
                        };

                        row_shell(row_id, is_selected, focused, density, colors)
                            .map(|this| {
                                row.accessible(
                                    this,
                                    is_selected,
                                    focused && is_selected,
                                    index,
                                    count,
                                )
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.state.selected_outbox_job_id = Some(job_id);
                                cx.emit(MessageListEvent::SelectOutboxJob(job_id));
                                cx.notify();
                            }))
                            .child(row_content(
                                row,
                                retry,
                                density,
                                &row_colors(is_selected, focused, colors),
                            ))
                    }),
            )
            .into_any_element()
    }

    /// The "Retry now" button on an outbox row.
    fn retry_now_button(
        &self,
        job_id: i64,
        row_id: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("{row_id}-retry");
        div()
            .debug_selector({
                let id = id.clone();
                move || id
            })
            .child(
                Button::new(SharedString::from(id), "Retry now")
                    .size(ButtonSize::Small)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        // Not the row's click as well.
                        cx.stop_propagation();
                        cx.emit(MessageListEvent::RetryOutboxJob(job_id));
                    })),
            )
            .into_any_element()
    }

    /// The "Re-authenticate" button on an outbox row whose sending was
    /// refused for the account's sign-in.
    fn reauthenticate_button(
        &self,
        account_id: i64,
        row_id: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("{row_id}-reauth");
        div()
            .debug_selector({
                let id = id.clone();
                move || id
            })
            .child(
                Button::new(SharedString::from(id), "Re-authenticate")
                    .size(ButtonSize::Small)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        // Not the row's click as well.
                        cx.stop_propagation();
                        cx.emit(MessageListEvent::ReauthenticateAccount(account_id));
                    })),
            )
            .into_any_element()
    }
}

impl MessageListView {
    /// The "Trust New Key…" button on an outbox row whose sending stopped
    /// because a recipient's key no longer matches their contact card.
    fn trust_key_button(
        &self,
        job_id: i64,
        change: PinnedKeyChanged,
        row_id: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("{row_id}-trust-key");
        div()
            .debug_selector({
                let id = id.clone();
                move || id
            })
            .child(
                Button::new(SharedString::from(id), "Trust New Key\u{2026}")
                    .size(ButtonSize::Small)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // Not the row's click as well.
                        cx.stop_propagation();
                        this.open_key_change(job_id, change.clone(), window, cx);
                    })),
            )
            .into_any_element()
    }

    /// Opens the dialog that shows a recipient's pinned and new keys.
    pub(crate) fn open_key_change(
        &mut self,
        job_id: i64,
        change: PinnedKeyChanged,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.key_change = Some((job_id, change));
        let cancel = self.key_change_cancel.clone();
        self.key_change_modal.open_focusing(&cancel, window, cx);
        cx.notify();
    }

    /// Whether the key change dialog's Cancel has the focus.
    #[cfg(test)]
    pub(crate) fn key_change_cancel_focused(&self, window: &Window) -> bool {
        self.key_change_cancel.is_focused(window)
    }

    fn close_key_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.key_change = None;
        self.key_change_modal.close(window, cx);
        cx.notify();
    }

    /// The dialog's "Trust the new key for …": the shell records the trust
    /// for exactly this recipient and key, and sends again.
    fn trust_new_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((job_id, change)) = self.key_change.clone() else {
            return;
        };
        self.close_key_change(window, cx);
        if let Some(fingerprint) = change.new_fingerprint() {
            cx.emit(MessageListEvent::TrustNewKey {
                job_id,
                fingerprint: fingerprint.to_owned(),
            });
        }
    }

    /// The dialog's "Forget saved keys and send": first a warning that the
    /// message may then go unencrypted (#649), which forgets and sends
    /// only when the user goes on.
    fn forget_saved_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let recipient = self
            .key_change
            .as_ref()
            .filter(|_| self.key_change_modal.is_open())
            .map(|(job_id, change)| (*job_id, change.recipient.clone()))
            .or_else(|| {
                self.saved_keys
                    .as_ref()
                    .filter(|_| self.saved_keys_modal.is_open())
                    .map(|(job_id, missing)| (*job_id, missing.recipient.clone()))
            });
        self.close_key_change(window, cx);
        self.close_saved_keys(window, cx);
        if let Some(recipient) = recipient {
            self.forget_keys = Some(recipient);
            let cancel = self.forget_keys_cancel.clone();
            self.forget_keys_modal.open_focusing(&cancel, window, cx);
            cx.notify();
        }
    }

    /// Whether the forget warning's Cancel has the focus.
    #[cfg(test)]
    pub(crate) fn forget_keys_cancel_focused(&self, window: &Window) -> bool {
        self.forget_keys_cancel.is_focused(window)
    }

    fn close_forget_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.forget_keys = None;
        self.forget_keys_modal.close(window, cx);
        cx.notify();
    }

    /// The warning's "Forget and Send": the shell forgets what Zmail saved
    /// for this recipient, and sends again.
    fn confirm_forget_saved_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((job_id, recipient)) = self
            .forget_keys
            .clone()
            .filter(|_| self.forget_keys_modal.is_open())
        else {
            return;
        };
        self.close_forget_keys(window, cx);
        cx.emit(MessageListEvent::ForgetSavedKeys { job_id, recipient });
    }

    fn render_forget_keys_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (_, recipient) = self
            .forget_keys
            .as_ref()
            .filter(|_| self.forget_keys_modal.is_open())?;
        Some(
            Modal::new("forget-keys-dialog", self.forget_keys_modal.focus_handle())
                .title(forget_saved_keys_title(recipient))
                .description(forget_saved_keys_warning(recipient))
                .footer(
                    div().debug_selector(|| "forget-keys-cancel".into()).child(
                        Button::new("forget-keys-cancel", "Cancel")
                            .track_focus(&self.forget_keys_cancel)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_forget_keys(window, cx)
                            })),
                    ),
                )
                .footer(
                    div().debug_selector(|| "forget-keys-send".into()).child(
                        Button::new("forget-keys-send", "Forget and Send")
                            .danger()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_forget_saved_keys(window, cx)
                            })),
                    ),
                )
                .on_dismiss(cx.listener(|this, _, window, cx| this.close_forget_keys(window, cx)))
                .into_any_element(),
        )
    }

    /// The dialogs' "Forget saved keys and send", in the body under the
    /// fingerprints: a way out the dialog's text explains, less prominent
    /// than its main choice.
    fn forget_saved_keys_button(&self, id: &'static str, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .debug_selector(move || id.into())
            .child(
                Button::new(id, "Forget saved keys and send\u{2026}")
                    .size(ButtonSize::Small)
                    .danger()
                    .on_click(
                        cx.listener(|this, _, window, cx| this.forget_saved_keys(window, cx)),
                    ),
            )
            .into_any_element()
    }

    /// The "Forget Saved Keys…" button on an outbox row whose recipient
    /// Zmail remembers as encrypt-required, with no key to encrypt to.
    fn saved_keys_button(
        &self,
        job_id: i64,
        missing: EncryptionKeyMissing,
        row_id: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("{row_id}-saved-keys");
        div()
            .debug_selector({
                let id = id.clone();
                move || id
            })
            .child(
                Button::new(SharedString::from(id), "Forget Saved Keys\u{2026}")
                    .size(ButtonSize::Small)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // Not the row's click as well.
                        cx.stop_propagation();
                        this.saved_keys = Some((job_id, missing.clone()));
                        let cancel = this.saved_keys_cancel.clone();
                        this.saved_keys_modal.open_focusing(&cancel, window, cx);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn close_saved_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.saved_keys = None;
        self.saved_keys_modal.close(window, cx);
        cx.notify();
    }

    /// The saved keys dialog's "Send again": after the contact is fixed in
    /// the Proton Mail web app.
    fn send_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((job_id, _)) = self.saved_keys.clone() else {
            return;
        };
        self.close_saved_keys(window, cx);
        cx.emit(MessageListEvent::RetryOutboxJob(job_id));
    }

    fn render_saved_keys_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (_, missing) = self
            .saved_keys
            .as_ref()
            .filter(|_| self.saved_keys_modal.is_open())?;
        let recipient = missing.recipient.clone();
        Some(
            Modal::new("saved-keys-dialog", self.saved_keys_modal.focus_handle())
                .title(format!("No key to encrypt to {recipient}"))
                .description(saved_keys_description(&recipient))
                .child(self.forget_saved_keys_button("saved-keys-forget", cx))
                .footer(
                    div().debug_selector(|| "saved-keys-cancel".into()).child(
                        Button::new("saved-keys-cancel", "Cancel")
                            .track_focus(&self.saved_keys_cancel)
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.close_saved_keys(window, cx)
                                }),
                            ),
                    ),
                )
                .footer(
                    div()
                        .debug_selector(|| "saved-keys-send-again".into())
                        .child(
                            Button::new("saved-keys-send-again", "Send again")
                                .primary()
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.send_again(window, cx)),
                                ),
                        ),
                )
                .on_dismiss(cx.listener(|this, _, window, cx| this.close_saved_keys(window, cx)))
                .into_any_element(),
        )
    }

    fn render_key_change_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (_, change) = self
            .key_change
            .as_ref()
            .filter(|_| self.key_change_modal.is_open())?;
        let new_key = change.new_fingerprint()?;
        let recipient = change.recipient.clone();
        let line = |label: &str, fingerprint: &str| {
            div()
                .flex()
                .flex_col()
                .child(div().type_style(TYPE_CAPTION).child(label.to_owned()))
                .child(
                    div()
                        .type_style(TYPE_BODY_STRONG)
                        .child(grouped_fingerprint(fingerprint)),
                )
                .into_any_element()
        };
        Some(
            Modal::new("key-change-dialog", self.key_change_modal.focus_handle())
                .title(format!("The key for {recipient} changed"))
                .description(key_change_description(&recipient))
                .children(
                    change
                        .pinned_fingerprints
                        .iter()
                        .map(|fingerprint| line("Pinned in your contact card", fingerprint)),
                )
                .child(line("Served by Proton now", new_key))
                .child(self.forget_saved_keys_button("key-change-forget", cx))
                .footer(
                    div().debug_selector(|| "key-change-cancel".into()).child(
                        Button::new("key-change-cancel", "Cancel")
                            .track_focus(&self.key_change_cancel)
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.close_key_change(window, cx)
                                }),
                            ),
                    ),
                )
                .footer(
                    div().debug_selector(|| "key-change-trust".into()).child(
                        Button::new(
                            "key-change-trust",
                            format!("Trust the new key for {recipient}"),
                        )
                        .primary()
                        .on_click(
                            cx.listener(|this, _, window, cx| this.trust_new_key(window, cx)),
                        ),
                    ),
                )
                .on_dismiss(cx.listener(|this, _, window, cx| this.close_key_change(window, cx)))
                .into_any_element(),
        )
    }
}

/// What the key change dialog says before the user decides.
pub(crate) fn key_change_description(recipient: &str) -> String {
    format!(
        "Your contact card for {recipient} pins an encryption key, or did when Zmail last sent to them, but Proton now serves a different one, so Zmail stopped sending. Trust the new key only if {recipient} told you it changed: compare the fingerprint with them in person or on a call. Zmail remembers your choice on this computer for this address and this key only, and leaves the contact card as it is. If you removed the key from the contact on purpose, forget the keys Zmail saved for {recipient} instead."
    )
}

/// What the saved keys dialog says before the user decides.
pub(crate) fn saved_keys_description(recipient: &str) -> String {
    format!(
        "When Zmail last sent to {recipient}, your Proton contact for them asked for encrypted mail. Now Zmail has no key to encrypt this message to, so it stopped sending rather than send it unencrypted. If the contact changed by mistake, fix it in the Proton Mail web app and send again. If you changed it on purpose, forget the keys Zmail saved for {recipient}: this message then goes as the contact says now, which may be unencrypted."
    )
}

impl MessageListView {
    /// `row` as privacy mode draws it: hidden unless it is the selected
    /// conversation. In a multi-row selection only the conversation the
    /// selection moved to last (the one the reader would open) shows;
    /// hovering never reveals one.
    fn hide_unless_selected(&self, row: MessageRow, thread_id: i64) -> MessageRow {
        row.hidden_when(self.state.privacy_mode && self.state.selected_thread_id != Some(thread_id))
    }
}

/// Reads rows `range` of `selection`'s list with `filter` from `store`,
/// as the changes still queued leave them (#629): the rows they take out
/// of the list are left out, and as many more are read so the page is
/// still full. (It is exact when they were at or below the page's first
/// row, as the rows a change acts on are on screen.)
fn read_rows(
    store: &LocalStore,
    pending: &Pending,
    mailboxes: &[MailboxSummary],
    selection: &MailboxSelection,
    filter: ThreadFilter,
    range: Range<usize>,
) -> anyhow::Result<Vec<ThreadSummary>> {
    let wanted = range.len();
    let more = pending.removed_from(selection, filter, mailboxes);
    let mut rows = store.list_filtered_threads(selection, filter, range.start..range.end + more)?;
    if more > 0 || !pending.is_empty() {
        pending.patch_rows(selection, filter, &mut rows, mailboxes);
        rows.truncate(wanted);
    }
    Ok(rows)
}

fn thread_row_id(thread_id: i64) -> SharedString {
    SharedString::from(format!("thread-row-{thread_id}"))
}

fn search_row_id(thread_id: i64) -> SharedString {
    SharedString::from(format!("search-row-{thread_id}"))
}

fn draft_row_id(draft_id: i64) -> SharedString {
    SharedString::from(format!("draft-row-{draft_id}"))
}

fn outbox_row_id(job_id: i64) -> SharedString {
    SharedString::from(format!("outbox-row-{job_id}"))
}
