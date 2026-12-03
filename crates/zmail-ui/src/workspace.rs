//! The workspace shell: [`WorkspaceView`]'s logic and rendering.
//!
//! The shell reads the local store, keeps the selection, and pushes what
//! each pane shows into it ([`WorkspaceView::sync_panes`] runs after every
//! change). It handles the commands that need more than one pane, such as
//! replying (selected thread plus the account's identities) or moving a
//! thread, and it moves keyboard focus between panes.
//!
//! Panes report back through events; mail changes go through
//! [`MailActions`], whose [`MailEvent`]s make the shell refresh from the
//! store. Private utility functions live at the bottom of this file.

use std::time::Duration;

use anyhow::{Context as _, Result};
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, FocusHandle, Focusable, FontWeight,
    IntoElement, MouseButton, Render, Role, StyleRefinement, Styled, Window, WindowAppearance,
    deferred, div, hsla, prelude::*, px, rgb,
};
use std::sync::Arc;
use zmail_actions::reply;
use zmail_core::{
    AccountSummary, AppBootstrap, DraftState, MailboxRole, MailboxSelection, MailboxSummary,
    NewDraft, OutboxJobState, OutboxJobSummary, SyncPhase, ThemeAppearance, ThreadCounts,
    ThreadFilter, ThreadMarks, ThreadView, VirtualMailbox, is_interrupted_send,
    preferences::ReadingPanePosition,
    text::count_noun,
    time::{HourCycle, duration_between, format_full_date, next_local_midnight},
};
use zmail_notify::ThreadRef;
use zmail_security::SecretStore;
use zmail_security::mailto::MailtoDraft;
use zmail_setup::accounts::DownloadFailure;
use zmail_store::LocalStore;
use zmail_sync::SyncService;

mod store_refresh;

/// What the account setup says while a `mailto:` link waits for an
/// account (#640).
const MAILTO_WAITS: &str =
    "Add a mail account first. Your email link opens in a new message once it is set up.";

/// The log line for a conversation whose message bodies could not be
/// downloaded, with the error's whole chain.
pub(crate) fn body_download_failure(thread_id: i64, error: &anyhow::Error) -> String {
    format!("zmail: downloading the messages of conversation {thread_id} failed: {error:#}")
}

/// How opening a conversation's message bodies went, for the reader's
/// banners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BodyDownloadOutcome {
    /// Every missing body was fetched (or there was nothing to fetch).
    Downloaded,
    /// The download stopped at its batch budget with messages still to
    /// download (#641): "More to download".
    MoreToDownload,
    /// The download failed: "Couldn't download this message", saying
    /// what can fix it by the kind of failure (#718).
    Failed(DownloadFailure),
}

use super::{DetailMode, InitialView, ListMode, WorkspaceView};
use crate::a11y::{AccessibleExt, Politeness};
use crate::account_setup::{
    AccountSetupEvent, AccountSetupServices, AccountSetupView, open_add_account,
    open_add_account_with_notice,
};
use crate::actions::{
    AddAccount, AlwaysLoadRemoteContent, Archive, BlockRemoteContent, Cancel, Delete,
    DismissSenderWarning, FocusNextControl, FocusNextPane, FocusPreviousControl, FocusPreviousPane,
    FocusSearch, Forward, GoBack, GoToInbox, LoadRemoteContent, MoveToMailbox, NewMessage, Reply,
    ReplyAll, ReplyToMessage, RetryOutbox, SaveAttachments, SelectNext, SelectPrevious, ShowDrafts,
    ShowKeyboardShortcuts, ShowMail, ShowOutbox, SyncAccount, SyncAll, ToggleFlag, ToggleRead,
    ToggleSidebar, ToggleTheme, Undo, Unsubscribe,
};
use crate::app_menu::AppMenuButton;
use crate::components::{
    self, HitTargetExt, IconButton, SplitHandle, TextInput, TextInputEvent, TitleBar, Toast,
    ToastHost, ToastKind,
};
use crate::compose::{ComposeEvent, ComposeView, ComposeWindow, Presentation};
use crate::layout::{LayoutMode, PaneLayout, SinglePane};
use crate::mail_actions::{
    Landed, MARK_READ_DELAY, MailActions, MailEvent, PendingWrite, UndoEntry, UndoId, WriteEvent,
};
use crate::message_list::{
    AccountLabel, ListMailbox, ListSelection, MessageListEvent, MessageListState, MessageListView,
};
use crate::outbox_detail::{OutboxDetailEvent, OutboxDetailState, OutboxDetailView};
use crate::pane::{Pane, dispatch_from};
use crate::reader::{ReaderEvent, ReaderState, ReaderView};
use crate::refusals::{plain_error, plain_error_in_full};
use crate::sidebar::{
    OutboxStatus, SidebarEvent, SidebarHighlight, SidebarState, SidebarView, TreeNode,
};
use crate::styles::high_contrast::ContrastSetting;
use crate::styles::{
    DETAIL_MIN_HEIGHT, DETAIL_MIN_WIDTH, ICON_SIZE_SM, MESSAGE_LIST_HEIGHT,
    MESSAGE_LIST_MIN_HEIGHT, MESSAGE_LIST_MIN_WIDTH, MESSAGE_LIST_WIDTH, MenuPlacement,
    PlatformStyle, READER_COMPACT_ACTIONS_BELOW, SIDEBAR_MIN_WIDTH, SIDEBAR_WIDTH, TOOLBAR_HEIGHT,
    UiColors, themed_colors,
};
use crate::toolbar::{sync_announcement, sync_indicator};
use crate::widgets::{EllipsisExt, HoverExt, icon, status_banner};

/// The inline reply open below a conversation.
pub(crate) struct InlineReply {
    pub(crate) thread_id: i64,
    pub(crate) compose: Entity<ComposeView>,
    _subscription: gpui::Subscription,
}

/// Where Undo Send puts the draft back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReopenIn {
    /// Its compose window.
    Window,
    /// The compose pane.
    Pane,
    /// The inline reply below this conversation.
    Reply(i64),
}

/// The key context the shell sets on the window root.
pub(crate) const KEY_CONTEXT: &str = "Workspace";

impl WorkspaceView {
    // -----------------------------------------------------------------------
    // Construction
    // -----------------------------------------------------------------------

    /// Construct the shell and its panes, loading initial state from the
    /// store.
    // The constructor mirrors the shell's wiring inputs; grouping them into a
    // config struct would hide the one-shot nature of the bootstrap.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        bootstrap: AppBootstrap,
        store: Arc<LocalStore>,
        sync_service: SyncService,
        secrets: Arc<dyn SecretStore>,
        notifier: Arc<crate::notifications::MailNotifier>,
        initial_view: InitialView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hour_cycle = HourCycle::from_env();
        let mail_actions = cx.new(|cx| MailActions::new(store.clone(), cx));
        let sidebar = cx.new(SidebarView::new);
        let message_list =
            cx.new(|cx| MessageListView::new(store.clone(), mail_actions.clone(), hour_cycle, cx));
        let reader = cx.new(|cx| ReaderView::new(hour_cycle, store.clone(), cx));
        let compose = cx.new(|cx| {
            ComposeView::new(
                store.clone(),
                sync_service.clone(),
                mail_actions.clone(),
                Presentation::Pane,
                cx,
            )
        });
        // The add-account flow (here and in its own window) reads these.
        // `run` installs them first; tests rely on this.
        if !cx.has_global::<AccountSetupServices>() {
            cx.set_global(AccountSetupServices {
                store: store.clone(),
                secrets: secrets.clone(),
                sync_service: sync_service.clone(),
                network: zmail_autodiscover::Network::system(),
            });
        }
        let outbox_detail = cx.new(OutboxDetailView::new);
        let search_query = cx.new(|cx| {
            TextInput::new(cx)
                .compact()
                .leading_icon("search")
                .clearable("Clear search")
                .label("Search mail")
                .placeholder("Search mail")
        });

        let focus_handle = cx.focus_handle();
        let app_menu = cx.new(|_| AppMenuButton::new(focus_handle.clone()));
        let toasts = cx.new(|_| ToastHost::new());

        let subscriptions = vec![
            cx.subscribe(
                &search_query,
                |this, _, event: &TextInputEvent, cx| match event {
                    TextInputEvent::Changed => this.search_edited(cx),
                    TextInputEvent::Submitted => this.submit_search(cx),
                },
            ),
            cx.subscribe_in(&mail_actions, window, Self::on_mail_event),
            cx.subscribe_in(&mail_actions, window, Self::on_write_event),
            cx.subscribe_in(&sidebar, window, Self::on_sidebar_event),
            cx.subscribe_in(&message_list, window, Self::on_message_list_event),
            cx.subscribe_in(&reader, window, Self::on_reader_event),
            cx.subscribe_in(&compose, window, Self::on_compose_event),
            cx.subscribe_in(&outbox_detail, window, Self::on_outbox_detail_event),
            // Whatever changed in the shell, the panes get the new state.
            cx.observe_self(|this, cx| this.sync_panes(cx)),
        ];

        let snooze_dialog = crate::snooze_dialog::SnoozeDialog::new(window, cx);
        let follow_up_dialog = crate::follow_up_dialog::FollowUpDialog::new(window, cx);
        let bootstrap_themes = (bootstrap.theme.clone(), bootstrap.alternate_theme.clone());
        let mut view = Self {
            bootstrap,
            store,
            sync_service,
            notifier,
            focus_handle,
            pending_writes: mail_actions.read(cx).pending_handle(),
            mail_actions,
            sidebar,
            message_list,
            reader,
            compose,
            outbox_detail,
            onboarding: None,
            search_query,
            app_menu,
            toasts,
            attachments: crate::attachments::AttachmentState::new(cx),
            undo_toast: None,
            last_session_jobs: Vec::new(),
            compose_windows: Default::default(),
            inline_reply: None,
            mail_refresh_queued: false,
            account: None,
            accounts: Vec::new(),
            identities: Vec::new(),
            all_mailboxes: Vec::new(),
            mailboxes: Vec::new(),
            drafts: Vec::new(),
            unsent_drafts: Vec::new(),
            outbox_jobs: Vec::new(),
            command_palette: None,
            palette_modal: components::ModalState::new(cx),
            shortcuts_modal: components::ModalState::new(cx),
            delete_confirm: crate::delete_confirm::DeleteConfirm::new(cx),
            snooze_dialog,
            follow_up_dialog,
            shortcut_groups: Vec::new(),
            search_results: Vec::new(),
            announcer: Default::default(),
            search_results_query: String::new(),
            search_pending_query: String::new(),
            search_context: Default::default(),
            search_typing: gpui::Task::ready(()),
            search_read: gpui::Task::ready(()),
            search_select_first: None,
            selected_account_id: None,
            selected_mailbox_id: None,
            virtual_mailbox: None,
            virtual_counts: Default::default(),
            flagged_unread: 0,
            reminder_counts: Default::default(),
            auto_reply_notices: Default::default(),
            sidebar_tree: Default::default(),
            selected_thread_id: None,
            list_selection: ListSelection::default(),
            selected_draft_id: None,
            selected_outbox_job_id: None,
            list_mode: ListMode::Mail,
            detail_mode: DetailMode::Reader,
            store_error: None,
            body_download_failed: None,
            body_download_more: None,
            status_message: None,
            status_generation: 0,
            thread_view_cache: None,
            refresh_scheduled: false,
            refresh_generation: 0,
            background_refresh: None,
            background_refresh_wanted: false,
            selection_moved_by: None,
            sidebar_counts_read: None,
            sidebar_counts_wanted: false,
            sidebar_counts_started: 0,
            sidebar_counts_shown: 0,
            #[cfg(test)]
            periodic_refreshes: 0,
            theme_overridden: false,
            bundled_themes: [bootstrap_themes.0, bootstrap_themes.1],
            imported_theme: None,
            hour_cycle,
            sidebar_collapsed: false,
            density: Default::default(),
            reading_pane: Default::default(),
            sender_warnings: Default::default(),
            remote_content_messages: Default::default(),
            motion: Default::default(),
            system_motion_read: gpui::Task::ready(()),
            text_size: zmail_core::preferences::DEFAULT_TEXT_SIZE,
            sidebar_width: SIDEBAR_WIDTH,
            list_width: MESSAGE_LIST_WIDTH,
            list_height: MESSAGE_LIST_HEIGHT,
            pane_widths_generation: 0,
            sidebar_overlay_open: false,
            single_pane: SinglePane::List,
            viewport_width: f32::from(window.viewport_size().width),
            viewport_height: f32::from(window.viewport_size().height),
            _subscriptions: subscriptions,
        };

        view.prune_open_cache_later(cx);

        // The Settings window works with this window's store and applies
        // its changes here.
        if let Some(handle) = window.window_handle().downcast::<WorkspaceView>() {
            crate::settings::SettingsHost::install(
                &view.bootstrap,
                view.store.clone(),
                secrets,
                view.sync_service.clone(),
                handle,
                cx,
            );
        }

        // A job still queued or sending now was queued before this window
        // opened: the sync service sends it, and a toast says so.
        view.last_session_jobs = view
            .store
            .list_unsent_outbox_jobs(None)
            .unwrap_or_default()
            .into_iter()
            .filter(|job| matches!(job.state, OutboxJobState::Queued | OutboxJobState::Sending))
            .map(|job| job.id)
            .collect();

        // The pane layout follows the window size.
        cx.observe_window_bounds(
            window,
            |this: &mut WorkspaceView, window: &mut Window, cx: &mut Context<Self>| {
                let size = window.viewport_size();
                this.on_window_resized(f32::from(size.width), f32::from(size.height), window, cx);
            },
        )
        .detach();

        // A button that goes away while it has focus (Load remote content,
        // Retry now) leaves focus in its pane, so Tab carries on there.
        cx.on_focus_lost(
            window,
            |_: &mut WorkspaceView, window: &mut Window, cx: &mut Context<Self>| {
                if let Some(target) = window.focus_lost_restore_target(cx) {
                    window.focus(&target, cx);
                }
            },
        )
        .detach();

        // New mail only notifies while the window is unfocused: the quiet
        // flag mirrors the window activation state.
        view.notifier.set_quiet(window.is_window_active());
        cx.observe_window_activation(
            window,
            |this: &mut WorkspaceView, window: &mut Window, cx: &mut Context<Self>| {
                this.notifier.set_quiet(window.is_window_active());
                // Coming back from the system settings is when the
                // reduce-motion and contrast settings are most likely to
                // have changed; neither OS tells GPUI.
                if window.is_window_active() {
                    this.read_system_motion(cx);
                    if ContrastSetting::refresh(cx) {
                        this.apply_theme(cx);
                    }
                }
            },
        )
        .detach();

        // Start in the saved theme mode (system, light or dark) and follow
        // system changes unless the user has picked a theme.
        view.apply_theme_preference(window.appearance());
        view.apply_layout_preferences();
        view.apply_mail_preferences(cx);
        view.apply_privacy_preference(true, cx);
        view.apply_motion(cx);
        view.read_system_motion(cx);
        view.apply_text_size(cx);
        cx.set_global(themed_colors(&view.bootstrap.theme, cx));
        cx.observe_window_appearance(
            window,
            |this: &mut WorkspaceView, window: &mut Window, cx: &mut Context<Self>| {
                // Turning a Windows contrast theme on or off also changes
                // the system appearance.
                let contrast_changed = ContrastSetting::refresh(cx);
                let followed =
                    !this.theme_overridden && this.follow_system_appearance(window.appearance());
                if contrast_changed || followed {
                    this.apply_theme(cx);
                }
            },
        )
        .detach();

        view.refresh_from_store(cx);
        if view.accounts.is_empty() || matches!(initial_view, InitialView::Onboarding(_)) {
            view.start_onboarding(window, cx);
        } else {
            window.focus(&view.message_list.focus_handle(cx), cx);
        }

