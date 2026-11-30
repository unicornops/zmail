//! Settings → Mail: how HTML mail shows, new-mail notifications and
//! background indexing for search.
//!
//! Each row is a picker over a [`UiPreferences`] field, saved and applied
//! as soon as it changes; nothing here waits for a restart:
//!
//! - **HTML mail** (`html_as_text`): the reader closes or reopens its web
//!   pages at once. `ZMAIL_WEB_RENDERER=0`, or a build without a web
//!   renderer, keeps plain text whatever is chosen; the row says so and
//!   its picker is disabled.
//! - **New mail notifications** (`notifications.enabled`): from the next
//!   arrival.
//! - **Notification content** (`notifications.show_content`): the sender
//!   and subject, or only "New mail" and the account, from the next
//!   arrival. Its picker is disabled while notifications are off.
//! - **Background indexing** (`indexing`): the indexer reads the switches
//!   before each batch, so turning it off stops after the current batch,
//!   and turning it on resumes after the next sync. Only Linux reports
//!   battery power so far, and no platform reports a metered connection
//!   (`zmail_sync::power`), which the rows say.
//! - **Optimising search…**: a quiet line while the search index's
//!   background rebuild (#250) is still building the new index; search
//!   works from the old one meanwhile. Read when the section opens.
//! - **Compact Store** gives back the space deleted mail and replaced
//!   search indexes leave in the store file ([`LocalStore::compact`]), on a
//!   background thread. Zmail never does it by itself: it takes minutes on
//!   a large store, and changes and syncing wait for it.
//!
//! [`LocalStore::compact`]: zmail_store::LocalStore::compact
//! [`UiPreferences`]: zmail_core::preferences::UiPreferences

use gpui::{
    AppContext as _, Context, Entity, IntoElement, Render, SharedString, Subscription, Window, div,
    prelude::*, px,
};
use zmail_core::preferences::UiPreferences;

use super::{
    SettingsEvent, SettingsHost, apply_to_workspace, group_heading, section_heading, setting_row,
};
use crate::components::{Button, ComponentTheme, Select, SelectEvent};
use crate::widgets::format_size;

/// Width of the section's pickers.
const SELECT_WIDTH: f32 = 200.0;

