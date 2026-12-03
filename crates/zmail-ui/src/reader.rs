//! The reader pane: the open conversation and its actions.
//!
//! [`ReaderView`] is its own entity with its own focus handle and the
//! `Reader` key context. The shell pushes the selected thread (loaded once
//! per selection or store refresh, never per frame) with
//! [`ReaderView::set_state`]. Its buttons dispatch the same actions as the
//! key bindings; the shell handles them, because replying and moving need
//! the selection and the account.
//!
//! The actions are one row of icon buttons above the conversation. The
//! More menu at its end holds Move to… (the searchable folder picker) and,
//! when the pane is narrow, the actions that no longer fit in the row.
//! Each expanded message has its own Reply and More buttons too.
//!
//! The conversation below is a variable-height `list`, so a long thread
//! only lays out the messages on screen. n and p move between messages and
//! Enter expands or collapses the current one.
//!
//! | Module | Contents |
//! |---|---|
//! | `actions` | The action bar's buttons and the More menu's entries |
//! | `conversation` | The conversation list: its items and which messages are expanded |
//! | `header` | An expanded message's header: sender, recipients, date, Reply and More |
//! | `message` | The message view: one message, expanded or as a summary line |
//! | `popover` | The More menus, the sender menu and the Move to… picker |
//! | `quoted` | Finds the quoted text and signature that fold |
//! | `source` | The View Plain Text / View Source dialog |
//! | `body` | A message body: paragraphs at a readable measure, the selection |
//! | `selectable` | `SelectableText`: a paragraph the mouse can select |
//! | `links` | A body's links and the dialog that opens one |
//! | `banners` | The remote-content notice and the sender-safety banners |
//! | `unsubscribe` | Unsubscribing from a mailing list: the confirmation and its result |
//! | `web` | HTML mail in a web view (macOS, Windows): pages, Simple view, fallbacks |

mod actions;
mod attachments;
pub(crate) mod banners;
mod body;
mod conversation;
mod header;
mod links;
mod message;
mod popover;
pub(crate) mod quoted;
mod selectable;
mod source;
mod unsubscribe;
mod web;

#[cfg(test)]
pub(crate) use self::unsubscribe::UnsubscribeStep;
pub(crate) use self::web::formatting_unavailable;

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
};

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, IntoElement, ListAlignment, ListOffset,
    ListState, MouseButton, Render, Role, Subscription, Window, div, list, prelude::*, px, rgb,
};
use zmail_core::{MailboxSummary, ThreadView, preferences::SenderWarnings, time::HourCycle};
use zmail_setup::accounts::DownloadFailure;

use self::actions::{action_bar_buttons, more_menu_items};
use self::body::{BodyContext, BodyModel, BodySelection};
use self::conversation::{
    ConversationItem, ConversationState, render_conversation_header, render_no_conversation,
    render_selection_summary,
};
use self::links::LinkPrompt;
use self::message::{MessageContext, MessageDisplay, render_message};
use self::popover::OpenPopover;
pub(crate) use self::popover::PopoverAnchor;
use self::source::SourceView;
use crate::a11y::AccessibleExt;
use crate::actions::{
    Forward, NextMessage, PageDown, PageUp, PreviousMessage, Reply, ReplyAll, ScrollDown, ScrollUp,
    ToggleMessage,
};
use crate::components::{Button, IconButton, ModalState, Scrollbar};
use crate::compose::ComposeView;
use crate::pane::{dispatch_from, pane_focus_indicator};
use crate::styles::UiColors;

/// The remote-content state the banner of `message` shows, as a word,
/// for view tests.
#[cfg(test)]
pub(crate) fn remote_content_state_for_test(
    message: &zmail_core::ThreadMessage,
    remote_allowed: bool,
) -> Option<&'static str> {
    banners::remote_content_state(message, remote_allowed).map(|state| match state {
        banners::RemoteContentState::Blocked => "blocked",
        banners::RemoteContentState::AllowedForMessage => "message",
        banners::RemoteContentState::AllowedForSender => "sender",
    })
}