        if matches!(
            initial_view,
            InitialView::Inbox
                | InitialView::Sidebar
                | InitialView::Search(_)
                | InitialView::CommandPalette(_)
                | InitialView::KeyboardShortcuts
                | InitialView::Settings(_)
                | InitialView::SettingsAccount(_)
                | InitialView::SettingsIdentity { .. }
                | InitialView::SettingsTemplate(_)
                | InitialView::SettingsAutoReply(_)
        ) {
            view.restore_last_mailbox(cx);
        }
        match initial_view {
            InitialView::Inbox => {}
            // A mailto launch pre-selects the draft's account and opens the
            // pre-filled draft in a compose window.
            InitialView::Draft(draft_id) => {
                if let Ok(Some(draft)) = view.store.draft_detail(draft_id) {
                    view.select_account(draft.account_id, cx);
                    // Once the main window is up.
                    cx.defer_in(window, move |view, window, cx| {
                        view.open_draft_in_window(draft_id, false, window, cx);
                    });
                }
            }
            InitialView::DraftSend(draft_id) => cx.defer_in(window, move |view, window, cx| {
                view.open_draft_in_window(draft_id, false, window, cx);
                if let Some(handle) = view.compose_window(draft_id, cx) {
                    let _ = handle.update(cx, |root, window, cx| {
                        root.compose()
                            .update(cx, |compose, cx| compose.send_draft(window, cx))
                    });
                }
            }),
            InitialView::DraftTemplates(draft_id) => {
                cx.defer_in(window, move |view, window, cx| {
                    view.open_draft_in_window(draft_id, false, window, cx);
                    if let Some(handle) = view.compose_window(draft_id, cx) {
                        let _ = handle.update(cx, |root, window, cx| {
                            root.compose()
                                .update(cx, |compose, cx| compose.open_template_picker(window, cx))
                        });
                    }
                })
            }
            InitialView::DraftSendLater(draft_id) => {
                cx.defer_in(window, move |view, window, cx| {
                    view.open_draft_in_window(draft_id, false, window, cx);
                    if let Some(handle) = view.compose_window(draft_id, cx) {
                        let _ = handle.update(cx, |root, window, cx| {
                            root.compose()
                                .update(cx, |compose, cx| compose.open_send_later(window, cx))
                        });
                    }
                })
            }
            InitialView::Reply(thread_id) => {
                if let Ok(Some(thread)) = view.store.thread_view(thread_id) {
                    view.show_thread(thread_id, thread.mailbox_id, cx);
                    view.refresh_from_store(cx);
                    view.reply_to_selected_thread(false, None, window, cx);
                }
            }
            InitialView::Sending(draft_id) => {
                if let Ok(Some(draft)) = view.store.draft_detail(draft_id) {
                    view.select_account(draft.account_id, cx);
                    view.open_draft(draft_id, window, cx);
                    view.compose
                        .update(cx, |compose, cx| compose.send_draft(window, cx));
                }
            }
            // `show_thread`, not `select_thread`, which would mark the thread
            // read after a delay.
            InitialView::Thread(thread_id)
            | InitialView::ThreadExpanded(thread_id)
            | InitialView::ThreadSelection(thread_id)
            | InitialView::ThreadLinkPrompt(thread_id)
            | InitialView::ThreadUnsubscribe(thread_id)
            | InitialView::ThreadMessageMenu(thread_id)
            | InitialView::ThreadScrolled(thread_id)
            | InitialView::ThreadDownloadFailed(thread_id)
            | InitialView::ThreadMoreToDownload(thread_id) => {
                if let Ok(Some(thread)) = view.store.thread_view(thread_id) {
                    view.show_thread(thread_id, thread.mailbox_id, cx);
                    view.refresh_from_store(cx);
                    view.focus_pane(Pane::Detail, window, cx);
                }
                match initial_view {
                    InitialView::ThreadDownloadFailed(_) => {
                        view.body_download_failed = Some((thread_id, DownloadFailure::Unreachable));
                    }
                    InitialView::ThreadMoreToDownload(_) => {
                        view.body_download_more = Some(thread_id);
                    }
                    _ => {}
                }
                view.sync_panes(cx);
                view.reader.update(cx, |reader, cx| match initial_view {
                    InitialView::ThreadExpanded(_) => reader.expand_all(cx),
                    InitialView::ThreadSelection(_) => reader.select_paragraph(1, cx),
                    InitialView::ThreadLinkPrompt(_) => reader.open_first_link(window, cx),
                    InitialView::ThreadUnsubscribe(_) => reader.unsubscribe_newest(window, cx),
                    InitialView::ThreadMessageMenu(_) => reader.open_message_menu(window, cx),
                    InitialView::ThreadScrolled(_) => reader.scroll_down_later(window, cx),
                    _ => {}
                });
            }
            InitialView::AddAccount => {
                // Once the main window is up.
                cx.defer_in(window, |_, _, cx| {
                    crate::account_setup::open_add_account(cx)
                });
            }
            InitialView::Onboarding(step) => {
                if let Some((onboarding, _)) = &view.onboarding {
                    onboarding.update(cx, |onboarding, cx| {
                        onboarding.show_fixture(step, window, cx)
                    });
                }
            }
            InitialView::Sidebar => view.focus_pane(Pane::Sidebar, window, cx),
            InitialView::MultiSelect => {
                if let Some(selection) = view.mailbox_selection()
                    && let Ok(threads) = view.store.list_selection_threads(&selection, 0..3)
                {
                    let ids: Vec<i64> = threads.iter().map(|thread| thread.id).collect();
                    view.selected_thread_id = ids.first().copied();
                    view.set_list_selection(ids, cx);
                }
            }
            InitialView::Outbox => view.show_outbox(&ShowOutbox, window, cx),
            InitialView::SnoozePicker(thread_id) => {
                if let Ok(Some(thread)) = view.store.thread_view(thread_id) {
                    view.select_mailbox(thread.mailbox_id, cx);
                    view.show_thread(thread_id, thread.mailbox_id, cx);
                    view.refresh_from_store(cx);
                    // Once the main window is up.
                    cx.defer_in(window, |view, window, cx| {
                        view.snooze(&crate::actions::Snooze, window, cx);
                    });
                }
            }
            InitialView::Snoozed => {
                view.select_virtual_mailbox(VirtualMailbox::Unified(MailboxRole::Snoozed), cx);
            }
            InitialView::ReminderPicker(thread_id) => {
                if let Ok(Some(thread)) = view.store.thread_view(thread_id) {
                    view.select_mailbox(thread.mailbox_id, cx);
                    view.show_thread(thread_id, thread.mailbox_id, cx);
                    view.refresh_from_store(cx);
                    // Once the main window is up.
                    cx.defer_in(window, |view, window, cx| {
                        view.remind_if_no_reply(&crate::actions::RemindIfNoReply, window, cx);
                    });
                }
            }
            InitialView::Reminders => {
                view.select_virtual_mailbox(VirtualMailbox::Reminders, cx);
            }
            InitialView::DeleteForGood(thread_id) => {
                if let Ok(Some(thread)) = view.store.thread_view(thread_id) {
                    view.select_mailbox(thread.mailbox_id, cx);
                    view.show_thread(thread_id, thread.mailbox_id, cx);
                    view.refresh_from_store(cx);
                    // Once the main window is up.
                    cx.defer_in(window, move |view, window, cx| {
                        view.request_delete(vec![thread_id], window, cx);
                    });
                }
            }
            // Once the main window is up.
            InitialView::Settings(section) => cx.defer_in(window, move |_, _, cx| {
                crate::settings::open(Some(section), cx);
            }),
            InitialView::SettingsAccount(account_id) => cx.defer_in(window, move |_, _, cx| {
                crate::settings::open_account(account_id, cx);
            }),
            InitialView::SettingsIdentity {
                account_id,
                identity_id,
                remove,
            } => cx.defer_in(window, move |_, _, cx| {
                crate::settings::open_identity(account_id, identity_id, remove, cx);
            }),
            InitialView::SettingsTemplate(template_id) => cx.defer_in(window, move |_, _, cx| {
                crate::settings::open_template(template_id, cx);
            }),
            InitialView::SettingsAutoReply(account_id) => cx.defer_in(window, move |_, _, cx| {
                crate::settings::open_auto_reply(account_id, cx);
            }),
            InitialView::Search(query) => {
                view.search_query
                    .update(cx, |input, cx| input.set_text(query, cx));
                view.search_on_open(cx);
                view.focus_pane(Pane::MessageList, window, cx);
            }
            InitialView::CommandPalette(query) => {
                // Once the window is up: the palette asks the drawn frame
                // which commands can run.
                cx.defer_in(window, move |view, window, cx| {
                    view.open_command_palette(window, cx);
                    if let Some(open) = &view.command_palette {
                        open.palette()
                            .update(cx, |palette, cx| palette.set_query(query, cx));
                    }
                });
            }
            InitialView::KeyboardShortcuts => {
                view.toggle_keyboard_shortcuts(&ShowKeyboardShortcuts, window, cx);
            }
        }
        view.sync_panes(cx);