/// A switch's two options, in picker order: the value each sets and its
/// label.
type Choice = [(bool, &'static str); 2];

const HTML_MAIL: Choice = [(false, "Formatted"), (true, "As Plain Text")];
const ON_OFF: Choice = [(true, "On"), (false, "Off")];
const NOTIFICATION_CONTENT: Choice = [(true, "Sender and subject"), (false, "Only 'New mail'")];
const KEEP_INDEXING: Choice = [(false, "Pause"), (true, "Keep Indexing")];

/// A row's picker over one switch of the preferences.
struct Switch {
    select: Entity<Select>,
    choice: Choice,
    get: fn(&UiPreferences) -> bool,
}

/// The Mail section.
pub(crate) struct MailSettings {
    html_as_text: Switch,
    notifications: Switch,
    notification_content: Switch,
    indexing: Switch,
    index_on_battery: Switch,
    index_on_metered: Switch,
    /// What the "Optimising search…" line says, while the search index's
    /// rebuild is still building the new index.
    optimising_search: Option<SharedString>,
    /// Whether a compaction runs.
    compacting: bool,
    _subscriptions: Vec<Subscription>,
}

impl MailSettings {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        let mut switch = |label: &'static str,
                          choice: Choice,
                          what: &'static str,
                          get: fn(&UiPreferences) -> bool,
                          set: fn(&mut UiPreferences, bool),
                          cx: &mut Context<Self>| {
            let select = cx.new(|cx| {
                Select::new(choice.map(|(_, label)| label).to_vec(), None, cx)
                    .label(label)
                    .width(px(SELECT_WIDTH))
            });
            subscriptions.push(
                cx.subscribe(&select, move |this, _, event: &SelectEvent, cx| {
                    let SelectEvent::Changed(index) = *event;
                    let on = choice[index].0;
                    match SettingsHost::get(cx)
                        .store
                        .update_ui_preferences(|preferences| set(preferences, on))
                    {
                        Ok(_) => apply_to_workspace(cx),
                        Err(error) => cx.emit(SettingsEvent::Error(format!(
                            "Could not save {what}: {error:#}"
                        ))),
                    }
                    this.reload(cx);
                }),
            );
            Switch {
                select,
                choice,
                get,
            }
        };
        let html_as_text = switch(
            "HTML mail",
            HTML_MAIL,
            "how HTML mail shows",
            |preferences| preferences.html_as_text,
            |preferences, on| preferences.html_as_text = on,
            cx,
        );
        let notifications = switch(
            "New mail notifications",
            ON_OFF,
            "the notification setting",
            |preferences| preferences.notifications.enabled,
            |preferences, on| preferences.notifications.enabled = on,
            cx,
        );
        let notification_content = switch(
            "Notification content",
            NOTIFICATION_CONTENT,
            "what notifications show",
            |preferences| preferences.notifications.show_content,
            |preferences, on| preferences.notifications.show_content = on,
            cx,
        );
        let indexing = switch(
            "Background indexing",
            ON_OFF,
            "the indexing setting",
            |preferences| preferences.indexing.enabled,
            |preferences, on| preferences.indexing.enabled = on,
            cx,
        );
        let index_on_battery = switch(
            "On battery power",
            KEEP_INDEXING,
            "the indexing setting",
            |preferences| preferences.indexing.on_battery,
            |preferences, on| preferences.indexing.on_battery = on,
            cx,
        );
        let index_on_metered = switch(
            "On metered connections",
            KEEP_INDEXING,
            "the indexing setting",
            |preferences| preferences.indexing.on_metered,
            |preferences, on| preferences.indexing.on_metered = on,
            cx,
        );
        let mut this = Self {
            html_as_text,
            notifications,
            notification_content,
            indexing,
            index_on_battery,
            index_on_metered,
            optimising_search: None,
            compacting: false,
            _subscriptions: subscriptions,
        };
        this.reload(cx);
        this
    }

    /// Show the saved choices.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        let store = &SettingsHost::get(cx).store;
        let preferences = store.ui_preferences().unwrap_or_default();
        self.optimising_search = store
            .search_index_rebuild_progress()
            .ok()
            .filter(|progress| progress.state.is_optimising())
            .map(|progress| match progress.needs_bytes {
                Some(bytes) => {
                    format!("Optimising search… needs {} free", format_size(bytes)).into()
                }
                None => format!("Optimising search… {}%", progress.percent).into(),
            });
        for switch in self.switches() {
            let on = (switch.get)(&preferences);
            let index = switch.choice.iter().position(|(value, _)| *value == on);
            switch
                .select
                .update(cx, |select, cx| select.set_selected(index, cx));
        }
        let formatting_unavailable = crate::reader::formatting_unavailable().is_some();
        self.html_as_text.select.update(cx, |select, cx| {
            select.set_disabled(formatting_unavailable, cx)
        });
        // What notifications show only matters while they are on.
        self.notification_content.select.update(cx, |select, cx| {
            select.set_disabled(!preferences.notifications.enabled, cx)
        });
        // Pausing only matters while indexing runs.
        for switch in [&self.index_on_battery, &self.index_on_metered] {
            switch.select.update(cx, |select, cx| {
                select.set_disabled(!preferences.indexing.enabled, cx)
            });
        }
    }

    /// Compacts the store on a background thread, with sync paused, and
    /// says how it went.
    fn compact(&mut self, cx: &mut Context<Self>) {
        if self.compacting {
            return;
        }
        let host = SettingsHost::get(cx);
        let (store, sync) = (host.store.clone(), host.sync_service.clone());
        if !sync.runs_sync() {
            cx.emit(SettingsEvent::Error(
                "Another Zmail is syncing this store: quit it, then compact from here.".to_owned(),
            ));
            return;
        }
        self.compacting = true;
        cx.notify();
        let compacting = cx.background_spawn(async move {
            // Writers would wait for the whole VACUUM: none start meanwhile,
            // and everything syncs again once it is over.
            let _paused = sync.pause_sync();
            store.compact()
        });
        cx.spawn(async move |this, cx| {
            let report = compacting.await;
            let _ = this.update(cx, |this, cx| {
                this.compacting = false;
                match report {
                    Ok(report) => cx.emit(SettingsEvent::Status(format!(
                        "Compacted the store from {} to {}; syncing has resumed.",
                        format_size(report.before_bytes),
                        format_size(report.after_bytes)
                    ))),
                    Err(error) => cx.emit(SettingsEvent::Error(format!(
                        "Could not compact the store: {error:#}"
                    ))),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn switches(&self) -> [&Switch; 6] {
        [
            &self.html_as_text,
            &self.notifications,
            &self.notification_content,
            &self.indexing,
            &self.index_on_battery,
            &self.index_on_metered,
        ]
    }

    /// Whether the "Optimising search…" line shows, for tests.
    #[cfg(test)]
    pub(crate) fn optimising_search(&self) -> Option<SharedString> {
        self.optimising_search.clone()
    }

    /// Presses Compact Store, for tests.
    #[cfg(test)]
    pub(crate) fn press_compact(&mut self, cx: &mut Context<Self>) {
        self.compact(cx);
    }

    /// The pickers, in the order they show, for tests to drive.
    #[cfg(test)]
    pub(crate) fn selects(&self) -> [Entity<Select>; 6] {
        self.switches().map(|switch| switch.select.clone())
    }
}

/// What the HTML mail row says.
fn html_mail_description() -> SharedString {
    let description = "Formatted shows a message's HTML in a locked-down view, with remote content blocked until you allow it. As Plain Text shows only its text, without pictures or layout. Applies at once.";
    match crate::reader::formatting_unavailable() {
        Some(reason) => format!("{description} {reason}").into(),
        None => description.into(),
    }
}

impl Render for MailSettings {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = ComponentTheme::get(cx).colors;
        div()
            .flex()
            .flex_col()
            .child(section_heading("Mail"))
            .child(setting_row(
                "HTML mail",
                Some(html_mail_description()),
                self.html_as_text.select.clone(),
                &colors,
            ))
            .child(setting_row(
                "New mail notifications",
                Some(
                    "A system notification tells you when new mail arrives while Zmail is not the window in front. Applies from the next new mail."
                        .into(),
                ),
                self.notifications.select.clone(),
                &colors,
            ))
            .child(setting_row(
                "Notification content",
                Some(
                    "Only 'New mail' leaves the sender and subject out, for a lock screen or a shared screen: a notification then says only that mail arrived, how many messages and for which account. Applies from the next new mail."
                        .into(),
                ),
                self.notification_content.select.clone(),
                &colors,
            ))
            .child(group_heading("Search indexing", &colors))
            .child(setting_row(
                "Background indexing",
                Some(
                    "Downloads the messages you have not opened, newest first and within each account's cache budget, so search can find words in them. IMAP accounts only; other accounts download whole messages as they sync. Turning it off stops after the current batch; turning it on resumes after the next sync."
                        .into(),
                ),
                self.indexing.select.clone(),
                &colors,
            ))
            .child(setting_row(
                "On battery power",
                Some(
                    "Whether indexing keeps going while the computer runs on battery. Zmail can tell only on Linux so far; elsewhere indexing never pauses for this."
                        .into(),
                ),
                self.index_on_battery.select.clone(),
                &colors,
            ))
            .child(setting_row(
                "On metered connections",
                Some(
                    "Whether indexing keeps going on a connection that charges by the amount of data. Zmail cannot tell yet when a connection is metered, so for now this changes nothing."
                        .into(),
                ),
                self.index_on_metered.select.clone(),
                &colors,
            ))
            .when_some(self.optimising_search.clone(), |section, line| {
                section.child(setting_row(
                    line,
                    Some(
                        "Zmail is rebuilding its search index so that short words search faster. It works a little at a time while you are not using Zmail, and search works as before meanwhile."
                            .into(),
                    ),
                    div().debug_selector(|| "optimising-search".into()),
                    &colors,
                ))
            })
            .child(group_heading("Storage", &colors))
            .child(setting_row(
                "Compact store",
                Some(
                    "Gives back the space deleted mail and replaced search indexes leave inside the store file. On a large mailbox this takes a few minutes: syncing pauses until it finishes and then resumes, and changes you make meanwhile wait. Zmail never does this by itself."
                        .into(),
                ),
                div().debug_selector(|| "compact-store".into()).child(
                    Button::new(
                        "compact-store",
                        if self.compacting {
                            "Compacting…"
                        } else {
                            "Compact Store"
                        },
                    )
                    .disabled(self.compacting)
                    .on_click(cx.listener(|this, _, _, cx| this.compact(cx))),
                ),
                &colors,
            ))
    }
}