/// What `message`'s remote-content notice says in `reader`, for tests.
#[cfg(test)]
pub(crate) fn remote_content_notice_for_test(
    reader: &ReaderView,
    message: &zmail_core::ThreadMessage,
) -> Option<String> {
    let remote_allowed = reader.state.remote_content_messages.contains(&message.id);
    let state = banners::remote_content_state(message, remote_allowed)?;
    Some(banners::remote_content_notice(
        message,
        state,
        reader.web.tracker_count(message.id),
    ))
}

/// The key context the reader sets.
pub(crate) const KEY_CONTEXT: &str = "Reader";

/// How far one arrow key scrolls the conversation.
const SCROLL_STEP: f32 = 48.;

/// Height of the reader's action bar.
const ACTION_BAR_HEIGHT: f32 = 48.0;

/// How far beyond the visible messages the conversation list lays out, so
/// scrolling does not show messages popping in.
const LIST_OVERDRAW: f32 = 400.;

/// What the shell shows in the reader.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ReaderState {
    pub(crate) thread: Option<ThreadView>,
    /// The account's mailboxes, for the move buttons.
    pub(crate) mailboxes: Vec<MailboxSummary>,
    /// The user's own addresses, shown as "me".
    pub(crate) own_addresses: Vec<String>,
    /// The pane is too narrow for every action button: only Reply,
    /// Archive and Delete stay in the row, the rest move to More.
    pub(crate) compact_actions: bool,
    /// How many conversations the list has selected. With more than one,
    /// the reader shows the count instead of a conversation.
    pub(crate) selected_count: usize,
    /// The inline reply to this conversation, shown below its last
    /// message. Without one, the footer offers Reply, Reply All and
    /// Forward.
    pub(crate) reply: Option<Entity<ComposeView>>,
    /// Which sender-safety warnings show (Settings → Privacy).
    pub(crate) sender_warnings: SenderWarnings,
    /// Messages whose remote content the user chose to load this session.
    pub(crate) remote_content_messages: std::collections::HashSet<i64>,
    /// The conversation's message bodies could not be downloaded, and
    /// what kind of failure it was: a banner over it says so, with what
    /// can fix it (#718) and Retry.
    pub(crate) download_failed: Option<DownloadFailure>,
    /// The download stopped at its batch budget with messages still to
    /// download (#641): a banner over it says so, with Download More.
    pub(crate) more_to_download: bool,
    /// The conversation's follow-up reminder (#138), if it has one: a
    /// banner over it says when it comes due, or that no reply came.
    pub(crate) follow_up: Option<zmail_core::follow_up::FollowUpState>,
}

/// What the reader asks of the shell that its actions don't carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReaderEvent {
    /// The user confirmed a `mailto:` link: write a new message from it,
    /// or say it can't be used (`None`: an address in it holds a control
    /// character).
    Mailto(Option<zmail_security::mailto::MailtoDraft>),
    /// The user confirmed a one-click unsubscribe request for message
    /// `message_id`'s list (#138): send it to `url` and hand the result
    /// to [`ReaderView::unsubscribe_finished`].
    UnsubscribeOneClick {
        /// The message.
        message_id: i64,
        /// The list's `https:` address.
        url: url::Url,
    },
    /// The user chose to unsubscribe by email from message
    /// `message_id`'s list: open this message in a compose window, for
    /// the user to send.
    UnsubscribeByEmail {
        /// The message.
        message_id: i64,
        /// The email: one To, the subject and body the list asked for.
        draft: zmail_security::mailto::MailtoDraft,
    },
}

impl gpui::EventEmitter<ReaderEvent> for ReaderView {}