        // New mail synced in the background by the mail watcher appears
        // without user interaction; the refresh reads local state only, on
        // a background thread (#625).
        // A weak handle: strong `Entity::update` no longer reports a released
        // entity, so the weak update's error is what ends the loop.
        let entity = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    let refreshed = entity.update(cx, |this, cx| this.refresh_in_background(cx));
                    if refreshed.is_err() {
                        break;
                    }
                }
            })
            .detach();

        // Relative dates ("10:42", "Yesterday") change at midnight even when
        // nothing else does, so redraw every pane at each local midnight.
        let entity = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                loop {
                    let now = zmail_core::time::now();
                    let until_midnight = duration_between(&now, &next_local_midnight(&now))
                        .unwrap_or(Duration::from_secs(60));
                    cx.background_executor()
                        .timer(until_midnight + Duration::from_secs(1))
                        .await;
                    if entity.upgrade().is_none()
                        || cx.update(|window, _| window.refresh()).is_err()
                    {
                        break;
                    }
                }
            })
            .detach();

        view
    }

    /// The lowercased addresses of the selected account's identities, used
    /// to show the user as "me" in participant lists.
    pub(crate) fn own_addresses(&self) -> Vec<String> {
        self.identities
            .iter()
            .map(|identity| identity.email_address.trim().to_ascii_lowercase())
            .filter(|address| !address.is_empty())
            .collect()
    }

    // -----------------------------------------------------------------------
    // Pushing state into the panes
    // -----------------------------------------------------------------------

    /// Pushes the current state into every pane. Each pane re-renders only
    /// if what it shows changed. Runs after every shell notification.
    pub(crate) fn sync_panes(&mut self, cx: &mut Context<Self>) {
        let sidebar_state = SidebarState {
            accounts: self.accounts.clone(),
            mailboxes: self.all_mailboxes.clone(),
            highlight: match self.list_mode {
                ListMode::Mail => match self.mailbox_selection() {
                    Some(MailboxSelection::Virtual(virtual_mailbox)) => {
                        SidebarHighlight::Virtual(virtual_mailbox)
                    }
                    Some(MailboxSelection::Mailbox { mailbox_id, .. }) => {
                        SidebarHighlight::Mailbox(mailbox_id)
                    }
                    None => SidebarHighlight::None,
                },
                ListMode::Drafts => SidebarHighlight::Drafts,
                ListMode::Outbox => SidebarHighlight::Outbox,
                ListMode::Search => SidebarHighlight::None,
            },
            flagged_unread: self.flagged_unread,
            reminders: self.reminder_counts,
            draft_count: self.drafts.len(),
            outbox: OutboxStatus {
                waiting: self.outbox_jobs.len(),
                failed: self
                    .outbox_jobs
                    .iter()
                    .filter(|job| is_retryable(job.state))
                    .count(),
            },
            tree: self.sidebar_tree.clone(),
            density: self.density,
            auto_replies: self.auto_reply_notices.clone(),
        };
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_state(sidebar_state, cx));

        let own_addresses = self.own_addresses();
        let list_state = MessageListState {
            mode: self.list_mode,
            has_accounts: !self.accounts.is_empty(),
            mailbox: self.list_mailbox(),
            accounts: self
                .accounts
                .iter()
                .map(|account| AccountLabel {
                    id: account.id,
                    name: account.display_name.clone(),
                    color: account.color(),
                })
                .collect(),
            own_addresses: own_addresses.clone(),
            selected_thread_id: self.selected_thread_id,
            search_results: self.search_results.clone(),
            search_query: self.search_results_query.clone(),
            search_has_more: self.search_context.has_more,
            searching_server: self.search_context.servers_pending > 0,
            search_scope: self.search_scope_state(),
            drafts: self.drafts.clone(),
            unsent_drafts: self.unsent_drafts.clone(),
            selected_draft_id: self.selected_draft_id,
            outbox_jobs: self.outbox_jobs.clone(),
            selected_outbox_job_id: self.selected_outbox_job_id,
            density: self.density,
            privacy_mode: crate::privacy::is_on(cx),
            selection: ListSelection {
                account_id: if self.list_selection.is_multiple() {
                    self.list_selection.account_id
                } else {
                    self.selected_account_id
                },
                ..self.list_selection.clone()
            },
            mailboxes: self.all_mailboxes.clone(),
            first_sync: self.list_first_sync(),
        };
        self.message_list
            .update(cx, |list, cx| list.set_state(list_state, cx));

        let selected_count = self.list_selection.thread_ids.len();
        let reader_state = ReaderState {
            // Several selected conversations show as a count instead.
            thread: if selected_count > 1 {
                None
            } else {
                self.selected_thread_view()
            },
            selected_count,
            mailboxes: self.mailboxes.clone(),
            own_addresses,
            compact_actions: self.detail_width() < READER_COMPACT_ACTIONS_BELOW,
            reply: self
                .inline_reply
                .as_ref()
                .filter(|reply| Some(reply.thread_id) == self.selected_thread_id)
                .map(|reply| reply.compose.clone()),
            sender_warnings: self.sender_warnings,
            remote_content_messages: self.remote_content_messages.clone(),
            download_failed: self
                .body_download_failed
                .filter(|(thread_id, _)| Some(*thread_id) == self.selected_thread_id)
                .map(|(_, failure)| failure),
            more_to_download: self.body_download_more.is_some()
                && self.body_download_more == self.selected_thread_id,
            follow_up: self
                .selected_thread_id
                .filter(|_| selected_count <= 1)
                .and_then(|thread_id| {
                    self.store
                        .follow_up_states(&[thread_id])
                        .ok()
                        .and_then(|mut states| states.remove(&thread_id))
                }),
        };
        self.reader
            .update(cx, |reader, cx| reader.set_state(reader_state, cx));

        let job = self
            .selected_outbox_job_id
            .and_then(|job_id| self.outbox_jobs.iter().find(|job| job.id == job_id))
            .cloned();
        let outbox_state = OutboxDetailState {
            draft: job.as_ref().and_then(|job| {
                self.unsent_drafts
                    .iter()
                    .find(|draft| draft.id == job.draft_id)
                    .cloned()
            }),
            job,
        };
        self.outbox_detail
            .update(cx, |detail, cx| detail.set_state(outbox_state, cx));
    }

    // -----------------------------------------------------------------------
    // Store refresh
    // -----------------------------------------------------------------------

    /// Re-read all relevant state from the local store, on the UI thread:
    /// a change the user made shows in the frame it runs in. The sidebar's
    /// counts (Flagged's unread conversations and the Reminders view),
    /// which read every flagged conversation and every reminder, follow
    /// from a background read (#633).
    ///
    /// Clears `refresh_scheduled` so the debounce guard is reset, and
    /// drops the result of a periodic refresh still reading.
    pub(crate) fn refresh_from_store(&mut self, cx: &mut Context<Self>) {
        self.refresh_generation += 1;
        let inputs = self.refresh_inputs();
        let mut refreshed = store_refresh::read(&self.store, &inputs, None);
        self.patch_with_queued_writes(&mut refreshed);
        self.apply_store_refresh(refreshed, cx);
        // The selected thread may have changed (hydrated bodies, flags,
        // read state); it is reloaded once, on the next pane sync.
        self.thread_view_cache = None;
        // The list's cached page of rows re-reads, and re-renders only if a
        // row changed.
        self.message_list
            .update(cx, |list, cx| list.reload_rows(cx));
        self.read_sidebar_counts(cx);
    }

    /// Reads the sidebar's counts on a background thread and shows them
    /// (#633). At a million conversations, 51,000 of them flagged,
    /// counting Flagged took 106 ms, which held up the frame of every
    /// change. One read runs at a time: a change made while it runs reads
    /// them again when it finishes.
    fn read_sidebar_counts(&mut self, cx: &mut Context<Self>) {
        if self.sidebar_counts_read.is_some() {
            self.sidebar_counts_wanted = true;
            return;
        }
        self.sidebar_counts_started += 1;
        let read = self.sidebar_counts_started;
        let store = self.store.clone();
        let stamp = self.mail_actions.read(cx).writes_stamp();
        self.sidebar_counts_read = Some(cx.spawn(async move |this, cx| {
            let counts = cx
                .background_spawn(async move { store_refresh::read_sidebar_counts(&store) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.sidebar_counts_read = None;
                // A change queued or saved while they were read: they may
                // not have it, so they are read again (#629).
                if this.mail_actions.read(cx).writes_stamp() == stamp {
                    this.show_sidebar_counts(read, counts, cx);
                } else {
                    this.sidebar_counts_wanted = true;
                }
                if std::mem::take(&mut this.sidebar_counts_wanted) {
                    this.read_sidebar_counts(cx);
                }
            });
        }));
    }

    /// Shows the sidebar's counts that read number `read` found, unless
    /// the sidebar already shows a later read's.
    fn show_sidebar_counts(
        &mut self,
        read: u64,
        counts: store_refresh::SidebarCounts,
        cx: &mut Context<Self>,
    ) {
        if read <= self.sidebar_counts_shown {
            return;
        }
        self.sidebar_counts_shown = read;
        // Read before the changes still queued land (#629).
        let mut flagged = ThreadCounts {
            total_threads: 0,
            unread_threads: counts.flagged_unread,
        };
        self.pending_writes.borrow().patch_counts(
            &MailboxSelection::Virtual(VirtualMailbox::Flagged),
            ThreadFilter::All,
            &mut flagged,
            &self.all_mailboxes,
        );
        let counts = store_refresh::SidebarCounts {
            flagged_unread: flagged.unread_threads,
            ..counts
        };
        if (self.flagged_unread, self.reminder_counts) != (counts.flagged_unread, counts.reminders)
        {
            self.flagged_unread = counts.flagged_unread;
            self.reminder_counts = counts.reminders;
            cx.notify();
        }
    }

    /// The periodic refresh (#625): reads what [`Self::refresh_from_store`]
    /// reads, and the open conversation and the list's rows, on a
    /// background thread, then applies it here. At a million conversations
    /// the reads take about 110 ms, which would hold up a frame.
    ///
    /// What was read is dropped when the window changed meanwhile: another
    /// refresh ran, or the user opened another folder or conversation or
    /// changed the selection, which it was read for. The next periodic
    /// refresh reads again. One read runs at a time.
    pub(crate) fn refresh_in_background(&mut self, cx: &mut Context<Self>) {
        if self.background_refresh.is_some() {
            return;
        }
        self.refresh_generation += 1;
        let generation = self.refresh_generation;
        #[cfg(test)]
        {
            self.periodic_refreshes += 1;
        }
        let inputs = self.refresh_inputs();
        let also = store_refresh::ReadAlso {
            rows: self.message_list.read(cx).rows_to_read(),
        };
        self.sidebar_counts_started += 1;
        let counts_read = self.sidebar_counts_started;
        let store = self.store.clone();
        let stamp = self.mail_actions.read(cx).writes_stamp();
        self.background_refresh = Some(cx.spawn(async move |this, cx| {
            let (inputs, refreshed) = cx
                .background_spawn(async move {
                    let refreshed = store_refresh::read(&store, &inputs, Some(&also));
                    (inputs, refreshed)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.background_refresh = None;
                this.show_background_refresh(
                    stamp,
                    generation,
                    counts_read,
                    &inputs,
                    refreshed,
                    cx,
                );
                if std::mem::take(&mut this.background_refresh_wanted) {
                    this.refresh_in_background(cx);
                }
            });
        }));
    }

    /// Shows what a background refresh read, unless the window has moved
    /// on since it began: another refresh ran, the user changed what it
    /// was read for, or a change was queued or saved meanwhile, so it may
    /// not have it (or have half of it) and the old state would show
    /// again (#629). Then it is read again once the changes have landed.
    fn show_background_refresh(
        &mut self,
        stamp: (u64, u64),
        generation: u64,
        counts_read: u64,
        inputs: &store_refresh::RefreshInputs,
        mut refreshed: store_refresh::StoreRefresh,
        cx: &mut Context<Self>,
    ) {
        if self.mail_actions.read(cx).writes_stamp() != stamp {
            if self.pending_writes.borrow().is_empty() {
                self.background_refresh_wanted = true;
            }
            return;
        }
        // The counts do not depend on what the window shows, so they
        // stand even when the rest is dropped.
        if let Some(counts) = refreshed.sidebar_counts.take() {
            self.show_sidebar_counts(counts_read, counts, cx);
        }
        if self.refresh_generation != generation || self.refresh_inputs() != *inputs {
            return;
        }
        self.patch_with_queued_writes(&mut refreshed);
        self.apply_store_refresh(refreshed, cx);
        cx.notify();
    }

    /// Reads the store in the background once queued changes have landed,
    /// for what they changed beyond what the window showed at once: the
    /// counts the sidebar reads, the rows that took the place of those
    /// that left, a conversation moved into the list shown (#629). A
    /// refresh already reading may not have them, so it reads again after.
    fn refresh_after_writes(&mut self, cx: &mut Context<Self>) {
        if self.background_refresh.is_some() {
            self.background_refresh_wanted = true;
            return;
        }
        self.refresh_in_background(cx);
    }

    /// Patches what a refresh read from the store with the changes still
    /// queued, which it does not have yet (#629).
    fn patch_with_queued_writes(&self, refreshed: &mut store_refresh::StoreRefresh) {
        let pending = self.pending_writes.borrow();
        if pending.is_empty() {
            return;
        }
        if let Ok(all_mailboxes) = refreshed.all_mailboxes.as_mut() {
            pending.patch_mailboxes(all_mailboxes);
        }
        pending.patch_mailboxes(&mut refreshed.mailboxes);
        let mailboxes = refreshed.all_mailboxes.as_deref().unwrap_or_default();
        if let (Some(virtual_mailbox), Some(counts)) =
            (self.virtual_mailbox, refreshed.virtual_counts.as_mut())
        {
            pending.patch_counts(
                &MailboxSelection::Virtual(virtual_mailbox),
                ThreadFilter::All,
                counts,
                mailboxes,
            );
        }
        let shown = match self.virtual_mailbox {
            Some(virtual_mailbox) => Some(MailboxSelection::Virtual(virtual_mailbox)),
            None => refreshed.selected_mailbox_id.and_then(|mailbox_id| {
                refreshed
                    .mailboxes
                    .iter()
                    .find(|mailbox| mailbox.id == mailbox_id)
                    .map(|mailbox| MailboxSelection::Mailbox {
                        account_id: mailbox.account_id,
                        mailbox_id,
                    })
            }),
        }
        .filter(|_| self.list_mode == ListMode::Mail);
        if let Some(Ok(marks)) = refreshed.list_marks.as_mut() {
            pending.patch_marks(marks, shown.as_ref(), mailboxes);
        }
        if let Some(Some(thread)) = refreshed.thread_view.as_mut() {
            pending.patch_thread_view(thread);
        }
        // The open conversation a queued change takes out of the list
        // stays closed, as the change showed it.
        if let (Some(shown), Some(thread_id)) = (shown.as_ref(), refreshed.selected_thread_id)
            && pending.lists(shown, ThreadFilter::All, thread_id, mailboxes) == Some(false)
        {
            refreshed.selected_thread_id = None;
            refreshed.thread_view = refreshed.thread_view.as_ref().map(|_| None);
        }
    }

    /// Whether a periodic refresh is reading the store.
    #[cfg(test)]
    pub(crate) fn refresh_reading(&self) -> bool {
        self.background_refresh.is_some()
    }

    /// What a refresh starts from (see [`store_refresh::RefreshInputs`]).
    fn refresh_inputs(&self) -> store_refresh::RefreshInputs {
        store_refresh::RefreshInputs {
            selected_account_id: self.selected_account_id,
            selected_mailbox_id: self.selected_mailbox_id,
            selected_thread_id: self.selected_thread_id,
            virtual_mailbox: self.virtual_mailbox,
            list_mode: self.list_mode,
            list_selection: self.list_selection.thread_ids.clone(),
            last_session_jobs: !self.last_session_jobs.is_empty(),
        }
    }

    /// Shows what a refresh read.
    fn apply_store_refresh(
        &mut self,
        refreshed: store_refresh::StoreRefresh,
        cx: &mut Context<Self>,
    ) {
        self.refresh_scheduled = false;
        match refreshed.accounts {
            Ok(accounts) => {
                let now = zmail_core::time::Stamp::now();
                let before = sync_indicator(&self.accounts, now);
                let after = sync_indicator(&accounts, now);
                if let Some(text) = sync_announcement(before.as_ref(), after.as_ref()) {
                    self.announcer.announce(text, Politeness::Polite);
                }
                self.accounts = accounts;
            }
            Err(error) => {
                self.accounts.clear();
                self.store_error = Some(error);
            }
        }
        self.auto_reply_notices = refreshed.auto_reply_notices;
        self.all_mailboxes = refreshed.all_mailboxes.unwrap_or_else(|error| {
            self.store_error = Some(error);
            Vec::new()
        });
        self.mailboxes = refreshed.mailboxes;
        self.selected_account_id = refreshed.selected_account_id;
        self.selected_mailbox_id = refreshed.selected_mailbox_id;
        self.selected_thread_id = refreshed.selected_thread_id;
        if let Some(counts) = refreshed.virtual_counts {
            self.virtual_counts = counts;
        }
        self.account = refreshed.account;
        self.identities = refreshed.identities;
        self.unsent_drafts = refreshed.unsent_drafts;
        self.drafts = refreshed.drafts;
        self.outbox_jobs = refreshed.outbox_jobs;
        if let Some(jobs) = refreshed.every_outbox_job {
            self.notice_last_session_sends(&jobs, cx);
        }
        // Re-run the shown search so read state, flags and moves made since
        // it ran show up in the results.
        self.refresh_search_results(cx);

        match refreshed.list_marks {
            None => self.list_selection = ListSelection::default(),
            Some(Ok(marks)) => self.apply_list_marks(&marks),
            Some(Err(error)) => self.store_error = Some(error),
        }

        self.selected_draft_id = self
            .selected_draft_id
            .filter(|selected_id| self.drafts.iter().any(|draft| draft.id == *selected_id))
            .or_else(|| self.drafts.first().map(|draft| draft.id));
        self.selected_outbox_job_id = self
            .selected_outbox_job_id
            .filter(|selected_id| self.outbox_jobs.iter().any(|job| job.id == *selected_id))
            .or_else(|| self.outbox_jobs.first().map(|job| job.id));

        // An account may have come: a mailto: link waiting for one opens
        // (#640), after this update.
        if crate::open_urls::has_waiting(cx) {
            cx.defer(crate::open_urls::deliver_waiting);
        }

        // Only the store-owned parts of the open drafts refresh: the text
        // inputs keep the user's text, cursor and undo history.
        self.compose
            .update(cx, |compose, cx| compose.refresh_from_store(cx));
        for (handle, _) in self.compose_windows.values() {
            let _ = handle.update(cx, |root, _, cx| {
                root.compose()
                    .update(cx, |compose, cx| compose.refresh_from_store(cx))
            });
        }

        // A background read brings the open conversation and the list's
        // rows too: the panes take them with the new counts, so nothing
        // reads them again here.
        if let Some(thread) = refreshed.thread_view {
            self.thread_view_cache = thread;
        }
        if let Some(rows) = refreshed.rows {
            self.message_list
                .update(cx, |list, _| list.stage_read_rows(rows));
            self.sync_panes(cx);
        }
    }

    /// Schedule a debounced store refresh 900 ms from now.
    ///
    /// A second call while a refresh is already pending is a no-op.
    pub(crate) fn schedule_refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refresh_scheduled {
            return;
        }
        self.refresh_scheduled = true;
        let view = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(900))
                    .await;
                let _ = view.update(cx, |this, cx| {
                    this.refresh_from_store(cx);
                    cx.notify();
                });
            })
            .detach();
    }

    // -----------------------------------------------------------------------
    // Selection helpers
    // -----------------------------------------------------------------------

    /// Return a reference to the currently-selected account summary, if any.
    pub(crate) fn selected_account(&self) -> Option<&AccountSummary> {
        self.selected_account_id.and_then(|account_id| {
            self.accounts
                .iter()
                .find(|account| account.id == account_id)
        })
    }

    /// What the list shows in Mail mode: the virtual mailbox, or the
    /// selected mailbox.
    pub(crate) fn mailbox_selection(&self) -> Option<MailboxSelection> {
        match self.virtual_mailbox {
            Some(virtual_mailbox) => Some(MailboxSelection::Virtual(virtual_mailbox)),
            None => self
                .selected_mailbox()
                .map(|mailbox| MailboxSelection::Mailbox {
                    account_id: mailbox.account_id,
                    mailbox_id: mailbox.id,
                }),
        }
    }

    /// The list's mailbox with its name and counts.
    pub(crate) fn list_mailbox(&self) -> Option<ListMailbox> {
        match self.virtual_mailbox {
            Some(virtual_mailbox) => Some(ListMailbox {
                selection: MailboxSelection::Virtual(virtual_mailbox),
                name: virtual_mailbox.label().to_owned(),
                role: None,
                total_threads: self.virtual_counts.total_threads,
                unread_threads: self.virtual_counts.unread_threads,
            }),
            None => self.selected_mailbox().map(|mailbox| ListMailbox {
                selection: MailboxSelection::Mailbox {
                    account_id: mailbox.account_id,
                    mailbox_id: mailbox.id,
                },
                name: mailbox.leaf_name().to_owned(),
                role: mailbox.role,
                total_threads: mailbox.total_threads,
                unread_threads: mailbox.unread_threads,
            }),
        }
    }

    /// Whether an account the list shows is in its first sync: syncing
    /// and never synced before. Its empty list is still filling.
    fn list_first_sync(&self) -> bool {
        self.accounts
            .iter()
            .filter(|account| {
                self.virtual_mailbox.is_some() || Some(account.id) == self.selected_account_id
            })
            .any(|account| {
                account.sync_status.last_success_at.is_none()
                    && matches!(
                        account.sync_status.phase,
                        SyncPhase::Connecting | SyncPhase::Discovering | SyncPhase::Syncing
                    )
            })
    }

    /// Return a reference to the currently-selected mailbox summary, if any.
    pub(crate) fn selected_mailbox(&self) -> Option<&MailboxSummary> {
        self.selected_mailbox_id.and_then(|mailbox_id| {
            self.mailboxes
                .iter()
                .find(|mailbox| mailbox.id == mailbox_id)
        })
    }

    /// The selected thread, loaded from the store once per selection or
    /// refresh.
    ///
    /// Sets `store_error` on failure.  This takes `&mut self` because it
    /// fills the cache and records the error.
    pub(crate) fn selected_thread_view(&mut self) -> Option<ThreadView> {
        let thread_id = self.selected_thread_id?;
        if let Some(cached) = self
            .thread_view_cache
            .as_ref()
            .filter(|cached| cached.id == thread_id)
        {
            return Some(cached.clone());
        }
        match self.store.thread_view(thread_id) {
            Ok(mut thread) => {
                // As the changes still queued leave it (#629).
                if let Some(thread) = thread.as_mut() {
                    self.pending_writes.borrow().patch_thread_view(thread);
                }
                self.thread_view_cache = thread.clone();
                thread
            }
            Err(error) => {
                self.store_error = Some(error.to_string());
                None
            }
        }
    }

    /// The thread the conversation commands act on: the selected thread,
    /// while the reader shows it beside the mail or search results (never
    /// beside Drafts or the Outbox, whose rows are not conversations).
    fn command_thread_id(&self) -> Option<i64> {
        self.shows_conversations()
            .then_some(self.selected_thread_id)
            .flatten()
    }

    /// Whether the conversation commands have conversations to act on: the
    /// list shows mail or search results, and the reader is beside it.
    pub(crate) fn shows_conversations(&self) -> bool {
        matches!(self.list_mode, ListMode::Mail | ListMode::Search)
            && matches!(self.detail_mode, DetailMode::Reader)
    }

    /// Show a status message that dismisses itself after
    /// [`STATUS_TOAST_DURATION`]. A newer message restarts the timer.
    pub(crate) fn show_status(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.status_message = Some(message.into());
        self.status_generation = self.status_generation.wrapping_add(1);
        let generation = self.status_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STATUS_TOAST_DURATION).await;
            let _ = this.update(cx, |view, cx| {
                if view.status_generation == generation {
                    view.status_message = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Dismiss the error banner. Errors stay until the user does this.
    pub(crate) fn dismiss_error(&mut self, cx: &mut Context<Self>) {
        self.store_error = None;
        cx.notify();
    }

    /// Records an error for the banner.
    pub(crate) fn show_error(&mut self, error: impl ToString, cx: &mut Context<Self>) {
        self.store_error = Some(error.to_string());
        cx.notify();
    }

    /// Marks the thread read once it has stayed open for
    /// [`MARK_READ_DELAY`], through the same local-first store path (and
    /// write-back queue) as the Mark Read button.
    fn schedule_mark_read(&mut self, thread_id: i64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MARK_READ_DELAY).await;
            let _ = this.update(cx, |view, cx| {
                view.mark_read_if_still_open(thread_id, cx);
            });
        })
        .detach();
    }

    fn mark_read_if_still_open(&mut self, thread_id: i64, cx: &mut Context<Self>) {
        if self.selected_thread_id != Some(thread_id)
            || !matches!(self.detail_mode, DetailMode::Reader)
        {
            return;
        }
        let has_unread = self
            .selected_thread_view()
            .is_some_and(|thread| thread.unread_count > 0);
        if !has_unread {
            return;
        }
        if let Err(error) = self.mail_actions.update(cx, |actions, cx| {
            actions.mark_opened_thread_read(thread_id, cx)
        }) {
            self.show_error(error, cx);
        }
    }

    // -----------------------------------------------------------------------
    // Layout
    // -----------------------------------------------------------------------

    /// The pane layout for the current window size and the user's pane
    /// sizes.
    pub(crate) fn pane_layout(&self) -> PaneLayout {
        let layout = PaneLayout::compute(
            self.viewport_width,
            self.sidebar_width,
            self.list_width,
            self.sidebar_collapsed,
        );
        match self.reading_pane {
            ReadingPanePosition::Right => layout,
            ReadingPanePosition::Bottom => {
                layout.below_the_list(self.panes_height(), self.list_height)
            }
            ReadingPanePosition::Off => layout.without_reading_pane(),
        }
    }

    /// The height the panes get under the title bar and its toolbar. The
    /// status banners and a larger text size can take a little more; the
    /// list then gives up height to keep the reader its minimum (see
    /// [`list_above_style`]).
    fn panes_height(&self) -> f32 {
        let title_bar = PlatformStyle::current()
            .title_bar_height
            .max(TOOLBAR_HEIGHT);
        (self.viewport_height - title_bar).max(0.0)
    }

    /// Follows a change of reading pane: turning it off shows whichever of
    /// the list and the detail pane had focus.
    pub(crate) fn reading_pane_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane_layout().stacked {
            self.single_pane = match self.focused_pane(window, cx) {
                Some(Pane::Detail) => SinglePane::Detail,
                _ => SinglePane::List,
            };
        }
        cx.notify();
    }

    /// Whether the sidebar is showing, as a pane or as an overlay.
    pub(crate) fn sidebar_shown(&self) -> bool {
        self.pane_layout().sidebar.is_some() || self.sidebar_overlay_open
    }

    /// The detail pane's width as laid out.
    pub(crate) fn detail_width(&self) -> f32 {
        self.pane_layout().detail
    }

    /// Follows a window resize: the sidebar overlay closes once the
    /// sidebar is a pane again (or opens if the sidebar had focus when it
    /// stopped being one), and entering a stacked layout shows whichever
    /// pane had focus.
    fn on_window_resized(
        &mut self,
        width: f32,
        height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if (width, height) == (self.viewport_width, self.viewport_height) {
            return;
        }
        let before = self.pane_layout();
        self.viewport_width = width;
        self.viewport_height = height;
        let after = self.pane_layout();
        let focused = self.focused_pane(window, cx);
        if after.sidebar.is_some() {
            self.sidebar_overlay_open = false;
        } else if before.sidebar.is_some() && focused == Some(Pane::Sidebar) {
            self.sidebar_overlay_open = true;
        }
        if after.stacked && !before.stacked {
            match focused {
                Some(Pane::Detail) => self.single_pane = SinglePane::Detail,
                Some(Pane::MessageList) => self.single_pane = SinglePane::List,
                Some(Pane::Sidebar) | None => {}
            }
        }
        cx.notify();
    }

    /// Show or hide the sidebar. In the wide layout this hides the pane
    /// and remembers the choice; in the narrower ones it opens or closes
    /// the overlay.
    fn toggle_sidebar(&mut self, _: &ToggleSidebar, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane_layout().mode == LayoutMode::Wide && !self.sidebar_overlay_open {
            let hiding = !self.sidebar_collapsed;
            if hiding && self.focused_pane(window, cx) == Some(Pane::Sidebar) {
                self.focus_pane(Pane::MessageList, window, cx);
            }
            self.sidebar_collapsed = hiding;
            self.persist_sidebar_collapsed();
        } else if self.sidebar_overlay_open {
            self.close_sidebar_overlay(window, cx);
        } else {
            // Focusing the sidebar opens it as an overlay.
            self.focus_pane(Pane::Sidebar, window, cx);
        }
        cx.notify();
    }

    /// Closes the sidebar overlay, moving focus to the list if it was in
    /// the sidebar.
    fn close_sidebar_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sidebar_overlay_open {
            return;
        }
        if self.focused_pane(window, cx) == Some(Pane::Sidebar) {
            self.focus_pane(Pane::MessageList, window, cx);
        }
        self.sidebar_overlay_open = false;
        cx.notify();
    }

    /// Back, in a stacked layout: from the detail pane to the list.
    fn go_back(&mut self, _: &GoBack, window: &mut Window, cx: &mut Context<Self>) {
        self.go_back_to_list(window, cx);
    }

    /// Returns whether there was somewhere to go back to.
    fn go_back_to_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.pane_layout().stacked || self.single_pane != SinglePane::Detail {
            return false;
        }
        self.focus_pane(Pane::MessageList, window, cx);
        true
    }

    /// Records a dragged sidebar width and saves it shortly after the
    /// drag settles.
    fn resize_sidebar(&mut self, width: f32, cx: &mut Context<Self>) {
        self.sidebar_width = width;
        self.schedule_pane_widths_save(cx);
        cx.notify();
    }

    /// Records a dragged list width and saves it shortly after the drag
    /// settles.
    fn resize_list(&mut self, width: f32, cx: &mut Context<Self>) {
        self.list_width = width;
        self.schedule_pane_widths_save(cx);
        cx.notify();
    }

    /// Records a dragged list height (with the reader below the list) and
    /// saves it shortly after the drag settles.
    fn resize_list_height(&mut self, height: f32, cx: &mut Context<Self>) {
        self.list_height = height;
        self.schedule_pane_widths_save(cx);
        cx.notify();
    }

    /// Saves the pane widths [`PANE_WIDTHS_SAVE_DELAY`] after the last
    /// change, so a drag writes the preferences once, not per pixel.
    fn schedule_pane_widths_save(&mut self, cx: &mut Context<Self>) {
        self.pane_widths_generation = self.pane_widths_generation.wrapping_add(1);
        let generation = self.pane_widths_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PANE_WIDTHS_SAVE_DELAY).await;
            let _ = this.update(cx, |view, cx| {
                if view.pane_widths_generation == generation {
                    view.persist_pane_widths();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The list pane's title: the mailbox name, Search, Drafts or Outbox.
    fn list_title(&self) -> String {
        match self.list_mode {
            ListMode::Mail => self
                .list_mailbox()
                .map(|mailbox| mailbox.name)
                .unwrap_or_else(|| "Mail".to_owned()),
            ListMode::Search => "Search".to_owned(),
            ListMode::Drafts => "Drafts".to_owned(),
            ListMode::Outbox => "Outbox".to_owned(),
        }
    }

    // -----------------------------------------------------------------------
    // Theme
    // -----------------------------------------------------------------------

    /// Switch to the theme variant that matches the system appearance, if
    /// it is not active already. Returns whether it changed.
    pub(crate) fn follow_system_appearance(&mut self, appearance: WindowAppearance) -> bool {
        self.use_theme_variant(crate::preferences::theme_appearance(appearance))
    }

    /// Make the `appearance` variant the active theme: the imported
    /// theme's, or else the bundled one. Returns whether it changed; with
    /// no variant for `appearance` (a fixture pinned to one) it stays.
    pub(crate) fn use_theme_variant(&mut self, appearance: ThemeAppearance) -> bool {
        let imported = self
            .imported_theme
            .as_ref()
            .and_then(|theme| match appearance {
                ThemeAppearance::Dark => theme.dark.as_ref(),
                ThemeAppearance::Light => theme.light.as_ref(),
            });
        let Some(wanted) = imported.or_else(|| {
            self.bundled_themes
                .iter()
                .find(|theme| theme.appearance == appearance)
        }) else {
            return false;
        };
        if *wanted == self.bootstrap.theme {
            return false;
        }
        self.bootstrap.theme = wanted.clone();
        true
    }

    /// Publishes the active theme's colours and redraws every window:
    /// panes are cached, so a colour change has to bypass their caches,
    /// and the compose and Settings windows draw with the same colours.
    pub(crate) fn apply_theme(&mut self, cx: &mut Context<Self>) {
        components::ComponentTheme::sync(&self.bootstrap.theme, cx);
        cx.set_global(themed_colors(&self.bootstrap.theme, cx));
        cx.refresh_windows();
        cx.notify();
    }

    /// Switch between the light and dark variants.
    fn toggle_theme(&mut self, _: &ToggleTheme, window: &mut Window, cx: &mut Context<Self>) {
        self.theme_overridden = true;
        let other = match self.bootstrap.theme.appearance {
            ThemeAppearance::Light => ThemeAppearance::Dark,
            ThemeAppearance::Dark => ThemeAppearance::Light,
        };
        self.use_theme_variant(other);
        self.persist_theme_choice(window.appearance());
        self.apply_theme(cx);
        crate::settings::preferences_changed(cx);
    }

    // -----------------------------------------------------------------------
    // Navigation
    // -----------------------------------------------------------------------

    /// Switch the active account and refresh the view.
    pub(crate) fn select_account(&mut self, account_id: i64, cx: &mut Context<Self>) {
        self.selected_account_id = Some(account_id);
        self.virtual_mailbox = None;
        self.list_selection = ListSelection::default();
        self.list_mail(cx);
        self.refresh_from_store(cx);
        cx.notify();
    }

    /// Switch the active mailbox (of any account) and select its first
    /// thread.
    pub(crate) fn select_mailbox(&mut self, mailbox_id: i64, cx: &mut Context<Self>) {
        let was_virtual = self.virtual_mailbox.take().is_some();
        let account_id = self.mailbox_account_id(mailbox_id);
        let account_changed = account_id.is_some() && account_id != self.selected_account_id;
        if account_changed {
            self.selected_account_id = account_id;
        }
        self.selected_mailbox_id = Some(mailbox_id);
        self.list_selection = ListSelection::default();
        self.selected_thread_id = match self.store.first_thread_id(mailbox_id) {
            Ok(thread_id) => thread_id,
            Err(error) => {
                self.store_error = Some(error.to_string());
                None
            }
        };
        self.list_mail(cx);
        self.detail_mode = DetailMode::Reader;
        if account_changed || was_virtual {
            self.refresh_from_store(cx);
        }
        self.persist_last_mailbox();
        cx.notify();
    }

    /// Show a virtual mailbox (the Unified Inbox, Flagged, Sent) and
    /// select its newest thread.
    pub(crate) fn select_virtual_mailbox(
        &mut self,
        virtual_mailbox: VirtualMailbox,
        cx: &mut Context<Self>,
    ) {
        self.virtual_mailbox = Some(virtual_mailbox);
        self.selected_thread_id = None;
        self.list_mail(cx);
        self.detail_mode = DetailMode::Reader;
        self.refresh_from_store(cx);
        self.persist_last_mailbox();
        cx.notify();
    }

    /// Reopens the mailbox saved in the UI preferences, if it still
    /// exists.
    fn restore_last_mailbox(&mut self, cx: &mut Context<Self>) {
        let Ok(Some(last)) = self
            .store
            .ui_preferences()
            .map(|preferences| preferences.last_mailbox)
        else {
            return;
        };
        match last {
            MailboxSelection::Virtual(virtual_mailbox) => {
                self.select_virtual_mailbox(virtual_mailbox, cx)
            }
            MailboxSelection::Mailbox { mailbox_id, .. } => {
                if self.mailbox_account_id(mailbox_id).is_some() {
                    self.select_mailbox(mailbox_id, cx);
                }
            }
        }
    }

    /// The account a stored mailbox belongs to.
    fn mailbox_account_id(&self, mailbox_id: i64) -> Option<i64> {
        self.all_mailboxes
            .iter()
            .find(|mailbox| mailbox.id == mailbox_id)
            .map(|mailbox| mailbox.account_id)
    }

    /// Opens the conversation a clicked new-mail notification names, as
    /// picking its mailbox in the sidebar and then the thread in the list
    /// would. A conversation no longer in the mirror leaves the view as it
    /// is.
    pub(crate) fn open_notified_thread(
        &mut self,
        target: &ThreadRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.onboarding.is_some() {
            return;
        }
        let Ok(Some((thread_id, mailbox_id))) = self.store.find_remote_thread(
            target.account_id,
            &target.mailbox,
            &target.remote_thread_id,
        ) else {
            return;
        };
        // The sync that found the mail may have added the mailbox since
        // the last refresh.
        self.refresh_from_store(cx);
        self.select_mailbox(mailbox_id, cx);
        self.select_thread(thread_id, mailbox_id, cx);
        self.focus_pane(Pane::Detail, window, cx);
    }

    /// Select a specific thread (from the list or the search results) and
    /// mark it read once it has stayed open for a moment.
    pub(crate) fn select_thread(
        &mut self,
        thread_id: i64,
        mailbox_id: i64,
        cx: &mut Context<Self>,
    ) {
        self.show_thread(thread_id, mailbox_id, cx);
        self.schedule_mark_read(thread_id, cx);
    }

    /// Shows a thread in the list and reader without marking it read, for
    /// example when the window opens on a given thread.
    pub(crate) fn show_thread(&mut self, thread_id: i64, mailbox_id: i64, cx: &mut Context<Self>) {
        // In a virtual mailbox the thread may be another account's: reply
        // identities, moves and body fetches follow it.
        if let Some(account_id) = self.mailbox_account_id(mailbox_id)
            && Some(account_id) != self.selected_account_id
        {
            self.selected_account_id = Some(account_id);
            self.selected_mailbox_id = Some(mailbox_id);
            self.selected_thread_id = Some(thread_id);
            self.refresh_from_store(cx);
        }
        self.selected_mailbox_id = Some(mailbox_id);
        self.selected_thread_id = Some(thread_id);
        self.detail_mode = DetailMode::Reader;
        self.hydrate_selected_thread_bodies(cx);
        cx.notify();
    }

    /// Opens a draft in the compose pane, or, when it is open in a compose
    /// window, shows that in the pane instead (a draft is edited in one
    /// place only).
    pub(crate) fn open_draft(
        &mut self,
        draft_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.release_draft(draft_id, cx);
        if self.compose_window(draft_id, cx).is_some() {
            self.compose
                .update(cx, |compose, cx| compose.show_in_window(draft_id, cx));
            self.selected_draft_id = Some(draft_id);
            self.detail_mode = DetailMode::Compose;
            cx.notify();
            return;
        }
        match self
            .compose
            .update(cx, |compose, cx| compose.load_draft(draft_id, window, cx))
        {
            Ok(()) => {
                self.selected_draft_id = Some(draft_id);
                self.detail_mode = DetailMode::Compose;
            }
            Err(error) => self.store_error = Some(error.to_string()),
        }
        cx.notify();
    }

    /// Shows the mailbox in the list, ending a search, without touching
    /// the detail pane or the selection.
    fn list_mail(&mut self, cx: &mut Context<Self>) {
        if self.list_mode == ListMode::Search {
            self.reset_search(cx);
        }
        self.list_mode = ListMode::Mail;
    }

    /// Switch the list panel mode.  Switching to [`ListMode::Mail`] also
    /// resets the detail pane to the reader.
    pub(crate) fn set_list_mode(&mut self, list_mode: ListMode, cx: &mut Context<Self>) {
        if list_mode != self.list_mode {
            self.list_selection = ListSelection::default();
            if self.list_mode == ListMode::Search {
                self.reset_search(cx);
            }
        }
        self.list_mode = list_mode;
        // The Outbox shows its selected message beside it; the mail list
        // shows the reader.
        match list_mode {
            ListMode::Mail => self.detail_mode = DetailMode::Reader,
            ListMode::Outbox => self.detail_mode = DetailMode::Outbox,
            ListMode::Search if self.detail_mode == DetailMode::Outbox => {
                self.detail_mode = DetailMode::Reader;
            }
            ListMode::Search | ListMode::Drafts => {}
        }
        cx.notify();
    }

    /// Fetches the bodies of the selected thread's un-hydrated messages on
    /// demand; the reader shows the preview until the body lands.
    ///
    /// When the download fails the reader keeps showing the stored
    /// preview, with a "Couldn't download this message" banner and Retry
    /// above it; the banner says what can fix it by the kind of failure
    /// (#718: the account's keys, signing in again, the connection). When
    /// it stops at its batch budget with messages still to download
    /// (#641), a "More to download" banner says so, with Download More.
    pub(crate) fn hydrate_selected_thread_bodies(&mut self, cx: &mut Context<Self>) {
        let (Some(account_id), Some(thread_id)) =
            (self.selected_account_id, self.selected_thread_id)
        else {
            return;
        };
        let needs_hydration = match self.store.messages_missing_bodies(thread_id) {
            Ok(Some(missing)) => !missing.is_empty(),
            _ => false,
        };
        if !needs_hydration {
            return;
        }

        let service = self.sync_service.clone();
        cx.spawn(async move |this, cx| {
            let outcome = match service
                .download_thread_bodies_and_wait(account_id, thread_id)
                .await
            {
                Ok(download) if download.more_to_download => BodyDownloadOutcome::MoreToDownload,
                Ok(_) => BodyDownloadOutcome::Downloaded,
                Err(error) => {
                    // The banner says what can fix it by the kind of
                    // failure (#718); why it failed (a Proton key that does
                    // not unlock, say) is logged rather than dropped (#704).
                    eprintln!("{}", body_download_failure(thread_id, &error));
                    BodyDownloadOutcome::Failed(zmail_setup::accounts::download_failure(&error))
                }
            };
            let _ = this.update(cx, |view, cx| {
                view.body_download_finished(thread_id, outcome, cx)
            });
        })
        .detach();
    }

    /// A body download for `thread_id` finished: the reader shows the
    /// bodies, and says when the download failed or left messages to
    /// download.
    pub(crate) fn body_download_finished(
        &mut self,
        thread_id: i64,
        outcome: BodyDownloadOutcome,
        cx: &mut Context<Self>,
    ) {
        let others = |slot: Option<i64>| slot.filter(|id| *id != thread_id);
        self.body_download_failed = self
            .body_download_failed
            .filter(|(failed, _)| *failed != thread_id);
        self.body_download_more = others(self.body_download_more);
        match outcome {
            BodyDownloadOutcome::Downloaded => {}
            BodyDownloadOutcome::MoreToDownload => self.body_download_more = Some(thread_id),
            BodyDownloadOutcome::Failed(failure) => {
                self.body_download_failed = Some((thread_id, failure));
            }
        }
        self.refresh_from_store(cx);
        cx.notify();
    }

    /// The download-failed banner's Retry, and the more-to-download
    /// banner's Download More.
    fn retry_download(
        &mut self,
        action: &crate::actions::RetryDownload,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .body_download_failed
            .is_some_and(|(thread_id, _)| thread_id == action.thread_id)
        {
            self.body_download_failed = None;
        }
        if self.body_download_more == Some(action.thread_id) {
            self.body_download_more = None;
        }
        if self.selected_thread_id == Some(action.thread_id) {
            self.hydrate_selected_thread_bodies(cx);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Sync
    // -----------------------------------------------------------------------

    /// Trigger a sync for the currently-selected account.
    pub(crate) fn sync_selected_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account_id) = self.selected_account_id else {
            self.show_error("Add an account first.", cx);
            return;
        };

        if !self.sync_service.runs_sync() {
            self.show_status(zmail_sync::SYNCS_ELSEWHERE, cx);
            return;
        }
        let account_name = self
            .selected_account()
            .map(|account| account.display_name.clone())
            .unwrap_or_default();
        match self.sync_service.sync_account(account_id) {
            Ok(_) => {
                self.show_status(format!("Syncing {account_name}…"), cx);
                self.refresh_from_store(cx);
                self.schedule_refresh(window, cx);
            }
            Err(error) => self.store_error = Some(error.to_string()),
        }
        cx.notify();
    }

    /// Trigger a sync for all configured accounts.
    pub(crate) fn sync_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sync_service.runs_sync() {
            self.show_status(zmail_sync::SYNCS_ELSEWHERE, cx);
            return;
        }
        match self.sync_service.sync_all() {
            Ok(started) => {
                self.show_status(
                    format!("Syncing {}…", count_noun(started, "account", "accounts")),
                    cx,
                );
                self.refresh_from_store(cx);
                self.schedule_refresh(window, cx);
            }
            Err(error) => self.store_error = Some(error.to_string()),
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Search
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // Compose workflow
    // -----------------------------------------------------------------------

    /// Open the compose pane for a new draft, creating the draft in the store.
    pub(crate) fn open_compose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.compose_new(MailtoDraft::default(), window, cx);
    }

    /// Opens a compose window on a new draft filled from a `mailto:` link
    /// (#457), from the account the window shows, else the first one, and
    /// that account's primary identity. The link came from the system, a
    /// second launch or a message, and was parsed by
    /// [`zmail_security::mailto::parse_mailto`].
    pub(crate) fn compose_mailto(
        &mut self,
        mailto: MailtoDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_account_id.is_none()
            && let Some(first) = self.accounts.first().map(|account| account.id)
        {
            self.select_account(first, cx);
        }
        self.compose_new(mailto, window, cx);
    }

    /// Why a `mailto:` link can't open now, if it can't (#640): there is
    /// no account to write from, or, for a link that waited for one, the
    /// first-run setup or the Add Account window is still adding it.
    pub(crate) fn mailto_waits(
        &self,
        waited_for_account: bool,
        cx: &App,
    ) -> Option<crate::open_urls::MailtoWait> {
        use crate::open_urls::MailtoWait;
        if self.accounts.is_empty() {
            return Some(MailtoWait::Account);
        }
        let setting_up = self.onboarding.is_some()
            || (waited_for_account && crate::account_setup::add_account_window_is_open(cx));
        setting_up.then_some(MailtoWait::Setup)
    }

    /// Says on the account setup that a `mailto:` link waits for it: on
    /// the first-run onboarding, else in the Add Account window.
    pub(crate) fn say_mailto_waits(&mut self, cx: &mut Context<Self>) {
        let notice: gpui::SharedString = MAILTO_WAITS.into();
        match &self.onboarding {
            Some((onboarding, _)) => {
                onboarding.update(cx, |onboarding, cx| onboarding.set_notice(Some(notice), cx));
            }
            None => open_add_account_with_notice(Some(notice), cx),
        }
    }

    /// Events from the reader pane.
    fn on_reader_event(
        &mut self,
        _: &Entity<ReaderView>,
        event: &ReaderEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ReaderEvent::Mailto(Some(mailto)) => self.compose_mailto(mailto.clone(), window, cx),
            ReaderEvent::Mailto(None) => self.show_error(
                "This email link can't be used: an address in it holds a control character.",
                cx,
            ),
            ReaderEvent::UnsubscribeOneClick { message_id, url } => {
                self.send_unsubscribe(*message_id, url.clone(), cx);
            }
            ReaderEvent::UnsubscribeByEmail { message_id, draft } => {
                self.compose_unsubscribe(*message_id, draft, window, cx);
            }
        }
    }

    /// Sends the one-click unsubscribe request the user confirmed in the
    /// reader (#138) through the sync service, and shows its result in
    /// the confirmation, or in a toast when that was closed meanwhile.
    fn send_unsubscribe(&mut self, message_id: i64, url: url::Url, cx: &mut Context<Self>) {
        let service = self.sync_service.clone();
        cx.spawn(async move |this, cx| {
            let outcome = service.unsubscribe_one_click_and_wait(url).await;
            let _ = this.update(cx, |view, cx| {
                let shown = view.reader.update(cx, |reader, cx| {
                    reader.unsubscribe_finished(message_id, outcome.clone(), cx)
                });
                if !shown {
                    let kind = if outcome.succeeded() {
                        ToastKind::Success
                    } else {
                        ToastKind::Error
                    };
                    view.toasts.update(cx, |toasts, cx| {
                        toasts.push(Toast::new(outcome.message()).kind(kind), cx);
                    });
                }
            });
        })
        .detach();
    }

    /// Opens the unsubscribe email for message `message_id`'s list in a
    /// compose window (#138): a new message from the identity the list
    /// wrote to, for the user to read and send. Nothing is sent here.
    fn compose_unsubscribe(
        &mut self,
        message_id: i64,
        draft: &MailtoDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self.selected_thread_view() else {
            return;
        };
        let (Some(message), Some(to)) = (
            thread
                .messages
                .iter()
                .find(|message| message.id == message_id),
            draft.to.first(),
        ) else {
            return;
        };
        let start =
            reply::unsubscribe_email(message, to, &draft.subject, &draft.body, &self.identities);
        match self.create_thread_draft(start, cx) {
            Ok(draft_id) => {
                self.open_draft_in_window(draft_id, false, window, cx);
                self.refresh_from_store(cx);
            }
            Err(error) => self.show_error(error.to_string(), cx),
        }
        cx.notify();
    }

    /// The Message menu's Unsubscribe…: the reader asks about the newest
    /// message of the conversation that offers it.
    fn unsubscribe(&mut self, _: &Unsubscribe, window: &mut Window, cx: &mut Context<Self>) {
        self.reader
            .update(cx, |reader, cx| reader.unsubscribe_newest(window, cx));
    }

    /// Creates a draft with `fields` on the selected account and opens it
    /// in a compose window.
    fn compose_new(&mut self, fields: MailtoDraft, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account_id) = self.selected_account_id else {
            // With no account the onboarding is already showing.
            if self.onboarding.is_none() {
                open_add_account_with_notice(
                    Some(
                        "Add a mail account first. You can write messages once it is set up."
                            .into(),
                    ),
                    cx,
                );
            }
            return;
        };
        let Some(identity) = self
            .identities
            .iter()
            .find(|identity| identity.is_primary)
            .or_else(|| self.identities.first())
            .cloned()
        else {
            self.show_error(
                "This account has no sending identity. Add one in the account settings.",
                cx,
            );
            return;
        };

        let MailtoDraft {
            to,
            cc,
            bcc,
            subject,
            body,
        } = fields;
        let draft = NewDraft {
            account_id,
            identity_id: identity.id,
            to,
            cc,
            bcc,
            subject,
            body,
            threading: Default::default(),
        };
        match self
            .mail_actions
            .update(cx, |actions, cx| actions.create_draft(&draft, cx))
        {
            Ok(draft_id) => {
                self.open_draft_in_window(draft_id, false, window, cx);
                self.refresh_from_store(cx);
            }
            Err(error) => self.store_error = Some(error.to_string()),
        }
        cx.notify();
    }

    /// Creates an empty draft and opens it in the compose pane, as the
    /// drafts list does, for tests of the pane.
    #[cfg(test)]
    pub(crate) fn open_compose_in_pane_for_test(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> i64 {
        let identity = self
            .identities
            .iter()
            .find(|identity| identity.is_primary)
            .or_else(|| self.identities.first())
            .cloned()
            .expect("an identity");
        let account_id = self.selected_account_id.expect("an account");
        let draft_id = self
            .mail_actions
            .update(cx, |actions, cx| {
                actions.create_draft(
                    &NewDraft {
                        account_id,
                        identity_id: identity.id,
                        to: Vec::new(),
                        cc: Vec::new(),
                        bcc: Vec::new(),
                        subject: String::new(),
                        body: String::new(),
                        threading: Default::default(),
                    },
                    cx,
                )
            })
            .expect("the draft is created");
        self.open_draft(draft_id, window, cx);
        draft_id
    }

    /// The compose window editing `draft_id`, if one is open.
    pub(crate) fn compose_window(
        &mut self,
        draft_id: i64,
        cx: &mut App,
    ) -> Option<gpui::WindowHandle<ComposeWindow>> {
        let (handle, _) = self.compose_windows.get(&draft_id)?;
        let handle = *handle;
        if handle.update(cx, |_, _, _| ()).is_ok() {
            Some(handle)
        } else {
            self.compose_windows.remove(&draft_id);
            None
        }
    }

    /// Opens `draft_id` in a compose window of its own, or brings its window
    /// forward when it already has one. Focus goes to To, or to the start
    /// of the body when `focus_body` is set.
    pub(crate) fn open_draft_in_window(
        &mut self,
        draft_id: i64,
        focus_body: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(handle) = self.compose_window(draft_id, cx) {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            return;
        }
        // A draft is edited in one place: the pane and the inline reply let
        // go of it first.
        self.release_draft(draft_id, cx);
        let in_pane = self.compose.read(cx).draft_id() == Some(draft_id);
        if in_pane {
            self.compose
                .update(cx, |compose, cx| compose.show_in_window(draft_id, cx));
        }
        let opened = ComposeWindow::open(
            draft_id,
            focus_body,
            self.store.clone(),
            self.sync_service.clone(),
            self.mail_actions.clone(),
            cx,
        )
        .and_then(|handle| {
            let root = handle.entity(cx)?;
            let compose = root.read(cx).compose().clone();
            Ok((handle, root, compose))
        });
        match opened {
            Ok((handle, root, compose)) => {
                let subscriptions = [
                    cx.subscribe(&compose, |this, _, event: &ComposeEvent, cx| {
                        this.on_window_compose_event(event, cx)
                    }),
                    // The window closed: the pane may edit the draft again,
                    // unless it went with the window (discarded, or empty).
                    cx.observe_release_in(&root, window, move |this, _, window, cx| {
                        this.compose_windows.remove(&draft_id);
                        this.say_draft_kept(draft_id, cx);
                        if this.compose.read(cx).showing_in_window() == Some(draft_id) {
                            if matches!(this.store.draft_detail(draft_id), Ok(Some(_))) {
                                this.open_draft(draft_id, window, cx);
                            } else {
                                this.compose
                                    .update(cx, |compose, cx| compose.close_draft(cx));
                            }
                        }
                        this.refresh_from_store(cx);
                        cx.notify();
                    }),
                ];
                self.compose_windows
                    .insert(draft_id, (handle, subscriptions));
            }
            Err(error) => self.show_error(error.to_string(), cx),
        }
    }

    /// Events from a compose window's editor. Its status and errors show in
    /// that window; once the draft is queued (and the window closes), the
    /// Undo Send toast shows here.
    fn on_window_compose_event(&mut self, event: &ComposeEvent, cx: &mut Context<Self>) {
        match *event {
            ComposeEvent::Queued {
                draft_id,
                job_id,
                undo_delay,
                send_at,
                ..
            } => {
                self.show_queued_toast(draft_id, job_id, undo_delay, send_at, ReopenIn::Window, cx);
                self.refresh_from_store(cx);
                cx.notify();
            }
            ComposeEvent::Discarded { .. } => self.draft_discarded(cx),
            _ => {}
        }
    }

    /// A compose window closed with its draft still being written (not
    /// sent, nor gone): with the window gone, the main window says where
    /// the draft is.
    fn say_draft_kept(&mut self, draft_id: i64, cx: &mut Context<Self>) {
        if let Ok(Some(draft)) = self.store.draft_detail(draft_id)
            && matches!(
                draft.state,
                zmail_core::DraftState::Editing | zmail_core::DraftState::Failed
            )
        {
            self.toasts.update(cx, |toasts, cx| {
                toasts.push(Toast::new("Draft saved to Drafts"), cx);
            });
        }
    }

    /// Says a draft was discarded and lists the drafts without it.
    fn draft_discarded(&mut self, cx: &mut Context<Self>) {
        self.toasts.update(cx, |toasts, cx| {
            toasts.push(Toast::new("Draft discarded"), cx);
        });
        self.refresh_from_store(cx);
        cx.notify();
    }

    /// Delete in Drafts: discards the selected draft where it is open,
    /// after asking (see [`ComposeView::request_discard`]).
    fn discard_selected_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft_id) = self.selected_draft_id else {
            return;
        };
        if let Some(handle) = self.compose_window(draft_id, cx) {
            let _ = handle.update(cx, |root, window, cx| {
                window.activate_window();
                root.compose()
                    .update(cx, |compose, cx| compose.request_discard(window, cx));
            });
            return;
        }
        if self.compose.read(cx).draft_id() != Some(draft_id) {
            self.open_draft(draft_id, window, cx);
        }
        self.compose
            .update(cx, |compose, cx| compose.request_discard(window, cx));
    }

    /// The toast for a message waiting out its undo-send window, with
    /// Undo. It stays exactly as long as the window, so Undo is offered
    /// until the message leaves. With no window, a plain status says the
    /// message is on its way.
    pub(crate) fn show_undo_send_toast(
        &mut self,
        draft_id: i64,
        job_id: i64,
        undo_delay: Duration,
        reopen: ReopenIn,
        cx: &mut Context<Self>,
    ) {
        if undo_delay.is_zero() {
            self.show_status("Message queued for sending.".to_owned(), cx);
            return;
        }
        let workspace = cx.entity().downgrade();
        let toast =
            Toast::new("Sending message…")
                .duration(undo_delay)
                .on_undo(move |window, cx| {
                    // The toast host is mid-update while this runs; undo once
                    // it is done, in the main window.
                    let workspace = workspace.clone();
                    let main_window = window.window_handle();
                    cx.defer(move |cx| {
                        let _ = main_window.update(cx, |_, window, cx| {
                            workspace.update(cx, |this, cx| {
                                this.undo_send(draft_id, job_id, reopen, window, cx)
                            })
                        });
                    });
                });
        self.toasts.update(cx, |toasts, cx| {
            toasts.push(toast, cx);
        });
    }

    /// Undo Send: takes the message back and reopens its draft where it
    /// was written.
    pub(crate) fn undo_send(
        &mut self,
        draft_id: i64,
        job_id: i64,
        reopen: ReopenIn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self
            .mail_actions
            .update(cx, |actions, cx| actions.cancel_send(job_id, draft_id, cx))
        {
            Ok(true) => {
                match reopen {
                    // A reply goes back below its conversation if that is
                    // still the one showing, else into a window.
                    ReopenIn::Reply(thread_id) if self.selected_thread_id == Some(thread_id) => {
                        self.open_inline_reply(thread_id, draft_id, window, cx);
                    }
                    ReopenIn::Window | ReopenIn::Reply(_) => {
                        self.open_draft_in_window(draft_id, false, window, cx);
                    }
                    ReopenIn::Pane => {
                        self.open_draft(draft_id, window, cx);
                        self.compose
                            .update(cx, |compose, cx| compose.focus_pane(window, cx));
                    }
                }
                self.toasts.update(cx, |toasts, cx| {
                    toasts.push(Toast::new("Sending undone"), cx);
                });
            }
            Ok(false) => self.toasts.update(cx, |toasts, cx| {
                toasts.push(
                    Toast::new("Too late to undo: the message has started sending.")
                        .kind(ToastKind::Error),
                    cx,
                );
            }),
            Err(error) => self.show_error(plain_error(&error), cx),
        }
    }

    /// Open a reply or reply-all draft for the selected thread.
    /// Opens a reply draft to the selected thread's message `message_id`,
    /// or to its latest message.
    pub(crate) fn reply_to_selected_thread(
        &mut self,
        reply_all: bool,
        message_id: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self.selected_thread_view() else {
            self.store_error
                .get_or_insert_with(|| "Open a conversation first.".to_owned());
            cx.notify();
            return;
        };

        match self.create_reply_draft(&thread, message_id, reply_all, cx) {
            Ok(draft_id) => {
                // The reply opens below the conversation, in the reader.
                self.detail_mode = DetailMode::Reader;
                self.single_pane = SinglePane::Detail;
                self.open_inline_reply(thread.id, draft_id, window, cx);
                self.refresh_from_store(cx);
            }
            Err(error) => self.store_error = Some(error.to_string()),
        }
        cx.notify();
    }

    /// Opens `draft_id` as the inline reply below conversation `thread_id`,
    /// with the cursor at the start of the body, above the quoted message.
    /// Only one conversation has an inline reply at a time; opening another
    /// saves the previous one, which stays in Drafts.
    pub(crate) fn open_inline_reply(
        &mut self,
        thread_id: i64,
        draft_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_inline_reply(cx);
        self.release_draft(draft_id, cx);
        let compose = cx.new(|cx| {
            ComposeView::new(
                self.store.clone(),
                self.sync_service.clone(),
                self.mail_actions.clone(),
                Presentation::Inline,
                cx,
            )
        });
        let loaded = compose.update(cx, |compose, cx| {
            let loaded = compose.load_draft(draft_id, window, cx);
            compose.focus_body_start(window, cx);
            loaded
        });
        if let Err(error) = loaded {
            self.show_error(error.to_string(), cx);
            return;
        }
        let subscription = cx.subscribe_in(&compose, window, move |this, _, event, window, cx| {
            this.on_inline_reply_event(thread_id, event, window, cx)
        });
        self.inline_reply = Some(InlineReply {
            thread_id,
            compose,
            _subscription: subscription,
        });
        self.sync_panes(cx);
        self.reader.update(cx, |reader, cx| reader.reveal_reply(cx));
        cx.notify();
    }

    /// Saves and closes the inline reply, if one is open.
    pub(crate) fn close_inline_reply(&mut self, cx: &mut Context<Self>) {
        if let Some(reply) = self.inline_reply.take() {
            reply
                .compose
                .update(cx, |compose, cx| compose.flush_autosave(cx));
            cx.notify();
        }
    }

    /// A draft is edited in one place: before the pane or a window opens
    /// `draft_id`, the inline reply lets go of it.
    fn release_draft(&mut self, draft_id: i64, cx: &mut Context<Self>) {
        if self
            .inline_reply
            .as_ref()
            .is_some_and(|reply| reply.compose.read(cx).draft_id() == Some(draft_id))
        {
            self.close_inline_reply(cx);
        }
    }

    fn on_inline_reply_event(
        &mut self,
        thread_id: i64,
        event: &ComposeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match *event {
            ComposeEvent::Status(ref message) => self.show_status(message.clone(), cx),
            ComposeEvent::Error(ref error) => self.show_error(error, cx),
            ComposeEvent::Queued {
                draft_id,
                job_id,
                undo_delay,
                send_at,
                ..
            } => {
                self.inline_reply = None;
                self.show_queued_toast(
                    draft_id,
                    job_id,
                    undo_delay,
                    send_at,
                    ReopenIn::Reply(thread_id),
                    cx,
                );
                self.refresh_from_store(cx);
                cx.notify();
            }
            // The pop-out button: the reply moves into its own window.
            ComposeEvent::PopOut { draft_id } => {
                self.close_inline_reply(cx);
                self.open_draft_in_window(draft_id, true, window, cx);
            }
            ComposeEvent::ShowWindow { .. } => {}
            ComposeEvent::Discarded { .. } => {
                self.inline_reply = None;
                self.draft_discarded(cx);
                self.focus_pane(Pane::Detail, window, cx);
            }
        }
    }

    /// Open a forward draft for the selected thread.
    pub(crate) fn forward_selected_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.selected_thread_view() else {
            self.store_error
                .get_or_insert_with(|| "Open a conversation first.".to_owned());
            cx.notify();
            return;
        };

        match self.create_forward_draft(&thread, cx) {
            Ok((draft_id, attachments)) => {
                self.open_draft_in_window(draft_id, false, window, cx);
                // Its attachments copy in the background, shown there.
                if let Some(handle) = self.compose_window(draft_id, cx) {
                    let _ = handle.update(cx, |root, _, cx| {
                        root.compose()
                            .update(cx, |compose, cx| compose.attach_received(attachments, cx))
                    });
                }
                self.refresh_from_store(cx);
            }
            Err(error) => self.store_error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn create_reply_draft(
        &self,
        thread: &ThreadView,
        message_id: Option<i64>,
        reply_all: bool,
        cx: &mut Context<Self>,
    ) -> Result<i64> {
        let latest_message = match message_id {
            Some(message_id) => thread
                .messages
                .iter()
                .find(|message| message.id == message_id)
                .context("the message to reply to is no longer in the thread")?,
            None => thread
                .messages
                .last()
                .context("selected thread has no messages to reply to")?,
        };
        let start = reply::reply(
            &thread.subject,
            &thread.mailbox_name,
            latest_message,
            &self.identities,
            reply_all,
            &format_full_date(
                &latest_message.received_at,
                &zmail_core::time::system_zone(),
                self.hour_cycle,
            ),
        )?;
        self.create_thread_draft(start, cx)
    }

    /// Creates a forward draft without its attachments, which come back
    /// with it to be copied in off the UI thread.
    fn create_forward_draft(
        &self,
        thread: &ThreadView,
        cx: &mut Context<Self>,
    ) -> Result<(i64, Vec<zmail_core::ReceivedAttachment>)> {
        let latest_message = thread
            .messages
            .last()
            .context("selected thread has no messages to forward")?;
        let mut start = reply::forward(
            &thread.subject,
            &thread.mailbox_name,
            latest_message,
            &self.identities,
            &format_full_date(
                &latest_message.received_at,
                &zmail_core::time::system_zone(),
                self.hour_cycle,
            ),
        );
        let attachments = std::mem::take(&mut start.attachments);
        Ok((self.create_thread_draft(start, cx)?, attachments))
    }

    /// Creates the draft a reply or forward starts with, from the
    /// identity the message was addressed to. Attachments a forward could
    /// not copy are reported, and the draft opens without them.
    fn create_thread_draft(&self, start: reply::DraftStart, cx: &mut Context<Self>) -> Result<i64> {
        let account_id = self
            .selected_account_id
            .context("Choose an account in the sidebar first.")?;
        let started = self.mail_actions.update(cx, |actions, cx| {
            actions.create_started_draft(account_id, &start, cx)
        })?;
        if let Some(notice) = started.missing_attachments_notice() {
            self.toasts.update(cx, |toasts, cx| {
                toasts.push(Toast::new(notice).kind(ToastKind::Error), cx);
            });
        }
        Ok(started.draft_id)
    }

    /// Sends every failed outbox message again (the sidebar's Retry),
    /// except interrupted sends: they may have gone out, so each waits
    /// for the user to check Sent and retry it from its row.
    pub(crate) fn retry_failed_outbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (interrupted, failed): (Vec<_>, Vec<_>) = self
            .outbox_jobs
            .iter()
            .filter(|job| is_retryable(job.state))
            .partition(|job| {
                job.last_error_message
                    .as_deref()
                    .is_some_and(is_interrupted_send)
            });
        let failed = failed.into_iter().map(|job| job.id).collect::<Vec<_>>();
        if failed.is_empty() {
            if !interrupted.is_empty() {
                self.show_status(
                    "Check your Sent folder first, then retry an interrupted message from \
                     its row in the Outbox."
                        .to_owned(),
                    cx,
                );
            }
            return;
        }
        for job_id in &failed {
            if let Err(error) = self
                .mail_actions
                .update(cx, |actions, cx| actions.retry_outbox_job(*job_id, cx))
            {
                self.store_error = Some(plain_error(&error));
            }
        }
        if let Err(error) = self.sync_service.process_outbox(None) {
            self.show_error(format!("Couldn't start sending: {error:#}"), cx);
        }
        self.show_status(
            format!(
                "{} queued for another send attempt.",
                count_noun(failed.len(), "message", "messages")
            ),
            cx,
        );
        self.refresh_from_store(cx);
        self.schedule_refresh(window, cx);
        cx.notify();
    }

    /// Expands or collapses an account or folder in the sidebar and saves
    /// the tree.
    fn toggle_sidebar_node(&mut self, node: &TreeNode, cx: &mut Context<Self>) {
        fn toggle<T: PartialEq>(list: &mut Vec<T>, value: T) {
            match list.iter().position(|item| *item == value) {
                Some(index) => {
                    list.remove(index);
                }
                None => list.push(value),
            }
        }
        match node {
            TreeNode::Account(account_id) => {
                toggle(&mut self.sidebar_tree.collapsed_accounts, *account_id)
            }
            TreeNode::Folder(folder) => {
                toggle(&mut self.sidebar_tree.collapsed_folders, folder.clone())
            }
        }
        self.persist_sidebar_tree();
        cx.notify();
    }

    /// Retry the currently-selected outbox job.
    pub(crate) fn retry_selected_outbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(job_id) = self.selected_outbox_job_id else {
            self.show_error("Select a message in the outbox first.", cx);
            return;
        };

        match self
            .mail_actions
            .update(cx, |actions, cx| actions.retry_outbox_job(job_id, cx))
        {
            Ok(()) => {
                if let Err(error) = self.sync_service.process_outbox(self.selected_account_id) {
                    self.show_error(format!("Couldn't start sending: {error:#}"), cx);
                }
                self.show_status("Message queued for another send attempt.".to_owned(), cx);
                self.refresh_from_store(cx);
                self.schedule_refresh(window, cx);
            }
            Err(error) => self.store_error = Some(plain_error(&error)),
        }
        cx.notify();
    }

    /// The key change dialog's "Trust the new key for …": record the
    /// trust for that recipient and key only, and send the message again.
    fn trust_new_key(
        &mut self,
        job_id: i64,
        fingerprint: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_outbox_job_id = Some(job_id);
        match self
            .sync_service
            .trust_new_key_and_retry(job_id, fingerprint)
        {
            Ok(()) => {
                self.show_status("New key trusted. Sending the message again.".to_owned(), cx);
                self.refresh_from_store(cx);
                self.schedule_refresh(window, cx);
            }
            Err(error) => self.show_error(plain_error_in_full(&error), cx),
        }
        cx.notify();
    }

    /// "Forget saved keys and send": forget the pins and trusted keys Zmail
    /// saved for that recipient, and send the message again.
    fn forget_saved_keys(
        &mut self,
        job_id: i64,
        recipient: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_outbox_job_id = Some(job_id);
        match self
            .sync_service
            .forget_saved_keys_and_retry(job_id, recipient)
        {
            Ok(()) => {
                self.show_status(
                    "Saved keys forgotten. Sending the message again.".to_owned(),
                    cx,
                );
                self.refresh_from_store(cx);
                self.schedule_refresh(window, cx);
            }
            Err(error) => self.show_error(plain_error_in_full(&error), cx),
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Account setup
    // -----------------------------------------------------------------------

    /// The "Fix…" action on an account whose sync fails: Settings →
    /// Accounts, on that account.
    fn fix_account(&mut self, account_id: i64, cx: &mut Context<Self>) {
        crate::settings::open_account(account_id, cx);
    }

    /// Shows the first-run onboarding in place of the panes.
    fn start_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let onboarding = cx.new(|cx| AccountSetupView::new(true, window, cx));
        let subscription = cx.subscribe_in(&onboarding, window, Self::on_onboarding_event);
        onboarding.update(cx, |onboarding, cx| onboarding.focus_stage(window, cx));
        self.onboarding = Some((onboarding, subscription));
        cx.notify();
    }

    /// An account was added, here or in the Add Account window: show it.
    pub(crate) fn account_added(&mut self, account_id: i64, message: &str, cx: &mut Context<Self>) {
        self.selected_account_id = Some(account_id);
        self.virtual_mailbox = None;
        self.detail_mode = DetailMode::Reader;
        self.list_mail(cx);
        if !message.is_empty() {
            self.show_status(message.to_owned(), cx);
        }
        self.refresh_from_store(cx);
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Conversation commands
    // -----------------------------------------------------------------------

    /// The conversations the commands act on: the selected conversation,
    /// while the reader shows it.
    pub(crate) fn command_thread_ids(&self) -> Vec<i64> {
        if self.list_selection.is_multiple() && self.shows_conversations() {
            return self.list_selection.thread_ids.clone();
        }
        self.command_thread_id().into_iter().collect()
    }

    /// Makes `thread_ids` the multi-row selection (or clears it, given
    /// fewer than two) and reads their flag and unread state.
    fn set_list_selection(&mut self, thread_ids: Vec<i64>, cx: &mut Context<Self>) {
        self.list_selection.thread_ids = if thread_ids.len() > 1 {
            thread_ids
        } else {
            Vec::new()
        };
        self.refresh_list_selection();
        cx.notify();
    }

    /// Drops selected threads that left the list (moved out of the shown
    /// mailbox, or gone) and re-reads the selection's flag and unread
    /// state, as the changes still queued leave them.
    fn refresh_list_selection(&mut self) {
        if self.list_selection.thread_ids.is_empty() {
            self.list_selection = ListSelection::default();
            return;
        }
        let shown = (self.list_mode == ListMode::Mail)
            .then(|| self.mailbox_selection())
            .flatten();
        match self
            .store
            .thread_marks(&self.list_selection.thread_ids, shown.as_ref())
        {
            Ok(mut marks) => {
                self.pending_writes.borrow().patch_marks(
                    &mut marks,
                    shown.as_ref(),
                    &self.all_mailboxes,
                );
                self.apply_list_marks(&marks);
            }
            Err(error) => self.store_error = Some(error.to_string()),
        }
    }

    /// Keeps the selected threads `listed` still has, with their flag and
    /// unread state.
    fn apply_list_marks(&mut self, listed: &[ThreadMarks]) {
        self.list_selection
            .thread_ids
            .retain(|id| listed.iter().any(|mark| mark.id == *id));
        if self.list_selection.thread_ids.len() < 2 {
            self.list_selection = ListSelection::default();
            return;
        }
        self.list_selection.all_flagged = listed.iter().all(|mark| mark.is_flagged);
        self.list_selection.any_unread = listed.iter().any(|mark| mark.is_unread);
        // A cross-account selection (the Unified Inbox) has no one set of
        // folders to move to.
        let account_id = listed[0].account_id;
        self.list_selection.account_id = listed
            .iter()
            .all(|mark| mark.account_id == account_id)
            .then_some(account_id);
    }

    /// Runs a [`MailActions`] change on the conversations the commands act
    /// on. The change is queued, and shows at once
    /// ([`Self::show_queued_write`]); when it takes the selected
    /// conversation out of the list, the row that takes its place is
    /// selected.
    pub(crate) fn change_threads(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut MailActions, &[i64], &mut Context<MailActions>) -> Result<()>,
    ) -> bool {
        let thread_ids = self.command_thread_ids();
        self.change_these_threads(thread_ids, cx, change)
    }

    /// [`Self::change_threads`] on `thread_ids`, for example conversations
    /// dropped on a sidebar folder.
    pub(crate) fn change_these_threads(
        &mut self,
        thread_ids: Vec<i64>,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut MailActions, &[i64], &mut Context<MailActions>) -> Result<()>,
    ) -> bool {
        if thread_ids.is_empty() {
            return false;
        }
        let result = self
            .mail_actions
            .update(cx, |actions, cx| change(actions, &thread_ids, cx));
        match result {
            Ok(()) => true,
            Err(error) => {
                self.show_error(error, cx);
                false
            }
        }
    }

    /// Shows queued change `seq` at once, before the background writer
    /// has written it (#629): the counts, the list's rows, the open
    /// conversation, the search results and the multi-row selection, as
    /// the change leaves them. When the change takes the selected
    /// conversation out of the list, the row that takes its place is
    /// selected (the next one, or the last when it was at the end).
    ///
    /// Nothing here writes the store; the reads it makes (the selection's
    /// marks, a row the list has not cached) are patched with the changes
    /// still queued.
    fn show_queued_write(&mut self, seq: u64, cx: &mut Context<Self>) {
        let Some(write) = self.pending_writes.borrow().write(seq).cloned() else {
            return;
        };
        if write.threads.is_empty() {
            return;
        }
        let shown = self
            .mailbox_selection()
            .filter(|_| self.list_mode == ListMode::Mail);
        // Whether the change takes the open conversation out of the list
        // shown, and if so where it is, before the change takes rows out.
        // Only then: when the list is scrolled away from it, finding its
        // row reads the start of the mailbox (24 ms at 100,000
        // conversations), which the open conversation marked read must
        // not pay for.
        let open_leaves = match (shown.as_ref(), self.selected_thread_id) {
            (Some(shown), Some(thread_id)) => {
                self.pending_writes.borrow().lists(
                    shown,
                    ThreadFilter::All,
                    thread_id,
                    &self.all_mailboxes,
                ) == Some(false)
            }
            _ => false,
        };
        let selected_row = if open_leaves || (shown.is_some() && self.list_selection.is_multiple())
        {
            self.message_list
                .update(cx, |list, cx| list.selected_row_index(cx))
        } else {
            None
        };

        write.patch_mailboxes(&mut self.all_mailboxes);
        write.patch_mailboxes(&mut self.mailboxes);
        if let Some(selection @ MailboxSelection::Virtual(_)) = self.mailbox_selection() {
            write.patch_counts(
                &selection,
                ThreadFilter::All,
                &mut self.virtual_counts,
                &self.all_mailboxes,
            );
        }
        let mut flagged = ThreadCounts {
            total_threads: 0,
            unread_threads: self.flagged_unread,
        };
        write.patch_counts(
            &MailboxSelection::Virtual(VirtualMailbox::Flagged),
            ThreadFilter::All,
            &mut flagged,
            &self.all_mailboxes,
        );
        self.flagged_unread = flagged.unread_threads;
        {
            let pending = self.pending_writes.borrow();
            if let Some(thread) = self.thread_view_cache.as_mut() {
                pending.patch_thread_view(thread);
            }
            pending.patch_search_hits(&mut self.search_results);
        }
        let mailbox = self.list_mailbox();
        self.message_list
            .update(cx, |list, cx| list.show_queued_write(&write, mailbox, cx));

        if self.list_selection.is_multiple() {
            // The selection keeps the rows still listed; once fewer than
            // two are, the next row is selected as usual. A selection the
            // change acted on whole is known from the change: reading
            // its marks again grows with the mailbox (14,000 VM steps for
            // 500 conversations in an Inbox of 1,000, 86,000 in one of
            // 10,000).
            match self.selection_after(&write, shown.as_ref()) {
                Some(marks) => self.apply_list_marks(&marks),
                None => self.refresh_list_selection(),
            }
        }
        if let (Some(row), Some(thread_id)) = (selected_row, self.selected_thread_id)
            && open_leaves
            && !self.list_selection.is_multiple()
        {
            let from_mailbox = self.selected_mailbox_id;
            let next = self.message_list.update(cx, |list, cx| {
                list.row_at(row, cx)
                    .or_else(|| row.checked_sub(1).and_then(|row| list.row_at(row, cx)))
            });
            match &next {
                Some(next) => self.select_thread(next.id, next.mailbox_id, cx),
                None => self.selected_thread_id = None,
            }
            if let Some(mailbox_id) = from_mailbox {
                self.selection_moved_by =
                    Some((seq, thread_id, mailbox_id, next.map(|next| next.id)));
            }
        }
        cx.notify();
    }

    /// The marks of the multi-row selection once `write` lands, when it
    /// acts on every selected conversation; the conversations it takes
    /// out of `shown` are left out.
    fn selection_after(
        &self,
        write: &PendingWrite,
        shown: Option<&MailboxSelection>,
    ) -> Option<Vec<ThreadMarks>> {
        let pending = self.pending_writes.borrow();
        self.list_selection
            .thread_ids
            .iter()
            .filter_map(|&thread_id| {
                let Some(changed) = write
                    .threads
                    .iter()
                    .find(|thread| thread.thread_id == thread_id)
                else {
                    return Some(None);
                };
                let after = pending.after(thread_id).unwrap_or(changed.after);
                let mailbox_id = after.mailbox_id?;
                if let Some(shown) = shown
                    && pending.lists(shown, ThreadFilter::All, thread_id, &self.all_mailboxes)
                        == Some(false)
                {
                    return None;
                }
                Some(Some(ThreadMarks {
                    id: thread_id,
                    account_id: after.account_id,
                    mailbox_id,
                    is_flagged: after.flagged,
                    is_unread: after.unread,
                }))
            })
            .collect()
    }

    /// A queued change has been written (#629). One that failed is taken
    /// back: what the window showed of it goes, the store is read again
    /// for what was saved before the failure, and the error shows, as it
    /// did when changes were written on the UI thread. An undo selects
    /// what it brought back. Once no change waits, the store is read
    /// again in the background for what the changes did beyond what the
    /// window showed.
    fn write_landed(&mut self, landed: &Landed, cx: &mut Context<Self>) {
        let seq = landed.write.seq;
        let moved = self
            .selection_moved_by
            .take_if(|(moved_by, ..)| *moved_by == seq);
        if let Some(error) = &landed.failed {
            if let Some((_, thread_id, mailbox_id, selected)) = moved
                && self.selected_thread_id == selected
                && self.pending_writes.borrow().after(thread_id).is_none()
            {
                self.show_thread(thread_id, mailbox_id, cx);
            }
            self.refresh_from_store(cx);
            self.show_error(error, cx);
        }
        if let Some(undo) = &landed.undo {
            match &undo.entry {
                Some(entry) => self.after_undo(entry, cx),
                None if !undo.from_toast && landed.failed.is_none() => {
                    self.toasts.update(cx, |toasts, cx| {
                        toasts.push(Toast::new("Nothing to undo"), cx)
                    });
                }
                None => {}
            }
        }
        if self.pending_writes.borrow().is_empty() {
            self.refresh_after_writes(cx);
        }
        cx.notify();
    }

    /// The window's own changes: shown when queued, settled when written.
    fn on_write_event(
        &mut self,
        _: &Entity<MailActions>,
        event: &WriteEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            WriteEvent::Queued { seq } => self.show_queued_write(*seq, cx),
            WriteEvent::Landed(landed) => self.write_landed(landed, cx),
        }
    }

    fn archive(&mut self, _: &Archive, _: &mut Window, cx: &mut Context<Self>) {
        self.change_threads(cx, |actions, thread_ids, cx| {
            actions.archive_threads(thread_ids, cx)
        });
    }

    /// Delete: the selected conversations (after asking, when any would
    /// go for good rather than to Trash), in Drafts the selected draft and
    /// in the Outbox the selected message (both after asking).
    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        match self.list_mode {
            ListMode::Drafts => return self.discard_selected_draft(window, cx),
            ListMode::Outbox => {
                return self
                    .outbox_detail
                    .update(cx, |detail, cx| detail.request_delete(window, cx));
            }
            ListMode::Mail | ListMode::Search => {}
        }
        let thread_ids = self.command_thread_ids();
        self.request_delete(thread_ids, window, cx);
    }

    fn toggle_flag(&mut self, _: &ToggleFlag, _: &mut Window, cx: &mut Context<Self>) {
        let flagged = if self.list_selection.is_multiple() {
            self.list_selection.all_flagged
        } else {
            self.selected_thread_view()
                .is_some_and(|thread| thread.is_flagged)
        };
        self.change_threads(cx, |actions, thread_ids, cx| {
            actions.set_threads_flagged(thread_ids, !flagged, cx)
        });
    }

    fn toggle_read(&mut self, _: &ToggleRead, _: &mut Window, cx: &mut Context<Self>) {
        let has_unread = if self.list_selection.is_multiple() {
            self.list_selection.any_unread
        } else {
            self.selected_thread_view()
                .is_some_and(|thread| thread.unread_count > 0)
        };
        self.change_threads(cx, |actions, thread_ids, cx| {
            actions.set_threads_read(thread_ids, has_unread, cx)
        });
    }

    fn move_to_mailbox(&mut self, action: &MoveToMailbox, _: &mut Window, cx: &mut Context<Self>) {
        let mailbox_id = action.mailbox_id;
        let account_id = self.mailbox_account_id(mailbox_id);
        self.change_threads(cx, |actions, thread_ids, cx| {
            actions.move_threads(thread_ids, mailbox_id, account_id, cx)
        });
    }

    /// Shows "N messages from your last session were sent" once jobs queued
    /// before this window opened have been delivered. Jobs that fail or
    /// retry drop out quietly: the Outbox already shows them.
    fn notice_last_session_sends(&mut self, jobs: &[OutboxJobSummary], cx: &mut Context<Self>) {
        if self.last_session_jobs.is_empty() {
            return;
        }
        let mut sent = 0;
        self.last_session_jobs
            .retain(|job_id| match jobs.iter().find(|job| job.id == *job_id) {
                Some(job) if job.state == OutboxJobState::Sent => {
                    sent += 1;
                    false
                }
                Some(job) => matches!(job.state, OutboxJobState::Queued | OutboxJobState::Sending),
                None => false,
            });
        if sent > 0 {
            let message = format!(
                "{} from your last session {} sent",
                count_noun(sent, "message", "messages"),
                if sent == 1 { "was" } else { "were" }
            );
            self.toasts.update(cx, |toasts, cx| {
                toasts.push(Toast::new(message), cx);
            });
        }
    }

    /// Secondary+Z: reverses the latest mail change, once the changes
    /// queued before it have landed ([`Self::write_landed`] says what it
    /// undid).
    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        self.mail_actions.update(cx, |actions, cx| actions.undo(cx));
    }

    /// The Undo button on the toast for change `id`.
    fn undo_from_toast(&mut self, id: UndoId, cx: &mut Context<Self>) {
        self.mail_actions
            .update(cx, |actions, cx| actions.undo_entry(id, cx));
    }

    /// Selects the first conversation the undo brought back into the shown
    /// mailbox, and says what was undone.
    ///
    /// A virtual mailbox selects the first conversation the undo put back
    /// into it, in whichever mailbox of whichever account it now is.
    fn after_undo(&mut self, entry: &UndoEntry, cx: &mut Context<Self>) {
        let restored = match self.mailbox_selection() {
            _ if self.list_mode != ListMode::Mail => None,
            Some(MailboxSelection::Mailbox { mailbox_id, .. }) => entry
                .restores_into(mailbox_id)
                .next()
                .map(|thread_id| (thread_id, mailbox_id)),
            Some(selection @ MailboxSelection::Virtual(_)) => entry
                .thread_ids()
                .filter(|thread_id| {
                    self.store
                        .selection_contains(&selection, *thread_id)
                        .unwrap_or(false)
                })
                .find_map(|thread_id| {
                    let thread = self.store.thread_state(thread_id).ok().flatten()?;
                    Some((thread_id, thread.mailbox_id))
                }),
            None => None,
        };
        if let Some((thread_id, mailbox_id)) = restored {
            self.show_thread(thread_id, mailbox_id, cx);
        }
        let message = format!("Undone: {}", entry.label);
        self.toasts
            .update(cx, |toasts, cx| toasts.push(Toast::new(message), cx));
    }

    /// Shows the toast for a recorded mail change, with Undo when it can
    /// be undone. Only the latest change offers Undo, so the toast before
    /// it closes.
    fn show_undo_toast(&mut self, id: UndoId, label: &str, can_undo: bool, cx: &mut Context<Self>) {
        if let Some((toast_id, _)) = self.undo_toast.take() {
            self.toasts
                .update(cx, |toasts, cx| toasts.dismiss(toast_id, cx));
        }
        let mut toast = Toast::new(label.to_owned()).kind(ToastKind::Success);
        if can_undo {
            let workspace = cx.entity().downgrade();
            toast = toast.on_undo(move |_, cx| {
                // The toast host is mid-update while this runs; undo once
                // it is done.
                let workspace = workspace.clone();
                cx.defer(move |cx| {
                    let _ = workspace.update(cx, |this, cx| this.undo_from_toast(id, cx));
                });
            });
        }
        let toast_id = self.toasts.update(cx, |toasts, cx| toasts.push(toast, cx));
        self.undo_toast = can_undo.then_some((toast_id, id));
    }

    fn reply(&mut self, _: &Reply, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_thread_id().is_some() {
            self.reply_to_selected_thread(false, None, window, cx);
        }
    }

    fn reply_to_message(
        &mut self,
        action: &ReplyToMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.command_thread_id().is_some() {
            self.reply_to_selected_thread(false, Some(action.message_id), window, cx);
        }
    }

    fn reply_all(&mut self, _: &ReplyAll, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_thread_id().is_some() {
            self.reply_to_selected_thread(true, None, window, cx);
        }
    }

    fn forward(&mut self, _: &Forward, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_thread_id().is_some() {
            self.forward_selected_thread(window, cx);
        }
    }

    fn save_attachments(&mut self, _: &SaveAttachments, _: &mut Window, cx: &mut Context<Self>) {
        if self.command_thread_id().is_some() {
            self.save_all_attachments(None, cx);
        }
    }

    /// "Looks safe" on a sender-safety banner: hides it for that message.
    fn dismiss_sender_warning(
        &mut self,
        action: &DismissSenderWarning,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.store.dismiss_sender_warning(action.message_id) {
            Ok(_) => {
                self.refresh_from_store(cx);
                cx.notify();
            }
            Err(error) => self.show_error(format!("{error:#}"), cx),
        }
    }

    /// "Load remote content" on a message's banner: allowed for that
    /// message until Zmail quits. The text view still loads nothing; HTML
    /// renderers read the choice (ADR 0006).
    fn load_remote_content(
        &mut self,
        action: &LoadRemoteContent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remote_content_messages.insert(action.message_id);
        self.sync_panes(cx);
        cx.notify();
    }

    /// "Always for this sender": stored for the message's sender on its
    /// account.
    fn always_load_remote_content(
        &mut self,
        action: &AlwaysLoadRemoteContent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_sender_remote_content(action.message_id, true, cx);
    }

    /// "Block" on an always-allowed sender's banner: undoes "Always for
    /// this sender", and any "Load remote content" for the message.
    fn block_remote_content(
        &mut self,
        action: &BlockRemoteContent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remote_content_messages.remove(&action.message_id);
        self.set_sender_remote_content(action.message_id, false, cx);
    }

    fn set_sender_remote_content(
        &mut self,
        message_id: i64,
        allowed: bool,
        cx: &mut Context<Self>,
    ) {
        match self
            .store
            .set_remote_content_for_message_sender(message_id, allowed)
        {
            Ok(_) => {
                self.refresh_from_store(cx);
                cx.notify();
            }
            Err(error) => self.show_error(format!("{error:#}"), cx),
        }
    }

    // -----------------------------------------------------------------------
    // Workspace commands
    // -----------------------------------------------------------------------

    fn new_message(&mut self, _: &NewMessage, window: &mut Window, cx: &mut Context<Self>) {
        self.open_compose(window, cx);
    }

    fn add_account(&mut self, _: &AddAccount, window: &mut Window, cx: &mut Context<Self>) {
        match &self.onboarding {
            // The first-run onboarding already is the add-account flow.
            Some((onboarding, _)) => onboarding.update(cx, |onboarding, cx| {
                onboarding.focus_stage(window, cx);
            }),
            None => open_add_account(cx),
        }
    }

    fn show_mail(&mut self, _: &ShowMail, window: &mut Window, cx: &mut Context<Self>) {
        self.set_list_mode(ListMode::Mail, cx);
        self.focus_pane(Pane::MessageList, window, cx);
    }

    /// Shows the Unified Inbox when there are several accounts, else the
    /// account's Inbox (the Gmail keymap's g i).
    fn go_to_inbox(&mut self, _: &GoToInbox, window: &mut Window, cx: &mut Context<Self>) {
        if self.accounts.len() > 1 {
            self.select_virtual_mailbox(VirtualMailbox::Unified(MailboxRole::Inbox), cx);
        } else {
            let account_id = self
                .selected_account_id
                .or_else(|| self.accounts.first().map(|account| account.id));
            let Some(inbox) = self.all_mailboxes.iter().find(|mailbox| {
                Some(mailbox.account_id) == account_id && mailbox.role == Some(MailboxRole::Inbox)
            }) else {
                return;
            };
            self.select_mailbox(inbox.id, cx);
        }
        self.focus_pane(Pane::MessageList, window, cx);
    }

    /// The next and previous row reach here only from the reader (the
    /// list and sidebar handle their own): move through the list behind
    /// the open conversation.
    fn select_next_conversation(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.message_list
            .update(cx, |list, cx| list.select_adjacent(true, cx));
    }

    fn select_previous_conversation(
        &mut self,
        _: &SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.message_list
            .update(cx, |list, cx| list.select_adjacent(false, cx));
    }

    fn show_drafts(&mut self, _: &ShowDrafts, window: &mut Window, cx: &mut Context<Self>) {
        self.show_drafts_list(cx);
        self.focus_pane(Pane::MessageList, window, cx);
    }

    /// Lists the drafts, with the selected one in the compose pane.
    fn show_drafts_list(&mut self, cx: &mut Context<Self>) {
        self.set_list_mode(ListMode::Drafts, cx);
        self.detail_mode = DetailMode::Compose;
    }

    fn show_outbox(&mut self, _: &ShowOutbox, window: &mut Window, cx: &mut Context<Self>) {
        self.set_list_mode(ListMode::Outbox, cx);
        self.focus_pane(Pane::MessageList, window, cx);
    }

    fn retry_outbox(&mut self, _: &RetryOutbox, window: &mut Window, cx: &mut Context<Self>) {
        self.retry_selected_outbox(window, cx);
    }

    /// Focuses the search field with its text selected, so typing
    /// replaces it.
    fn focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.search_query.update(cx, |input, cx| {
            input.select_range(0..input.text().len(), cx);
            input.focus(window, cx);
        });
    }

    /// Down in the search field moves into the results. Other single-line
    /// fields pass Down on, so it only reaches here from them unhandled.
    fn search_field_down(
        &mut self,
        _: &components::text_input::Down,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search_query.focus_handle(cx).is_focused(window) {
            self.search_into_results(window, cx);
        } else {
            cx.propagate();
        }
    }

    fn sync_account_action(
        &mut self,
        _: &SyncAccount,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_selected_account(window, cx);
    }

    fn sync_all_action(&mut self, _: &SyncAll, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_all(window, cx);
    }

    /// Escape: closes the topmost thing in the way, one per press.
    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .search_query
            .focus_handle(cx)
            .contains_focused(window, cx)
        {
            // Escape in the search field clears it and leaves search.
            self.end_search(cx);
            self.focus_pane(Pane::MessageList, window, cx);
        } else if self.sidebar_overlay_open {
            self.close_sidebar_overlay(window, cx);
        } else if self.list_selection.is_multiple() {
            self.set_list_selection(Vec::new(), cx);
            if let Some((thread_id, mailbox_id)) = self
                .selected_thread_id
                .zip(self.selected_mailbox_id)
                .filter(|_| self.list_mode == ListMode::Mail)
            {
                self.show_thread(thread_id, mailbox_id, cx);
            }
        } else if self.store_error.is_some() {
            self.dismiss_error(cx);
        } else if self.status_message.is_some() {
            self.status_message = None;
            cx.notify();
        } else if self.go_back_to_list(window, cx) {
        } else if self.focus_is_away_from_the_list(window, cx) {
            // From a button in a pane, the sidebar or the reader: back to
            // the list, where the arrows move through the conversations.
            self.focus_pane(Pane::MessageList, window, cx);
        } else if matches!(self.list_mode, ListMode::Search) {
            self.end_search(cx);
        }
    }

    // -----------------------------------------------------------------------
    // Pane focus
    // -----------------------------------------------------------------------

    /// Whether keyboard focus is on a control in the message list, or in
    /// the sidebar or the reader: where Escape takes it back to the list.
    /// Compose keeps Escape for itself.
    fn focus_is_away_from_the_list(&self, window: &Window, cx: &App) -> bool {
        match self.focused_pane(window, cx) {
            Some(Pane::MessageList) => !self.message_list.focus_handle(cx).is_focused(window),
            Some(Pane::Sidebar) => true,
            Some(Pane::Detail) => matches!(self.detail_mode, DetailMode::Reader),
            None => false,
        }
    }

    /// The focus handle of whichever pane the detail area shows.
    fn detail_focus_handle(&self, cx: &App) -> FocusHandle {
        match self.detail_mode {
            DetailMode::Reader => self.reader.focus_handle(cx),
            DetailMode::Compose => self.compose.focus_handle(cx),
            DetailMode::Outbox => self.outbox_detail.focus_handle(cx),
        }
    }

    /// The pane that holds keyboard focus, if any (the search field and
    /// the window root are not panes).
    pub(crate) fn focused_pane(&self, window: &Window, cx: &App) -> Option<Pane> {
        if self.sidebar.focus_handle(cx).contains_focused(window, cx) {
            Some(Pane::Sidebar)
        } else if self
            .message_list
            .focus_handle(cx)
            .contains_focused(window, cx)
        {
            Some(Pane::MessageList)
        } else if self.detail_focus_handle(cx).contains_focused(window, cx) {
            Some(Pane::Detail)
        } else {
            None
        }
    }

    /// Moves keyboard focus into a pane. Compose and account setup focus
    /// their first field, so typing works straight away.
    ///
    /// Panes the layout is not showing come into view: the sidebar opens
    /// as an overlay, and the single-pane layout switches to the pane.
    pub(crate) fn focus_pane(&mut self, pane: Pane, window: &mut Window, cx: &mut Context<Self>) {
        if pane == Pane::Sidebar {
            self.sidebar_overlay_open = self.pane_layout().sidebar.is_none();
        } else {
            self.sidebar_overlay_open = false;
            self.single_pane = if pane == Pane::Detail {
                SinglePane::Detail
            } else {
                SinglePane::List
            };
        }
        match pane {
            Pane::Sidebar => window.focus(&self.sidebar.focus_handle(cx), cx),
            Pane::MessageList => window.focus(&self.message_list.focus_handle(cx), cx),
            Pane::Detail => match self.detail_mode {
                DetailMode::Reader => window.focus(&self.reader.focus_handle(cx), cx),
                DetailMode::Compose => self
                    .compose
                    .update(cx, |compose, cx| compose.focus_pane(window, cx)),
                DetailMode::Outbox => window.focus(&self.outbox_detail.focus_handle(cx), cx),
            },
        }
        cx.notify();
    }

    fn cycle_pane(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let next = match self.focused_pane(window, cx) {
            Some(pane) => pane.step(forward),
            None if forward => Pane::Sidebar,
            None => Pane::Detail,
        };
        self.focus_pane(next, window, cx);
    }

    /// The focus handle of `pane` itself: where its arrow keys work.
    fn pane_focus_handle(&self, pane: Pane, cx: &App) -> FocusHandle {
        match pane {
            Pane::Sidebar => self.sidebar.focus_handle(cx),
            Pane::MessageList => self.message_list.focus_handle(cx),
            Pane::Detail => self.detail_focus_handle(cx),
        }
    }

    /// Tab and Shift+Tab: the next or previous control (a button, a
    /// toggle, a link) in the focused pane, in the order they are drawn.
    /// After the last control focus comes back to the pane itself, and
    /// before the first it goes to the last, so Tab never leaves the
    /// pane; F6 and Ctrl+Tab move between panes. With no pane focused
    /// (the toolbar), Tab walks the whole window.
    fn step_control(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.focused_pane(window, cx) else {
            if forward {
                window.focus_next(cx);
            } else {
                window.focus_prev(cx);
            }
            return;
        };
        let pane_focus = self.pane_focus_handle(pane, cx);
        if forward {
            window.focus_next(cx);
            if !pane_focus.contains_focused(window, cx) {
                window.focus(&pane_focus, cx);
            }
        } else if pane_focus.is_focused(window) {
            let last = last_control_in(&pane_focus, window, cx);
            window.focus(&last.unwrap_or(pane_focus), cx);
        } else {
            window.focus_prev(cx);
            if !pane_focus.contains_focused(window, cx) {
                window.focus(&pane_focus, cx);
            }
        }
        cx.notify();
    }

    fn focus_next_control(
        &mut self,
        _: &FocusNextControl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_control(true, window, cx);
    }

    fn focus_previous_control(
        &mut self,
        _: &FocusPreviousControl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_control(false, window, cx);
    }

    fn focus_next_pane(&mut self, _: &FocusNextPane, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_pane(true, window, cx);
    }

    fn focus_previous_pane(
        &mut self,
        _: &FocusPreviousPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_pane(false, window, cx);
    }

    // -----------------------------------------------------------------------
    // Pane events
    // -----------------------------------------------------------------------

    fn on_mail_event(
        &mut self,
        _: &Entity<MailActions>,
        event: &MailEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // Autosave fires on every keystroke; the drafts list catches up
            // a moment later.
            MailEvent::DraftSaved { .. } => self.schedule_refresh(window, cx),
            MailEvent::UndoRecorded {
                id,
                label,
                can_undo,
            } => self.show_undo_toast(*id, label, *can_undo, cx),
            MailEvent::Undone { id, .. } => {
                if let Some((toast_id, _)) = self.undo_toast.take_if(|(_, undo)| undo == id) {
                    self.toasts
                        .update(cx, |toasts, cx| toasts.dismiss(toast_id, cx));
                }
            }
            // A conversation change shows when it is queued and is read
            // again once the queue has landed (`write_landed`, #629).
            MailEvent::ThreadMoved { .. }
            | MailEvent::ThreadDestroyed { .. }
            | MailEvent::ThreadFlagChanged { .. }
            | MailEvent::ThreadReadChanged { .. }
            | MailEvent::ThreadSnoozed { .. }
            | MailEvent::ReminderChanged { .. } => {}
            MailEvent::DraftCreated { .. }
            | MailEvent::DraftAttachmentsChanged { .. }
            | MailEvent::DraftDeleted { .. }
            | MailEvent::OutboxJobRetried { .. }
            | MailEvent::SendRescheduled { .. }
            | MailEvent::SendCancelled { .. } => {
                // A change to many threads emits an event for each; the
                // store is read once, after the last.
                if !self.mail_refresh_queued {
                    self.mail_refresh_queued = true;
                    cx.defer_in(window, |this, _, cx| {
                        this.mail_refresh_queued = false;
                        this.refresh_from_store(cx);
                        cx.notify();
                    });
                }
            }
        }
    }

    fn on_sidebar_event(
        &mut self,
        _: &Entity<SidebarView>,
        event: &SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match *event {
            SidebarEvent::SelectMailbox(mailbox_id) => self.select_mailbox(mailbox_id, cx),
            SidebarEvent::SelectVirtual(virtual_mailbox) => {
                self.select_virtual_mailbox(virtual_mailbox, cx)
            }
            SidebarEvent::ShowDrafts => self.show_drafts_list(cx),
            SidebarEvent::ShowOutbox => self.set_list_mode(ListMode::Outbox, cx),
            SidebarEvent::RetryOutbox => self.retry_failed_outbox(window, cx),
            SidebarEvent::ToggleCollapsed(ref node) => self.toggle_sidebar_node(node, cx),
            SidebarEvent::FixAccount(account_id) => self.fix_account(account_id, cx),
            // A drop is an ordinary, undoable move.
            SidebarEvent::DropThreads {
                ref thread_ids,
                mailbox_id,
            } => {
                let account_id = self.mailbox_account_id(mailbox_id);
                self.change_these_threads(thread_ids.clone(), cx, |actions, thread_ids, cx| {
                    actions.move_threads(thread_ids, mailbox_id, account_id, cx)
                });
            }
            SidebarEvent::Activate => self.focus_pane(Pane::MessageList, window, cx),
            // Picking a view in the overlay closes it.
            SidebarEvent::RowClicked => {
                if self.sidebar_overlay_open {
                    self.focus_pane(Pane::MessageList, window, cx);
                }
            }
        }
    }

    fn on_message_list_event(
        &mut self,
        _: &Entity<MessageListView>,
        event: &MessageListEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            MessageListEvent::OpenThread {
                thread_id,
                mailbox_id,
            } => {
                self.list_selection = ListSelection::default();
                self.select_thread(*thread_id, *mailbox_id, cx);
            }
            MessageListEvent::SelectThreads {
                thread_ids,
                thread_id,
                mailbox_id: _,
            } => {
                self.selected_thread_id = Some(*thread_id);
                self.set_list_selection(thread_ids.clone(), cx);
            }
            MessageListEvent::OpenDraft(draft_id) => {
                self.open_draft(*draft_id, window, cx);
                self.list_mode = ListMode::Drafts;
            }
            MessageListEvent::SelectOutboxJob(job_id) => {
                self.selected_outbox_job_id = Some(*job_id);
                cx.notify();
            }
            MessageListEvent::RetryOutboxJob(job_id) => {
                self.selected_outbox_job_id = Some(*job_id);
                self.retry_selected_outbox(window, cx);
            }
            MessageListEvent::ReauthenticateAccount(account_id) => {
                crate::settings::reauthenticate_account(*account_id, cx);
            }
            MessageListEvent::TrustNewKey {
                job_id,
                fingerprint,
            } => self.trust_new_key(*job_id, fingerprint, window, cx),
            MessageListEvent::ForgetSavedKeys { job_id, recipient } => {
                self.forget_saved_keys(*job_id, recipient, window, cx)
            }
            MessageListEvent::Activate => self.focus_pane(Pane::Detail, window, cx),
            // In a stacked layout a click opens the row's detail;
            // elsewhere the detail is already beside the list.
            MessageListEvent::RowClicked => {
                if self.pane_layout().stacked {
                    self.focus_pane(Pane::Detail, window, cx);
                }
            }
            MessageListEvent::DeleteThread(thread_id) => {
                self.request_delete(vec![*thread_id], window, cx);
            }
            MessageListEvent::LoadMoreResults => self.load_more_search_results(cx),
            MessageListEvent::FilterSearch(filter) => {
                self.apply_search_filter(*filter, window, cx);
            }
            MessageListEvent::Error(error) => self.show_error(error, cx),
        }
    }

    fn on_compose_event(
        &mut self,
        _: &Entity<ComposeView>,
        event: &ComposeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ComposeEvent::Status(message) => self.show_status(message.clone(), cx),
            ComposeEvent::Error(error) => self.show_error(error, cx),
            &ComposeEvent::Queued {
                draft_id,
                job_id,
                undo_delay,
                send_at,
                ..
            } => {
                // The pane lets go of the queued draft (Undo brings it back)
                // and, beside the mail list, goes back to the conversation.
                self.compose
                    .update(cx, |compose, cx| compose.close_draft(cx));
                if self.list_mode == ListMode::Mail {
                    self.detail_mode = DetailMode::Reader;
                }
                self.show_queued_toast(draft_id, job_id, undo_delay, send_at, ReopenIn::Pane, cx);
                self.refresh_from_store(cx);
                self.schedule_refresh(window, cx);
                cx.notify();
            }
            ComposeEvent::PopOut { draft_id } => {
                self.open_draft_in_window(*draft_id, false, window, cx);
            }
            ComposeEvent::ShowWindow { draft_id } => {
                self.open_draft_in_window(*draft_id, false, window, cx);
            }
            // The draft in its place in Drafts opens; beside the mail list
            // the pane goes back to the conversation.
            &ComposeEvent::Discarded { draft_id } => {
                let index = self.drafts.iter().position(|draft| draft.id == draft_id);
                self.draft_discarded(cx);
                if self.list_mode == ListMode::Drafts {
                    let next = index
                        .and_then(|index| self.drafts.get(index).or_else(|| self.drafts.last()))
                        .map(|draft| draft.id);
                    if let Some(next) = next {
                        self.open_draft(next, window, cx);
                    }
                } else {
                    self.detail_mode = DetailMode::Reader;
                }
            }
        }
    }

    fn on_outbox_detail_event(
        &mut self,
        _: &Entity<OutboxDetailView>,
        event: &OutboxDetailEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match *event {
            OutboxDetailEvent::Retry(job_id) => {
                self.selected_outbox_job_id = Some(job_id);
                self.retry_selected_outbox(window, cx);
            }
            OutboxDetailEvent::Reauthenticate(account_id) => {
                crate::settings::reauthenticate_account(account_id, cx);
            }
            OutboxDetailEvent::Edit {
                job_id,
                draft_id,
                take_back,
            } => {
                if take_back && !self.take_back_outbox_message(job_id, draft_id, cx) {
                    return;
                }
                self.open_draft_in_window(draft_id, false, window, cx);
                self.refresh_from_store(cx);
                cx.notify();
            }
            OutboxDetailEvent::Delete {
                job_id,
                draft_id,
                take_back,
            } => {
                if take_back && !self.take_back_outbox_message(job_id, draft_id, cx) {
                    return;
                }
                match self
                    .mail_actions
                    .update(cx, |actions, cx| actions.delete_draft(draft_id, cx))
                {
                    Ok(()) => self.toasts.update(cx, |toasts, cx| {
                        toasts.push(Toast::new("Message deleted"), cx);
                    }),
                    Err(error) => self.show_error(plain_error(&error), cx),
                }
                self.refresh_from_store(cx);
                cx.notify();
            }
            OutboxDetailEvent::SendNow { job_id, draft_id } => {
                self.send_scheduled_now(job_id, draft_id, window, cx);
            }
            OutboxDetailEvent::Reschedule { job_id, at } => self.reschedule_send(job_id, at, cx),
            OutboxDetailEvent::Unschedule { job_id, draft_id } => {
                self.unschedule_send(job_id, draft_id, cx);
            }
        }
    }

    /// Takes a message waiting in the Outbox back, as Undo Send does.
    /// Says so and returns `false` when it is too late.
    pub(crate) fn take_back_outbox_message(
        &mut self,
        job_id: i64,
        draft_id: i64,
        cx: &mut Context<Self>,
    ) -> bool {
        match self
            .mail_actions
            .update(cx, |actions, cx| actions.cancel_send(job_id, draft_id, cx))
        {
            Ok(true) => true,
            Ok(false) => {
                self.toasts.update(cx, |toasts, cx| {
                    toasts.push(
                        Toast::new("Too late: the message has started sending.")
                            .kind(ToastKind::Error),
                        cx,
                    );
                });
                false
            }
            Err(error) => {
                self.show_error(plain_error(&error), cx);
                false
            }
        }
    }

    fn on_onboarding_event(
        &mut self,
        _: &Entity<AccountSetupView>,
        event: &AccountSetupEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            AccountSetupEvent::Added {
                account_id,
                message,
            } => {
                self.account_added(*account_id, message, cx);
                self.schedule_refresh(window, cx);
            }
            AccountSetupEvent::Finished { .. } => {
                self.onboarding = None;
                self.refresh_from_store(cx);
                self.focus_pane(Pane::MessageList, window, cx);
            }
            AccountSetupEvent::Error(error) => self.show_error(error, cx),
        }
    }
}