pub(crate) struct ReaderView {
    focus_handle: FocusHandle,
    hour_cycle: HourCycle,
    state: ReaderState,
    /// The conversation list's scroll position and measured item heights.
    list_state: ListState,
    /// What each item of the conversation list shows.
    items: Vec<ConversationItem>,
    /// Which messages are expanded and which is current.
    conversation: ConversationState,
    /// The open menu or folder picker.
    popover: Option<OpenPopover>,
    /// Set when a press on a popover's trigger closed it, so the click
    /// that follows does not reopen it.
    swallow_click: Option<PopoverAnchor>,
    /// The View Plain Text / View Source dialog.
    source: Option<SourceView>,
    source_modal: ModalState,
    /// Each message's prepared body, while the conversation is open.
    bodies: HashMap<i64, Rc<BodyModel>>,
    /// The selected text, inside one message's body.
    selection: Option<BodySelection>,
    /// The mouse is dragging out the selection.
    dragging: bool,
    /// A paragraph took the current mouse press, so the reader's own press
    /// handler keeps the selection it started.
    press_selected: bool,
    /// The open-link dialog.
    link_prompt: Option<LinkPrompt>,
    link_modal: ModalState,
    /// What each message of the conversation offers to unsubscribe.
    unsubscribe_offers: HashMap<i64, zmail_security::unsubscribe::Unsubscribe>,
    /// The unsubscribe confirmation.
    unsubscribe: Option<self::unsubscribe::UnsubscribePrompt>,
    unsubscribe_modal: ModalState,
    /// Re-measures the footer whenever the inline reply changes, since it
    /// grows with its text.
    reply_observation: Option<Subscription>,
    /// HTML messages shown formatted in web views (macOS, Windows).
    web: web::ReaderWeb,
    /// Test instrumentation: renders.
    #[cfg(test)]
    pub(crate) counters: crate::pane::RenderCounters,
}