// ---------------------------------------------------------------------------
// Render
// ---------------------------------------------------------------------------

/// Layout of a cached pane `width` pixels wide. A cached pane is laid out
/// from this style, not measured from its content.
fn fixed_pane_style(width: f32) -> StyleRefinement {
    StyleRefinement::default().w(px(width)).flex_none().h_full()
}

fn detail_style() -> StyleRefinement {
    StyleRefinement::default()
        .flex_1()
        // Long subjects, addresses and bodies wrap or truncate inside the
        // pane instead of widening it past the window edge.
        .min_w(px(DETAIL_MIN_WIDTH))
        .h_full()
}

fn fill_style() -> StyleRefinement {
    StyleRefinement::default().size_full()
}

/// The message list above the reader, `height` pixels tall. Where the
/// window has less room than the layout expected (a status banner, a
/// larger text size), the list shrinks first, down to its minimum, and the
/// reader keeps [`DETAIL_MIN_HEIGHT`].
fn list_above_style(height: f32) -> StyleRefinement {
    StyleRefinement::default()
        .w_full()
        .flex_basis(px(height))
        .flex_shrink(1.0)
        .min_h(px(MESSAGE_LIST_MIN_HEIGHT))
}

/// The reader (or compose, or an Outbox message) below the list: the rest
/// of the height.
fn detail_below_style() -> StyleRefinement {
    StyleRefinement::default()
        .flex_1()
        .w_full()
        .min_h(px(DETAIL_MIN_HEIGHT))
}

/// The list or detail pane of a stacked layout: all the room beside the
/// sidebar, if it shows.
fn stacked_style() -> StyleRefinement {
    StyleRefinement::default().flex_1().min_w_0().h_full()
}

/// Height of a stacked layout's back bar.
const BACK_BAR_HEIGHT: f32 = 44.0;

impl WorkspaceView {
    /// The panes for `layout`, each its own cached view, with split
    /// handles between them and the sidebar overlay on top.
    fn render_panes(
        &self,
        layout: PaneLayout,
        colors: &UiColors,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let detail: AnyView = match self.detail_mode {
            DetailMode::Reader => self.reader.clone().into(),
            DetailMode::Compose => self.compose.clone().into(),
            DetailMode::Outbox => self.outbox_detail.clone().into(),
        };
        let panes = div()
            .relative()
            .flex()
            .flex_1()
            .overflow_hidden()
            .when_some(layout.sidebar, |this, width| {
                this.child(self.sidebar.clone().cached(fixed_pane_style(width)))
                    .child(
                        SplitHandle::new("sidebar-split", width)
                            .label("Resize sidebar")
                            .range(SIDEBAR_MIN_WIDTH, layout.sidebar_max)
                            .default_width(SIDEBAR_WIDTH)
                            .on_resize(cx.listener(|this, width: &f32, _, cx| {
                                this.resize_sidebar(*width, cx);
                            })),
                    )
            });
        let panes = if layout.stacked {
            match self.single_pane {
                SinglePane::List => panes.child(self.message_list.clone().cached(stacked_style())),
                SinglePane::Detail => panes.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.render_back_bar(colors))
                        .child(detail.cached(StyleRefinement::default().flex_1().w_full())),
                ),
            }
        } else if let Some(split) = layout.reader_below {
            panes.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                        self.message_list
                            .clone()
                            .cached(list_above_style(split.height)),
                    )
                    .child(
                        SplitHandle::new("list-height-split", split.height)
                            .horizontal()
                            .label("Resize message list")
                            .range(MESSAGE_LIST_MIN_HEIGHT, split.max)
                            .default_width(MESSAGE_LIST_HEIGHT)
                            .on_resize(cx.listener(|this, height: &f32, _, cx| {
                                this.resize_list_height(*height, cx);
                            })),
                    )
                    .child(detail.cached(detail_below_style())),
            )
        } else {
            panes
                .child(
                    self.message_list
                        .clone()
                        .cached(fixed_pane_style(layout.list)),
                )
                .child(
                    SplitHandle::new("list-split", layout.list)
                        .label("Resize message list")
                        .range(MESSAGE_LIST_MIN_WIDTH, layout.list_max)
                        .default_width(MESSAGE_LIST_WIDTH)
                        .on_resize(cx.listener(|this, width: &f32, _, cx| {
                            this.resize_list(*width, cx);
                        })),
                )
                .child(detail.cached(detail_style()))
        };
        let overlay = self.sidebar_overlay_open && layout.sidebar.is_none();
        let scrim = if components::ComponentTheme::get(cx).is_light {
            hsla(0.0, 0.0, 0.0, 0.25)
        } else {
            hsla(0.0, 0.0, 0.0, 0.45)
        };
        // Deferred, so the overlay draws in GPUI's overlay surface, above a
        // message's web view (native window composition, ADR 0006).
        panes.when(overlay, |this| {
            this.child(deferred(
                // A click beside the overlay closes it.
                div()
                    .id("sidebar-scrim")
                    .debug_selector(|| "sidebar-scrim".into())
                    .absolute()
                    .inset_0()
                    .bg(scrim)
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.close_sidebar_overlay(window, cx)),
                    ),
            ))
            .child(deferred(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .h_full()
                    .w(px(layout.overlay_sidebar))
                    .shadow_lg()
                    .occlude()
                    .child(self.sidebar.clone().cached(fill_style())),
            ))
        })
    }

    /// A stacked layout's bar above the detail pane: a back button to the
    /// list, named after it.
    fn render_back_bar(&self, colors: &UiColors) -> impl IntoElement {
        let title = self.list_title();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .min_h(px(BACK_BAR_HEIGHT))
            .px_2()
            .bg(rgb(colors.surface))
            .border_b_1()
            .border_color(rgb(colors.border))
            .child(
                div().debug_selector(|| "single-pane-back".into()).child(
                    IconButton::new("single-pane-back", "arrow-left", format!("Back to {title}"))
                        .shortcut("secondary-[")
                        .on_click(dispatch_from(&self.focus_handle, GoBack)),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_weight(FontWeight::SEMIBOLD)
                    .ellipsis()
                    .child(title),
            )
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = themed_colors(&self.bootstrap.theme, cx);
        // Components read the theme from a global; keep it in step.
        components::ComponentTheme::sync(&self.bootstrap.theme, cx);
        // The panes and text inputs read the palette from this global.
        if cx.try_global::<UiColors>() != Some(&colors) {
            cx.set_global(colors);
        }
        let layout = self.pane_layout();
        // A message's web view is a native view: when the reader is not
        // drawn this frame, it must be hidden explicitly.
        let reader_drawn = self.onboarding.is_none()
            && matches!(self.detail_mode, DetailMode::Reader)
            && (!layout.stacked || matches!(self.single_pane, SinglePane::Detail));
        if !reader_drawn {
            self.reader.read(cx).hide_web();
        }

        // Only while the open conversation offers it, so the palette and
        // the Message menu leave it out otherwise.
        let can_unsubscribe = self.reader.read(cx).can_unsubscribe();
        let root = div()
            .id("workspace")
            .relative()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .when(can_unsubscribe, |root| {
                root.on_action(cx.listener(Self::unsubscribe))
            })
            .on_action(cx.listener(Self::toggle_command_palette))
            .on_action(cx.listener(Self::toggle_keyboard_shortcuts))
            .on_action(cx.listener(Self::new_message))
            .on_action(cx.listener(Self::add_account))
            .on_action(cx.listener(Self::show_mail))
            .on_action(cx.listener(Self::go_to_inbox))
            .on_action(cx.listener(Self::select_next_conversation))
            .on_action(cx.listener(Self::select_previous_conversation))
            .on_action(cx.listener(Self::show_drafts))
            .on_action(cx.listener(Self::show_outbox))
            .on_action(cx.listener(Self::retry_outbox))
            .on_action(cx.listener(Self::retry_download))
            .on_action(cx.listener(Self::focus_search))
            .on_action(cx.listener(Self::search_field_down))
            .on_action(cx.listener(Self::search_in_folder))
            .on_action(cx.listener(Self::search_in_account))
            .on_action(cx.listener(Self::search_all_accounts))
            .on_action(cx.listener(Self::sync_account_action))
            .on_action(cx.listener(Self::sync_all_action))
            .on_action(cx.listener(Self::toggle_theme))
            .on_action(cx.listener(Self::toggle_density))
            .on_action(cx.listener(Self::toggle_privacy_mode))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::go_back))
            .on_action(cx.listener(Self::focus_next_pane))
            .on_action(cx.listener(Self::focus_previous_pane))
            .on_action(cx.listener(Self::focus_next_control))
            .on_action(cx.listener(Self::focus_previous_control))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::reply))
            .on_action(cx.listener(Self::reply_to_message))
            .on_action(cx.listener(Self::reply_all))
            .on_action(cx.listener(Self::forward))
            .on_action(cx.listener(Self::archive))
            .on_action(cx.listener(Self::snooze))
            .on_action(cx.listener(Self::unsnooze))
            .on_action(cx.listener(Self::remind_if_no_reply))
            .on_action(cx.listener(Self::cancel_reminder))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::toggle_flag))
            .on_action(cx.listener(Self::toggle_read))
            .on_action(cx.listener(Self::save_attachments))
            .on_action(cx.listener(Self::open_attachment))
            .on_action(cx.listener(Self::save_attachment_as))
            .on_action(cx.listener(Self::save_message_attachments))
            .on_action(cx.listener(Self::dismiss_sender_warning))
            .on_action(cx.listener(Self::load_remote_content))
            .on_action(cx.listener(Self::always_load_remote_content))
            .on_action(cx.listener(Self::block_remote_content))
            .on_action(cx.listener(Self::move_to_mailbox))
            .size_full()
            .font_family(PlatformStyle::current().ui_font.family())
            .text_color(rgb(colors.foreground))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    // ---- Title bar, with the toolbar inside it ----------------
                    .child(
                        TitleBar::new("title-bar")
                            .when(
                                PlatformStyle::current().menu != MenuPlacement::MenuBar,
                                |this| this.trailing(self.app_menu.clone()),
                            )
                            .when(self.onboarding.is_none(), |this| {
                                this.child(self.render_toolbar(&colors, cx))
                            }),
                    )
                    // ---- The panes, each its own cached view, or the
                    // first-run onboarding instead ---------------------------
                    .map(|this| match &self.onboarding {
                        Some((onboarding, _)) => {
                            this.child(div().flex_1().min_h_0().child(onboarding.clone()))
                        }
                        None => this.child(self.render_panes(layout, &colors, cx)),
                    })
                    // ---- Status / error banners at the bottom ----------------
                    .when_some(self.status_message.clone(), |this, message| {
                        this.child(status_banner(
                            "status-message",
                            Role::Status,
                            &message,
                            "check-circle",
                            colors.success,
                            colors.success_background,
                            &colors,
                        ))
                    })
                    .when_some(self.store_error.clone(), |this, error| {
                        this.child(
                            status_banner(
                                "store-error",
                                Role::Alert,
                                &error,
                                "alert-circle",
                                colors.danger,
                                colors.danger_background,
                                &colors,
                            )
                            .child(
                                div()
                                    .id("dismiss-error")
                                    .hit_target(|| "dismiss-error".into())
                                    .accessible(Role::Button, "Dismiss error")
                                    .tab_index(0)
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .px_4()
                                    .cursor_pointer()
                                    .hover_bg(false, &colors)
                                    .on_click(cx.listener(|this: &mut Self, _, _, cx| {
                                        this.dismiss_error(cx);
                                    }))
                                    .child(icon("x", ICON_SIZE_SM, colors.muted)),
                            ),
                        )
                    }),
            )
            .children(self.render_open_warning(cx))
            .children(self.render_command_palette(cx))
            .children(self.announcer.render("workspace-announcement"))
            .children(self.render_keyboard_shortcuts(cx))
            .children(self.render_delete_confirm(cx))
            .children(self.render_snooze_dialog(cx))
            .children(self.render_follow_up_dialog(cx))
            .child(self.toasts.clone());
        // The Linux client-side decoration frame (nothing elsewhere); it
        // also paints the window background.
        components::window_frame(root, window, cx)
    }
}