impl Focusable for ReaderView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ReaderView {
    pub(crate) fn new(
        hour_cycle: HourCycle,
        store: std::sync::Arc<zmail_store::LocalStore>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            hour_cycle,
            state: ReaderState::default(),
            list_state: ListState::new(0, ListAlignment::Top, px(LIST_OVERDRAW)),
            items: Vec::new(),
            conversation: ConversationState::default(),
            popover: None,
            swallow_click: None,
            source: None,
            source_modal: ModalState::new(cx),
            bodies: HashMap::new(),
            selection: None,
            dragging: false,
            press_selected: false,
            link_prompt: None,
            link_modal: ModalState::new(cx),
            unsubscribe_offers: HashMap::new(),
            unsubscribe: None,
            unsubscribe_modal: ModalState::new(cx),
            reply_observation: None,
            web: web::ReaderWeb::new(store),
            #[cfg(test)]
            counters: Default::default(),
        }
    }

    /// Replaces what the reader shows; re-renders only when it changed. A
    /// different thread starts at the top, with its latest and unread
    /// messages expanded.
    pub(crate) fn set_state(&mut self, state: ReaderState, cx: &mut Context<Self>) {
        if self.state == state {
            return;
        }
        let old_count = self.items.len();
        if self.state.reply != state.reply {
            self.reply_observation = state.reply.as_ref().map(|reply| {
                cx.observe(reply, |reader, _, cx| {
                    let footer = reader.list_state.item_count().saturating_sub(1);
                    reader.list_state.remeasure_items(footer..footer + 1);
                    cx.notify();
                })
            });
        }
        self.state = state;
        let thread = self.state.thread.as_ref();
        self.unsubscribe_offers = self::unsubscribe::offers(thread);
        let message_ids: HashSet<i64> = thread
            .map(|thread| thread.messages.iter().map(|message| message.id).collect())
            .unwrap_or_default();
        self.web.retain(&message_ids);
        self.web
            .set_dark(!crate::components::ComponentTheme::get(cx).is_light);
        if self.conversation.is_for(thread) {
            if let Some(thread) = thread {
                self.conversation.update(thread);
                // A body that changed (downloaded since) is prepared again.
                self.bodies.retain(|id, body| {
                    thread
                        .messages
                        .iter()
                        .any(|message| message.id == *id && message.rendered_body == *body.text)
                });
            }
            // The messages may have changed height (a body downloaded, a
            // message arrived); the scroll position stays.
            let items = self.layout();
            if items.len() == old_count {
                self.list_state.remeasure();
            } else {
                self.list_state.splice(0..old_count, items.len());
            }
            self.items = items;
        } else {
            self.conversation = ConversationState::open(thread);
            self.bodies.clear();
            self.items = self.layout();
            self.list_state.reset(self.items.len());
            self.popover = None;
            self.selection = None;
            self.dragging = false;
        }
        cx.notify();
    }

    /// What the reader shows.
    #[cfg(test)]
    pub(crate) fn state(&self) -> &ReaderState {
        &self.state
    }

    /// Whether message `message_id` shows its From, To and Date lines.
    #[cfg(test)]
    pub(crate) fn details_shown(&self, message_id: i64) -> bool {
        self.conversation.shows_details(message_id)
    }

    /// Whether the action bar is compact.
    #[cfg(test)]
    pub(crate) fn compact_actions(&self) -> bool {
        self.state.compact_actions
    }

    /// The action bar's More menu, while it is open.
    #[cfg(test)]
    pub(crate) fn more_menu(&self) -> Option<gpui::Entity<crate::components::Menu>> {
        self.popover
            .as_ref()
            .filter(|popover| popover.anchor == PopoverAnchor::ActionBar)
            .and_then(|popover| match &popover.content {
                popover::PopoverContent::Menu(menu) => Some(menu.clone()),
                popover::PopoverContent::MovePicker(_) => None,
            })
    }

    /// Whether `anchor` opened the open popover.
    fn popover_anchor_is(&self, anchor: PopoverAnchor) -> bool {
        self.popover
            .as_ref()
            .is_some_and(|popover| popover.anchor == anchor)
    }

    /// How many conversation list items the message at `index` takes.
    #[cfg(test)]
    pub(crate) fn message_parts(&self, index: usize) -> usize {
        self.message_items(index).len()
    }

    /// The conversation list item at the top of the pane.
    #[cfg(test)]
    pub(crate) fn top_item(&self) -> usize {
        self.list_state.logical_scroll_top().item_ix
    }

    /// Which messages are expanded and which is current.
    #[cfg(test)]
    pub(crate) fn conversation(&self) -> &ConversationState {
        &self.conversation
    }

    /// Scrolls the inline reply into view.
    pub(crate) fn reveal_reply(&mut self, cx: &mut Context<Self>) {
        let count = self.list_state.item_count();
        if count > 0 {
            self.list_state.scroll_to_reveal_item(count - 1);
            cx.notify();
        }
    }

    /// Opens the current message's More menu (the screenshot fixture's
    /// menu over a message).
    pub(crate) fn open_message_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(current) = self.conversation.current() {
            self.toggle_popover(PopoverAnchor::MessageMore(current), window, cx);
        }
    }

    /// Scrolls the conversation down a little once its messages have had
    /// time to lay out, web views included (the screenshot fixture's
    /// clipped message).
    pub(crate) fn scroll_down_later(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |reader, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(2500))
                .await;
            let _ = reader.update(cx, |reader, cx| reader.scroll_by(SCROLL_STEP * 5., cx));
        })
        .detach();
    }

    /// Expands every message of the open conversation.
    pub(crate) fn expand_all(&mut self, cx: &mut Context<Self>) {
        if let Some(thread) = self.state.thread.as_ref() {
            self.conversation.expand_all(thread);
            let old_count = self.items.len();
            self.items = self.layout();
            self.list_state.splice(0..old_count, self.items.len());
            cx.notify();
        }
    }

    /// The list items for the open conversation as it shows now: how
    /// many items each message takes depends on whether it is expanded and
    /// how long its body is.
    fn layout(&mut self) -> Vec<ConversationItem> {
        let Some(thread) = self.state.thread.clone() else {
            return Vec::new();
        };
        let parts = thread
            .messages
            .iter()
            .map(|message| {
                if self.conversation.is_expanded(message.id) {
                    self.web.prepare_message(message);
                    if self.shows_web(message) {
                        // One item, as tall as the page.
                        return 1;
                    }
                    let unfolded = self.conversation.is_unfolded(message.id);
                    self.body_model(message).chunks(unfolded).len()
                } else {
                    1
                }
            })
            .collect::<Vec<_>>();
        ConversationItem::layout(parts)
    }

    /// The list items of the message at `index`.
    fn message_items(&self, index: usize) -> Range<usize> {
        ConversationItem::message_items(&self.items, index).unwrap_or(0..0)
    }

    /// The message at `index` changed how it shows: lays it out again,
    /// splicing in its new items when their number changed.
    fn relayout_message(&mut self, index: usize, cx: &mut Context<Self>) {
        let old = self.message_items(index);
        let items = self.layout();
        let new = ConversationItem::message_items(&items, index).unwrap_or(0..0);
        if new.len() == old.len() {
            self.list_state.remeasure_items(old);
        } else {
            self.list_state.splice(old, new.len());
        }
        self.items = items;
        cx.notify();
    }

    fn message_count(&self) -> usize {
        self.state
            .thread
            .as_ref()
            .map_or(0, |thread| thread.messages.len())
    }

    /// Expands or collapses the message at `index` and makes it current.
    fn toggle_message(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(message) = self
            .state
            .thread
            .as_ref()
            .and_then(|thread| thread.messages.get(index))
        else {
            return;
        };
        self.conversation.toggle_expanded(message.id);
        self.conversation.set_current(index);
        self.relayout_message(index, cx);
    }

    /// Shows or hides the full From, To and Date lines of the message at
    /// `index`.
    fn toggle_details(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(message) = self
            .state
            .thread
            .as_ref()
            .and_then(|thread| thread.messages.get(index))
        else {
            return;
        };
        self.conversation.toggle_details(message.id);
        self.relayout_message(index, cx);
    }

    /// Shows or hides the quoted text of the message at `index`.
    fn toggle_fold(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(message) = self
            .state
            .thread
            .as_ref()
            .and_then(|thread| thread.messages.get(index))
        else {
            return;
        };
        self.conversation.toggle_unfolded(message.id);
        self.relayout_message(index, cx);
    }

    /// Makes the message at `index` current and scrolls it to the top.
    fn go_to_message(&mut self, index: usize, cx: &mut Context<Self>) {
        self.conversation.set_current(index);
        self.list_state.scroll_to(ListOffset {
            item_ix: self.message_items(index).start,
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    fn next_message(&mut self, _: &NextMessage, _: &mut Window, cx: &mut Context<Self>) {
        let count = self.message_count();
        if count == 0 {
            return;
        }
        let next = self
            .conversation
            .current()
            .map_or(0, |current| (current + 1).min(count - 1));
        self.go_to_message(next, cx);
    }

    fn previous_message(&mut self, _: &PreviousMessage, _: &mut Window, cx: &mut Context<Self>) {
        if self.message_count() == 0 {
            return;
        }
        let previous = self
            .conversation
            .current()
            .map_or(0, |current| current.saturating_sub(1));
        self.go_to_message(previous, cx);
    }

    fn toggle_current_message(
        &mut self,
        _: &ToggleMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // On a button in the reader, Enter presses the button.
        if !self.focus_handle.is_focused(window) {
            cx.propagate();
            return;
        }
        if let Some(current) = self.conversation.current() {
            self.toggle_message(current, cx);
        }
    }

    fn scroll_by(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.list_state.scroll_by(px(delta));
        cx.notify();
    }

    fn page_height(&self) -> f32 {
        let height: f32 = self.list_state.viewport_bounds().size.height.into();
        (height - SCROLL_STEP).max(SCROLL_STEP)
    }

    /// One item of the conversation list.
    fn render_item(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = *cx.global::<UiColors>();
        let Some(thread) = self.state.thread.clone() else {
            return div().into_any_element();
        };
        let thread = &thread;
        let Some(&item) = self.items.get(index) else {
            return div().into_any_element();
        };
        match item {
            ConversationItem::Header => render_conversation_header(thread, &colors),
            ConversationItem::Message { index, part } => {
                let Some(message) = thread.messages.get(index) else {
                    return div().into_any_element();
                };
                let model = self.body_model(message);
                let expanded = self.conversation.is_expanded(message.id);
                let unfolded = self.conversation.is_unfolded(message.id);
                let web = if expanded {
                    self.web_body(message, &colors, cx)
                } else {
                    None
                };
                // This item's chunk of the body, and how many items the
                // message takes.
                let (pieces, parts) = if web.is_some() {
                    (0..0, 1)
                } else if expanded {
                    let chunks = model.chunks(unfolded);
                    (chunks.get(part).cloned().unwrap_or_default(), chunks.len())
                } else {
                    (0..0, 1)
                };
                let context = MessageContext {
                    now: zmail_core::time::now(),
                    hour_cycle: self.hour_cycle,
                    own_addresses: &self.state.own_addresses,
                    colors,
                    focused: self.focus_handle.contains_focused(window, cx),
                    sender_warnings: self.state.sender_warnings,
                    remote_content_messages: &self.state.remote_content_messages,
                    message_count: thread.messages.len(),
                };
                let display = MessageDisplay {
                    index,
                    expanded,
                    unfolded,
                    details: self.conversation.shows_details(message.id),
                    current: self.conversation.current() == Some(index),
                    part,
                    parts,
                };
                let body = BodyContext {
                    message_id: message.id,
                    index,
                    model: &model,
                    pieces,
                    selection: self.selection_in(message.id),
                    dragging: self.dragging
                        && self
                            .selection
                            .is_some_and(|selection| selection.message_id == message.id),
                    colors,
                };
                render_message(self, message, display, &context, &body, web, cx)
            }
            // The inline reply, or the buttons that start one.
            ConversationItem::Footer => div()
                .debug_selector(|| "reader-footer".into())
                .px_4()
                .pt_2()
                .pb(px(SCROLL_STEP))
                .child(match self.state.reply.clone() {
                    Some(reply) => div()
                        .debug_selector(|| "reader-inline-reply".into())
                        .child(reply)
                        .into_any_element(),
                    None => render_reply_bar(&self.focus_handle).into_any_element(),
                })
                .into_any_element(),
        }
    }

    fn scroll_up(&mut self, _: &ScrollUp, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_by(-SCROLL_STEP, cx);
    }

    fn scroll_down(&mut self, _: &ScrollDown, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_by(SCROLL_STEP, cx);
    }

    fn page_up(&mut self, _: &PageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_by(-self.page_height(), cx);
    }

    fn page_down(&mut self, _: &PageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_by(self.page_height(), cx);
    }
}

/// The footer's buttons when no reply is open: Reply opens the inline
/// reply below the conversation.
fn render_reply_bar(focus_handle: &FocusHandle) -> impl IntoElement {
    let button = |id: &'static str, label: &'static str, icon: &'static str| {
        Button::new(id, label).icon(icon)
    };
    div()
        .flex()
        .flex_wrap()
        .gap_2()
        .child(
            div().debug_selector(|| "reader-footer-reply".into()).child(
                button("reader-footer-reply", "Reply", "reply")
                    .on_click(dispatch_from(focus_handle, Reply)),
            ),
        )
        .child(
            button("reader-footer-reply-all", "Reply All", "reply-all")
                .on_click(dispatch_from(focus_handle, ReplyAll)),
        )
        .child(
            button("reader-footer-forward", "Forward", "forward")
                .on_click(dispatch_from(focus_handle, Forward)),
        )
}

impl Render for ReaderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.counters.renders += 1;
        }
        self.ensure_web_host(window, cx);
        let colors = *cx.global::<UiColors>();
        let focused = self.focus_handle.contains_focused(window, cx);
        let thread = self.state.thread.as_ref();
        let actions = action_bar_buttons(
            thread,
            self.state.compact_actions,
            &self.focus_handle,
            &colors,
        );
        let has_more = !more_menu_items(thread, &self.state).is_empty();
        let shows_list = self.state.selected_count <= 1 && thread.is_some();
        if !shows_list {
            self.web.hide_all();
        }

        div()
            .id("reader")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .accessible(Role::Pane, "Reader")
            .on_action(cx.listener(Self::scroll_up))
            .on_action(cx.listener(Self::scroll_down))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::next_message))
            .on_action(cx.listener(Self::previous_message))
            .on_action(cx.listener(Self::toggle_current_message))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::select_all))
            // After any paragraph's own press handler: a press no
            // paragraph took clears the selection.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|reader, _, _, cx| reader.press_outside_text(cx)),
            )
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(colors.background))
            // ---- Action bar: one row, never wrapping ---------------------
            .child(
                pane_focus_indicator(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1()
                        .min_h(px(ACTION_BAR_HEIGHT))
                        .px_3()
                        .overflow_hidden()
                        .border_b_1()
                        .border_color(rgb(colors.border)),
                    focused,
                    &colors,
                )
                .id("reader-actions")
                .accessible(Role::Toolbar, "Conversation actions")
                .when(thread.is_none(), |this| {
                    this.child(div().px_1().text_color(rgb(colors.muted)).child("Reader"))
                })
                .children(actions)
                .when(has_more, |this| {
                    this.child(div().flex_1()).child(
                        div().debug_selector(|| "reader-more".into()).child(
                            self.popover_trigger(
                                PopoverAnchor::ActionBar,
                                IconButton::new("reader-more", "ellipsis", "More actions")
                                    .selected(self.popover_anchor_is(PopoverAnchor::ActionBar))
                                    .on_click(cx.listener(|reader, _, window, cx| {
                                        reader.toggle_popover(PopoverAnchor::ActionBar, window, cx);
                                    })),
                                cx,
                            ),
                        ),
                    )
                }),
            )
            .when_some(
                thread
                    .filter(|_| shows_list)
                    .zip(self.state.download_failed)
                    .map(|(thread, failure)| (thread.id, failure)),
                |this, (thread_id, failure)| {
                    this.child(
                        div()
                            .flex_none()
                            .px_4()
                            .pt_3()
                            .child(banners::download_failed_banner(thread_id, failure)),
                    )
                },
            )
            .when_some(
                thread
                    .filter(|_| {
                        shows_list
                            && self.state.more_to_download
                            && self.state.download_failed.is_none()
                    })
                    .map(|thread| thread.id),
                |this, thread_id| {
                    this.child(
                        div()
                            .flex_none()
                            .px_4()
                            .pt_3()
                            .child(banners::more_to_download_banner(thread_id)),
                    )
                },
            )
            .when_some(
                thread
                    .filter(|_| shows_list && self.state.selected_count <= 1)
                    .and(self.state.follow_up.as_ref()),
                |this, follow_up| {
                    this.child(
                        div()
                            .flex_none()
                            .px_4()
                            .pt_3()
                            .child(banners::follow_up_banner(follow_up, self.hour_cycle)),
                    )
                },
            )
            .child(if self.state.selected_count > 1 {
                render_selection_summary(self.state.selected_count, &colors)
            } else if thread.is_none() {
                render_no_conversation(&colors)
            } else {
                let list = list(
                    self.list_state.clone(),
                    cx.processor(|reader, index, window, cx| reader.render_item(index, window, cx)),
                )
                .size_full();
                // With web views, the host follows the list's viewport.
                let list = match self.web.host() {
                    Some(host) => host.viewport(list).into_any_element(),
                    None => list.into_any_element(),
                };
                // The overlay scrollbar sits in the messages' right
                // padding, clear of the web views placed inside it.
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(list)
                    .child(Scrollbar::for_list("reader-scrollbar", &self.list_state))
                    .into_any_element()
            })
            .children(self.render_source(&colors, cx))
            .children(self.render_link_prompt(&colors, cx))
            .children(self.render_unsubscribe_prompt(&colors, cx))
    }
}