// ---------------------------------------------------------------------------
// Private utility functions
// ---------------------------------------------------------------------------

/// The last control inside `pane` in the window's tab order, found by
/// walking forward from the pane (GPUI does not expose the order), or
/// `None` when the pane has none. Leaves focus on whatever it reached.
fn last_control_in(pane: &FocusHandle, window: &mut Window, cx: &mut App) -> Option<FocusHandle> {
    /// More controls than any pane draws: a stop for a broken tab order.
    const MAX_CONTROLS: usize = 1000;
    window.focus(pane, cx);
    let mut last = None;
    for _ in 0..MAX_CONTROLS {
        window.focus_next(cx);
        let focused = window.focused(cx);
        match focused {
            Some(handle) if handle != *pane && pane.contains(&handle, window) => {
                if last.as_ref() == Some(&handle) {
                    break;
                }
                last = Some(handle);
            }
            _ => break,
        }
    }
    last
}

/// Whether an outbox message failed and waits for a retry.
fn is_retryable(state: OutboxJobState) -> bool {
    matches!(state, OutboxJobState::Failed | OutboxJobState::Retrying)
}

/// Whether Drafts lists a draft in `state`: one being written, or one that
/// failed to send and can be edited again. Queued and sending drafts are
/// in the Outbox; sent ones are gone from both.
fn listed_in_drafts(state: DraftState) -> bool {
    matches!(state, DraftState::Editing | DraftState::Failed)
}

/// How long after the last pane resize the widths are saved.
const PANE_WIDTHS_SAVE_DELAY: Duration = Duration::from_millis(300);

/// How long a status message stays before it dismisses itself.
const STATUS_TOAST_DURATION: Duration = Duration::from_secs(4);
