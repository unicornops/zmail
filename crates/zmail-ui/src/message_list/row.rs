//! One message-list row, in either density (UI plan §2, "Message rows").
//!
//! [`MessageRow`] is what a row shows, whatever it comes from: a mailbox
//! thread, a search hit and, later, a draft or an outbox message. The
//! functions here only draw; the list view wraps the result in
//! [`row_shell`] and adds the click, hover and selection behaviour, so
//! those hooks stay in one place in `message_list.rs`.
//!
//! ```text
//! Comfortable:
//! • [avatar] Sender (bold if unread)  [3]        09:42
//!              Subject                   [label] [⚑] [📎]
//!              Snippet…
//!
//! Compact:
//! [•] Sender    [3]  Subject — snippet…   [⚑] [📎] 09:42
//! ```
//!
//! On hover the list passes quick actions, which take the date's place.
//!
//! In privacy mode (ADR 0010) every row but the selected one is
//! [`MessageRow::hidden`]: its text is dropped before anything is drawn,
//! so only placeholder bars, the state markers and the date are laid out.

use std::ops::Range;

use gpui::{
    AnyElement, FontWeight, HighlightStyle, IntoElement, Role, SharedString, Stateful, StyledText,
    div, prelude::*, px, relative, rgb,
};
use zmail_core::{
    AccountColor, DraftState, DraftSummary, OutboxJobState, OutboxJobSummary, SearchHit,
    ThreadSummary,
    follow_up::{FollowUpState, NO_REPLY_YET},
    is_interrupted_send,
    key_change::{EncryptionKeyMissing, PinnedKeyChanged},
    participants::{parse_address_list, participant_names, sender_identity},
    privacy::{HIDDEN_ROW_LABEL, PlaceholderPart, placeholder_length},
    reauth::ReauthReason,
    text::count_noun,
    time::{HourCycle, format_full_date, format_list_date, parse_timestamp},
};

use super::selection::{row_background, row_colors};
use crate::a11y::AccessibleExt;
use crate::components::tooltip::TooltipExt;
use crate::components::{Avatar, Badge, BadgeTone};
use crate::search::{RowMatches, SearchHighlighter};
use crate::styles::{
    DensityTokens, ICON_SIZE_SM, RADIUS_SM, ROW_PREVIEW_LINE_HEIGHT, ROW_SENDER_LINE_HEIGHT,
    ROW_TITLE_LINE_HEIGHT, TYPE_BODY, TYPE_BODY_STRONG, TYPE_CAPTION, TypeStyleExt,
    UNREAD_INDICATOR_SIZE, UiColors, blend_over, rems_from_px,
};
use crate::widgets::{EllipsisExt, HoverExt, account_dot, icon};

/// Share of a compact row the sender column takes.
const COMPACT_SENDER_WIDTH: f32 = 0.3;

/// Separates the subject from the snippet in a compact row: a middle dot,
/// as other one-line lists use, not a dash (the snippet is muted too).
const COMPACT_SNIPPET_SEPARATOR: &str = " \u{00B7} ";

/// What one message-list row shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MessageRow {
    /// Element id of the row; the ids and test selectors of its parts
    /// derive from it.
    pub(super) id: SharedString,
    /// The sender, or the participants of a longer thread.
    pub(super) sender: String,
    /// Mail someone sent, as opposed to a draft or outgoing message whose
    /// sender line names the recipients.
    pub(super) incoming: bool,
    /// Name and address the avatar's initials and colour come from.
    pub(super) avatar_name: String,
    pub(super) avatar_address: Option<String>,
    pub(super) subject: String,
    /// One line of the latest message, or a draft's or queued message's
    /// status.
    pub(super) snippet: String,
    /// How the snippet reads: muted text, or a status that needs
    /// attention.
    pub(super) snippet_tone: SnippetTone,
    /// Short relative date ("10:42", "Yesterday", "Mon", "12 Oct").
    pub(super) date: String,
    /// Full timestamp shown when hovering the date.
    pub(super) date_tooltip: String,
    pub(super) unread: bool,
    /// Messages in the thread; a pill shows it when above one.
    pub(super) message_count: usize,
    pub(super) is_flagged: bool,
    pub(super) has_attachments: bool,
    /// A short tag beside the subject, such as the mailbox a search hit
    /// is in.
    pub(super) label: Option<String>,
    /// A quiet state marker beside the subject, such as "No reply yet"
    /// on a conversation whose follow-up reminder came due. Not mail
    /// content, so privacy mode keeps it.
    pub(super) note: Option<&'static str>,
    /// The account the thread belongs to, in lists that span accounts
    /// (the Unified Inbox); `None` in a single account's mailbox.
    pub(super) account: Option<RowAccount>,
    /// A search result's matches in the subject and snippet.
    pub(super) matches: RowMatches,
    /// Privacy mode hides the row's details: the text fields above are
    /// empty, and placeholder bars stand in for them.
    pub(super) hidden: bool,
}

/// A row of the Snoozed view: its date says when it comes back, from
/// `wake_at` (the stored UTC timestamp), or, for one snoozed on another
/// device with no time here, that the other device has it.
pub(super) fn snoozed_row(
    row: &mut MessageRow,
    wake_at: Option<&String>,
    now: &zmail_core::time::ZonedDateTime,
    hour_cycle: HourCycle,
) {
    match wake_at.and_then(|wake_at| parse_timestamp(wake_at)) {
        Some(wake) => {
            row.date = zmail_core::time::format_wake_time(wake, now, hour_cycle);
            row.date_tooltip = format!(
                "Comes back {}",
                format_full_date(&wake.format_utc(), now.time_zone(), hour_cycle)
            );
        }
        None => {
            row.date = "Other device".to_owned();
            row.date_tooltip =
                "Snoozed on another device, which brings it back when its time comes".to_owned();
        }
    }
}

/// A conversation's follow-up reminder on its row (#138): one that came
/// due with no reply says [`NO_REPLY_YET`] beside the subject, wherever
/// the row is; in the Reminders view a waiting one's date says when it
/// comes due. Elsewhere a waiting reminder shows nothing.
pub(super) fn follow_up_row(
    row: &mut MessageRow,
    state: Option<&FollowUpState>,
    in_reminders_view: bool,
    now: &zmail_core::time::ZonedDateTime,
    hour_cycle: HourCycle,
) {
    match state {
        Some(FollowUpState::NoReplyYet) => row.note = Some(NO_REPLY_YET),
        Some(FollowUpState::Waiting { remind_at }) if in_reminders_view => {
            if let Some(at) = parse_timestamp(remind_at) {
                row.date = zmail_core::time::format_wake_time(at, now, hour_cycle);
                row.date_tooltip = format!(
                    "Reminds you {} if no reply",
                    format_full_date(&at.format_utc(), now.time_zone(), hour_cycle)
                );
            }
        }
        _ => {}
    }
}

/// The colour of a row's snippet line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum SnippetTone {
    /// Secondary text.
    #[default]
    Muted,
    /// A problem, such as a message that failed to send.
    Danger,
}

/// The account chip of a row in a cross-account list: the account's
/// colour dot (the same as its sidebar header's) and name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RowAccount {
    pub(super) id: i64,
    pub(super) name: String,
    pub(super) color: AccountColor,
}

impl MessageRow {
    /// The row for a mailbox thread.
    pub(super) fn thread(
        id: SharedString,
        thread: &ThreadSummary,
        own_addresses: &[&str],
        now: &zmail_core::time::ZonedDateTime,
        hour_cycle: HourCycle,
    ) -> Self {
        let (name, address) = sender_identity(&thread.latest_sender);
        let sender = if thread.message_count > 1 && !thread.participants.trim().is_empty() {
            participant_names(&thread.participants, own_addresses)
        } else {
            name.clone()
        };
        Self {
            id,
            sender,
            incoming: true,
            avatar_name: name,
            avatar_address: address,
            subject: display_subject(&thread.subject).to_owned(),
            snippet: thread.preview.clone(),
            snippet_tone: SnippetTone::Muted,
            date: format_list_date(&thread.latest_message_at, now, hour_cycle),
            date_tooltip: format_full_date(&thread.latest_message_at, now.time_zone(), hour_cycle),
            unread: thread.unread_count > 0,
            message_count: thread.message_count,
            is_flagged: thread.is_flagged,
            has_attachments: thread.has_attachments,
            label: None,
            account: None,
            matches: RowMatches::default(),
            note: None,
            hidden: false,
        }
    }

    /// The row for a search result, labelled with its mailbox, with the
    /// query's matches highlighted.
    pub(super) fn search_hit(
        id: SharedString,
        hit: &SearchHit,
        highlighter: &SearchHighlighter,
        now: &zmail_core::time::ZonedDateTime,
        hour_cycle: HourCycle,
    ) -> Self {
        let (name, address) = sender_identity(&hit.latest_sender);
        let subject = display_subject(&hit.subject).to_owned();
        let (snippet, snippet_matches) = highlighter.snippet(&hit.preview);
        Self {
            id,
            sender: name.clone(),
            incoming: true,
            avatar_name: name,
            avatar_address: address,
            matches: RowMatches {
                subject: highlighter.subject(&subject),
                snippet: snippet_matches,
            },
            subject,
            snippet,
            snippet_tone: SnippetTone::Muted,
            date: format_list_date(&hit.latest_message_at, now, hour_cycle),
            date_tooltip: format_full_date(&hit.latest_message_at, now.time_zone(), hour_cycle),
            unread: hit.unread_count > 0,
            // Search hits do not carry a message count.
            message_count: 0,
            is_flagged: hit.is_flagged,
            has_attachments: hit.has_attachments,
            // Server-only hits matched text the local index does not hold
            // yet.
            label: Some(if hit.from_server {
                format!("{} \u{2022} on server", hit.mailbox_name)
            } else {
                hit.mailbox_name.clone()
            }),
            account: None,
            note: None,
            hidden: false,
        }
    }

    /// The row for a draft: who it is to, its subject, and its state.
    pub(super) fn draft(
        id: SharedString,
        draft: &DraftSummary,
        now: &zmail_core::time::ZonedDateTime,
        hour_cycle: HourCycle,
    ) -> Self {
        let (sender, avatar_name, avatar_address) =
            recipient_line(&draft.recipient_summary, &draft.identity_name);
        let mut status = Vec::new();
        if draft.state != DraftState::Editing {
            status.push(draft.state.label().to_owned());
        }
        if draft.attachment_count > 0 {
            status.push(count_noun(
                draft.attachment_count,
                "attachment",
                "attachments",
            ));
        }
        Self {
            id,
            sender,
            incoming: false,
            avatar_name,
            avatar_address,
            subject: display_subject(&draft.subject).to_owned(),
            snippet: if status.is_empty() {
                "Draft".to_owned()
            } else {
                status.join(" \u{2022} ")
            },
            snippet_tone: if draft.state == DraftState::Failed {
                SnippetTone::Danger
            } else {
                SnippetTone::Muted
            },
            date: format_list_date(&draft.updated_at, now, hour_cycle),
            date_tooltip: format_full_date(&draft.updated_at, now.time_zone(), hour_cycle),
            unread: false,
            message_count: 0,
            is_flagged: false,
            has_attachments: draft.attachment_count > 0,
            label: None,
            account: None,
            matches: RowMatches::default(),
            note: None,
            hidden: false,
        }
    }

    /// The row for a message in the outbox: who it is to, its subject,
    /// and how sending is going, in plain words.
    pub(super) fn outbox_job(
        id: SharedString,
        job: &OutboxJobSummary,
        draft: Option<&DraftSummary>,
        now: &zmail_core::time::ZonedDateTime,
        hour_cycle: HourCycle,
    ) -> Self {
        let (sender, avatar_name, avatar_address) = recipient_line(
            draft
                .map(|draft| draft.recipient_summary.as_str())
                .unwrap_or(""),
            draft
                .map(|draft| draft.identity_name.as_str())
                .unwrap_or(""),
        );
        let status = outbox_status(job, now, hour_cycle);
        let updated_at = draft.map(|draft| draft.updated_at.as_str()).unwrap_or("");
        Self {
            id,
            sender,
            incoming: false,
            avatar_name,
            avatar_address,
            subject: display_subject(draft.map(|draft| draft.subject.as_str()).unwrap_or(""))
                .to_owned(),
            snippet: status.text,
            snippet_tone: if status.failed {
                SnippetTone::Danger
            } else {
                SnippetTone::Muted
            },
            date: format_list_date(updated_at, now, hour_cycle),
            // The server's own words, for whoever wants them.
            date_tooltip: job
                .last_error_message
                .clone()
                .unwrap_or_else(|| format_full_date(updated_at, now.time_zone(), hour_cycle)),
            unread: false,
            message_count: 0,
            is_flagged: false,
            has_attachments: draft.is_some_and(|draft| draft.attachment_count > 0),
            label: None,
            account: None,
            matches: RowMatches::default(),
            note: None,
            hidden: false,
        }
    }

    /// The row with its details hidden when `hide` is true (privacy mode).
    pub(super) fn hidden_when(self, hide: bool) -> Self {
        if hide { self.hidden() } else { self }
    }

    /// The row as privacy mode draws it when it is not the selected one
    /// (ADR 0010): the sender, avatar, subject, preview, thread count,
    /// label, account name and search matches are dropped, so nothing of
    /// them is laid out, read out or copied. The unread, flag, attachment
    /// and failed-status markers stay, with the date and the account's
    /// colour. The date's tooltip is the date (an Outbox row's tooltip is
    /// the server's error, which can name a recipient).
    pub(super) fn hidden(self) -> Self {
        let date_tooltip = self.date.clone();
        Self {
            sender: String::new(),
            avatar_name: String::new(),
            avatar_address: None,
            subject: String::new(),
            snippet: String::new(),
            date_tooltip,
            message_count: 0,
            label: None,
            account: self.account.map(|account| RowAccount {
                name: String::new(),
                ..account
            }),
            matches: RowMatches::default(),
            hidden: true,
            ..self
        }
    }

    /// A number standing for the row in placeholder lengths: from its
    /// element id (which names a thread, draft or job id), never its text.
    fn placeholder_seed(&self) -> i64 {
        // FNV-1a over the id.
        let hash = self
            .id
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
        hash as i64
    }

    /// What a screen reader announces for the row, in the order the eye
    /// reads it (UI plan §4, Phase 8): "Unread, from Alice, Lunch on
    /// Friday, 10:42, has attachments". A draft or outgoing message reads
    /// its recipients and its status instead of a sender.
    pub(super) fn accessible_label(&self) -> String {
        if self.hidden {
            return self.hidden_accessible_label();
        }
        let mut parts = Vec::new();
        if self.unread {
            parts.push("Unread".to_owned());
        }
        if self.is_flagged {
            parts.push("Flagged".to_owned());
        }
        if self.incoming {
            parts.push(format!("from {}", self.sender));
        } else {
            parts.push(self.sender.clone());
        }
        parts.push(self.subject.clone());
        if !self.incoming {
            parts.push(self.snippet.clone());
        }
        parts.push(self.date.clone());
        if self.message_count > 1 {
            parts.push(format!("{} messages", self.message_count));
        }
        if self.has_attachments {
            parts.push("has attachments".to_owned());
        }
        if let Some(label) = &self.label {
            // "Archive • on server" reads better without the bullet.
            parts.push(format!("in {}", label.replace(" \u{2022} ", ", ")));
        }
        if let Some(account) = &self.account {
            parts.push(account.name.clone());
        }
        if let Some(note) = self.note {
            parts.push(note.to_lowercase());
        }
        parts.join(", ")
    }

    /// A hidden row's announcement: that it is hidden, then only what it
    /// still shows ("Hidden message, unread, flagged, 10:42, has
    /// attachments").
    fn hidden_accessible_label(&self) -> String {
        let mut parts = vec![HIDDEN_ROW_LABEL.to_owned()];
        if self.unread {
            parts.push("unread".to_owned());
        }
        if self.is_flagged {
            parts.push("flagged".to_owned());
        }
        if self.snippet_tone == SnippetTone::Danger {
            parts.push("needs attention".to_owned());
        }
        parts.push(self.date.clone());
        if self.has_attachments {
            parts.push("has attachments".to_owned());
        }
        if let Some(note) = self.note {
            parts.push(note.to_lowercase());
        }
        parts.join(", ")
    }

    /// Expose `shell`, the row's clickable box, as option `index` of
    /// `count` in a list box. `cursor` marks the row the arrow keys move
    /// from while the list has focus, which a screen reader reads as
    /// focused. The preview line and full date are its description.
    pub(super) fn accessible(
        &self,
        shell: Stateful<gpui::Div>,
        selected: bool,
        cursor: bool,
        index: usize,
        count: usize,
    ) -> Stateful<gpui::Div> {
        let description = if self.incoming && !self.snippet.trim().is_empty() {
            format!("{}. {}", self.snippet, self.date_tooltip)
        } else {
            self.date_tooltip.clone()
        };
        shell
            .accessible(Role::ListBoxOption, self.accessible_label())
            .aria_description(description)
            .aria_selected(selected)
            .aria_position_in_set(index + 1)
            .aria_size_of_set(count)
            .when(cursor, |this| this.aria_active_descendant())
    }

    /// A test selector for one part of the row: `{id}-{part}`.
    fn part(&self, part: &str) -> String {
        format!("{}-{part}", self.id)
    }
}

/// The sender line of an outgoing message ("To: Priya Raman +2"), and
/// the name and address its avatar uses: the first recipient's, or the
/// sending identity's while there is none.
///
/// `summary` is the store's recipient summary: the first recipient, then
/// " +N" for the others, or "(no recipients)".
fn recipient_line(summary: &str, identity_name: &str) -> (String, String, Option<String>) {
    let summary = summary.trim();
    let (first, others) = match summary.rsplit_once(" +") {
        Some((first, others)) if others.parse::<usize>().is_ok() => (first, format!(" +{others}")),
        _ => (summary, String::new()),
    };
    match parse_address_list(first).into_iter().next() {
        Some(first) if summary != "(no recipients)" => {
            let name = first.display_name().to_owned();
            (format!("To: {name}{others}"), name, first.email)
        }
        _ => (
            "No recipients yet".to_owned(),
            identity_name.to_owned(),
            None,
        ),
    }
}

/// How sending a queued message is going, in plain words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutboxStatus {
    pub(crate) text: String,
    /// The last attempt failed.
    pub(crate) failed: bool,
    /// Offer "Retry now": the message is waiting for a retry, or gave up.
    pub(crate) can_retry: bool,
    /// The server refused the account's sign-in: offer Re-authenticate
    /// instead of Retry now, which cannot help until then.
    pub(crate) needs_reauth: bool,
    /// A recipient's key no longer matches their contact card: offer to
    /// trust the new key instead of Retry now, which stops again.
    pub(crate) key_change: Option<PinnedKeyChanged>,
    /// Zmail remembers a recipient as encrypt-required and has no key to
    /// encrypt to: offer sending again or forgetting the saved keys
    /// instead of Retry now.
    pub(crate) saved_keys: Option<EncryptionKeyMissing>,
}

/// "Sending…", "Failed — retrying in 5 min", "Couldn't send" and so on,
/// instead of the job's state name and attempt count.
pub(crate) fn outbox_status(
    job: &OutboxJobSummary,
    now: &zmail_core::time::ZonedDateTime,
    hour_cycle: HourCycle,
) -> OutboxStatus {
    let status = |text: &str, failed, can_retry| OutboxStatus {
        text: text.to_owned(),
        failed,
        can_retry,
        needs_reauth: false,
        key_change: None,
        saved_keys: None,
    };
    let refused = job
        .last_error_message
        .as_deref()
        .and_then(ReauthReason::of_message)
        .is_some();
    let key_change = job
        .last_error_message
        .as_deref()
        .and_then(PinnedKeyChanged::of_message);
    let saved_keys = job
        .last_error_message
        .as_deref()
        .and_then(EncryptionKeyMissing::of_message);
    match job.state {
        OutboxJobState::Failed if refused => OutboxStatus {
            needs_reauth: true,
            ..status("Sign in again to send", true, false)
        },
        OutboxJobState::Failed if key_change.is_some() => OutboxStatus {
            key_change,
            ..status("A recipient\u{2019}s key changed", true, false)
        },
        OutboxJobState::Failed if saved_keys.is_some() => OutboxStatus {
            saved_keys,
            ..status("Can\u{2019}t encrypt to a recipient", true, false)
        },
        // Send Later: waiting on this device for the time chosen.
        OutboxJobState::Queued if job.scheduled_for().is_some() => {
            let at = job.scheduled_for().unwrap_or_else(|| now.into());
            status(&scheduled_status(at, now, hour_cycle), false, false)
        }
        OutboxJobState::Queued => status("Waiting to send", false, false),
        OutboxJobState::Sending => status("Sending\u{2026}", false, false),
        OutboxJobState::Sent => status("Sent", false, false),
        // Zmail stopped mid-send and the server can't say whether it went:
        // the tooltip says to check Sent before Retry.
        OutboxJobState::Failed
            if job
                .last_error_message
                .as_deref()
                .is_some_and(is_interrupted_send) =>
        {
            status("Sending interrupted, check Sent", true, true)
        }
        OutboxJobState::Failed => status("Couldn\u{2019}t send", true, true),
        OutboxJobState::Retrying => {
            let wait = job
                .next_attempt_at
                .as_deref()
                .and_then(parse_timestamp)
                .map(|at| at.seconds_since(now.into()));
            let text = match wait {
                Some(wait) if wait > 0 => {
                    format!("Failed, retrying in {}", short_duration(wait))
                }
                _ => "Failed, retrying now".to_owned(),
            };
            OutboxStatus {
                text,
                failed: true,
                can_retry: true,
                needs_reauth: false,
                key_change: None,
                saved_keys: None,
            }
        }
    }
}

/// "Scheduled for Tomorrow, 08:00": when a Send Later message goes, in
/// the viewer's time zone.
pub(crate) fn scheduled_status(
    at: zmail_core::time::Stamp,
    now: &zmail_core::time::ZonedDateTime,
    hour_cycle: HourCycle,
) -> String {
    format!(
        "Scheduled for {}",
        zmail_core::time::format_wake_time(at, now, hour_cycle)
    )
}

/// "30 sec", "5 min", "2 h", "3 days": rounded up, so a wait never
/// reads shorter than it is.
fn short_duration(seconds: i64) -> String {
    let seconds = seconds.max(1);
    let ceil = |unit: i64| (seconds + unit - 1) / unit;
    if seconds < 60 {
        format!("{seconds} sec")
    } else if seconds < 60 * 60 {
        format!("{} min", ceil(60))
    } else if seconds < 24 * 60 * 60 {
        format!("{} h", ceil(60 * 60))
    } else {
        count_noun(ceil(24 * 60 * 60) as usize, "day", "days")
    }
}

/// The subject to show; an empty one reads "(no subject)".
pub(super) fn display_subject(subject: &str) -> &str {
    if subject.trim().is_empty() {
        "(no subject)"
    } else {
        subject
    }
}

/// The clickable box around a row's content: the density's height and
/// padding, the divider and the resting, selected and hover backgrounds.
/// The list adds the click, hover and selection handlers.
pub(super) fn row_shell(
    id: SharedString,
    selected: bool,
    list_focused: bool,
    density: DensityTokens,
    colors: &UiColors,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .w_full()
        .h(px(density.message_row_height))
        .px(px(density.message_row_padding_x))
        .py(px(density.message_row_padding_y))
        .cursor_pointer()
        .border_b_1()
        .border_color(rgb(colors.border))
        .bg(rgb(row_background(selected, list_focused, colors)))
        .text_color(rgb(row_colors(selected, list_focused, colors).foreground))
        .hover_bg(selected, colors)
}

/// A row's content. `quick_actions`, when given, takes the date's place.
pub(super) fn row_content(
    row: MessageRow,
    quick_actions: Option<AnyElement>,
    density: DensityTokens,
    colors: &UiColors,
) -> AnyElement {
    if density.message_row_lines > 1 {
        comfortable_row(row, quick_actions, density, colors).into_any_element()
    } else {
        compact_row(row, quick_actions, density, colors).into_any_element()
    }
}

/// Three fixed-height lines beside the avatar. Every line has an explicit
/// height and truncates, so a row never grows past the density's height
/// and long text never pushes the date out of view.
fn comfortable_row(
    row: MessageRow,
    quick_actions: Option<AnyElement>,
    density: DensityTokens,
    colors: &UiColors,
) -> gpui::Div {
    let avatar = if row.hidden {
        placeholder_avatar(density, colors).into_any_element()
    } else {
        Avatar::new(row.avatar_name.clone())
            .when_some(row.avatar_address.clone(), |avatar, address| {
                avatar.address(address)
            })
            .size(density.avatar_size)
            .into_any_element()
    };
    let line = |height: f32| {
        div()
            .flex()
            .items_center()
            .gap_2()
            .w_full()
            .h(px(height))
            .line_height(px(height))
    };

    // The unread dot sits in the row's leading padding, level with the
    // sender, so the sender, subject and snippet line up.
    let dot = unread_indicator(&row, colors)
        .absolute()
        .left(px(
            -(density.message_row_padding_x + UNREAD_INDICATOR_SIZE) / 2.0
        ))
        .top(px((density.text(ROW_SENDER_LINE_HEIGHT)
            - UNREAD_INDICATOR_SIZE)
            / 2.0));

    div()
        .relative()
        .flex()
        .items_start()
        .gap(px(density.row_gap))
        .size_full()
        .child(dot)
        .when(density.show_avatar, |this| {
            this.child(
                div()
                    .flex_none()
                    .debug_selector({
                        let part = row.part(if row.hidden {
                            "hidden-avatar"
                        } else {
                            "avatar"
                        });
                        move || part
                    })
                    .child(avatar),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(density.message_row_line_gap))
                .child(
                    line(density.text(ROW_SENDER_LINE_HEIGHT))
                        .child(sender(&row, colors).flex_1())
                        .children(thread_count(&row))
                        .child(trailing(&row, quick_actions, colors)),
                )
                .child(
                    line(density.text(ROW_TITLE_LINE_HEIGHT))
                        .child(if row.hidden {
                            placeholder(
                                &row,
                                PlaceholderPart::Subject,
                                ROW_TITLE_LINE_HEIGHT,
                                colors,
                            )
                        } else {
                            div()
                                .flex_1()
                                .min_w_0()
                                .type_style(TYPE_BODY)
                                .line_height(rems_from_px(ROW_TITLE_LINE_HEIGHT))
                                .ellipsis()
                                .child(highlighted(
                                    &row.subject,
                                    &row.matches.subject,
                                    None,
                                    colors,
                                ))
                        })
                        .children(status_icons(&row, colors)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .w_full()
                        .h(rems_from_px(ROW_PREVIEW_LINE_HEIGHT))
                        .children(status_alert(&row, colors))
                        .child(if row.hidden {
                            placeholder(
                                &row,
                                PlaceholderPart::Preview,
                                ROW_PREVIEW_LINE_HEIGHT,
                                colors,
                            )
                        } else {
                            div()
                                .flex_1()
                                .min_w_0()
                                .type_style(TYPE_BODY)
                                .line_height(rems_from_px(ROW_PREVIEW_LINE_HEIGHT))
                                .text_color(rgb(snippet_color(&row, colors)))
                                .ellipsis()
                                .child(highlighted(
                                    &row.snippet,
                                    &row.matches.snippet,
                                    None,
                                    colors,
                                ))
                        }),
                ),
        )
}

/// One line: sender, subject and snippet, then the icons and the date.
fn compact_row(
    row: MessageRow,
    quick_actions: Option<AnyElement>,
    density: DensityTokens,
    colors: &UiColors,
) -> gpui::Div {
    let line_height = density.message_row_line_height;
    div()
        .flex()
        .items_center()
        .gap(px(density.row_gap))
        .size_full()
        .line_height(px(line_height))
        .child(unread_indicator(&row, colors))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .w(relative(COMPACT_SENDER_WIDTH))
                .min_w_0()
                .child(sender(&row, colors).flex_1())
                .children(thread_count(&row)),
        )
        .child(if row.hidden {
            placeholder(
                &row,
                PlaceholderPart::Subject,
                ROW_TITLE_LINE_HEIGHT,
                colors,
            )
        } else {
            div()
                .flex_1()
                .min_w_0()
                .type_style(TYPE_BODY)
                .line_height(px(line_height))
                .ellipsis()
                .child(subject_and_snippet(&row, colors))
        })
        .children(status_alert(&row, colors))
        .children(status_icons(&row, colors))
        .child(trailing(&row, quick_actions, colors))
}

/// "Subject · snippet" as one text run, the snippet muted, so the line
/// truncates as a whole.
fn subject_and_snippet(row: &MessageRow, colors: &UiColors) -> StyledText {
    let snippet = row.snippet.trim();
    if snippet.is_empty() {
        return highlighted(&row.subject, &row.matches.subject, None, colors);
    }
    let text = format!("{}{COMPACT_SNIPPET_SEPARATOR}{snippet}", row.subject);
    let muted = HighlightStyle {
        color: Some(rgb(snippet_color(row, colors)).into()),
        ..HighlightStyle::default()
    };
    // The snippet's matches, moved to where its trimmed text starts.
    let lead = row.snippet.len() - row.snippet.trim_start().len();
    let start = row.subject.len() + COMPACT_SNIPPET_SEPARATOR.len();
    let matches = row
        .matches
        .subject
        .iter()
        .cloned()
        .chain(row.matches.snippet.iter().filter_map(|range| {
            let from = range.start.max(lead) - lead;
            let to = range.end.saturating_sub(lead).min(snippet.len());
            (from < to).then(|| start + from..start + to)
        }))
        .collect::<Vec<_>>();
    highlighted(
        &text,
        &matches,
        Some((row.subject.len()..text.len(), muted)),
        colors,
    )
}

/// `text` with its search `matches` marked: bold, in the row's text colour,
/// on the warning tint (on the focused selection's accent fill the tint
/// would clash, so bold and underlined instead). `base` styles one stretch
/// of the rest, such as a compact row's muted snippet.
fn highlighted(
    text: &str,
    matches: &[Range<usize>],
    base: Option<(Range<usize>, HighlightStyle)>,
    colors: &UiColors,
) -> StyledText {
    let on_selection = colors.background == colors.selection_background;
    let matched = HighlightStyle {
        color: Some(rgb(colors.foreground).into()),
        font_weight: Some(FontWeight::BOLD),
        background_color: (!on_selection).then(|| rgb(colors.warning_background).into()),
        underline: on_selection.then(|| gpui::UnderlineStyle {
            thickness: px(1.),
            color: Some(rgb(colors.foreground).into()),
            wavy: false,
        }),
        ..HighlightStyle::default()
    };
    // Sorted, non-overlapping runs: the matches, and the base style in
    // the gaps between them.
    let mut runs = Vec::new();
    let mut at = 0;
    let gap = |from: usize, to: usize, runs: &mut Vec<(Range<usize>, HighlightStyle)>| {
        if let Some((range, style)) = &base {
            let (from, to) = (from.max(range.start), to.min(range.end));
            if from < to {
                runs.push((from..to, *style));
            }
        }
    };
    for range in matches {
        if range.start < at || range.end > text.len() {
            continue;
        }
        gap(at, range.start, &mut runs);
        runs.push((range.clone(), matched));
        at = range.end;
    }
    gap(at, text.len(), &mut runs);
    StyledText::new(text.to_owned()).with_highlights(runs)
}

fn snippet_color(row: &MessageRow, colors: &UiColors) -> u32 {
    match row.snippet_tone {
        SnippetTone::Muted => colors.muted,
        SnippetTone::Danger => colors.danger,
    }
}

/// The alert icon of a status that needs attention, in the status's
/// colour, so a failed row does not say so by colour alone (WCAG 1.4.1):
/// on the focused selection the status takes the selection foreground
/// like the rest of the row, and the icon still marks it.
fn status_alert(row: &MessageRow, colors: &UiColors) -> Option<gpui::Div> {
    (row.snippet_tone == SnippetTone::Danger).then(|| {
        div()
            .flex_none()
            .debug_selector({
                let part = row.part("alert");
                move || part
            })
            .child(icon(
                "alert-circle",
                ICON_SIZE_SM,
                snippet_color(row, colors),
            ))
    })
}

fn sender(row: &MessageRow, colors: &UiColors) -> gpui::Div {
    if row.hidden {
        return placeholder(row, PlaceholderPart::Sender, ROW_SENDER_LINE_HEIGHT, colors);
    }
    div()
        .min_w_0()
        .type_style(if row.unread {
            TYPE_BODY_STRONG
        } else {
            TYPE_BODY
        })
        .line_height(rems_from_px(ROW_SENDER_LINE_HEIGHT))
        .text_color(rgb(colors.foreground))
        .ellipsis()
        .child(row.sender.clone())
}

/// Widths a hidden row's bars take, in percent of their line: a few
/// lengths, picked by the row's id, so the list does not look uniform and
/// says nothing about the text it hides.
fn placeholder_widths(part: PlaceholderPart) -> &'static [usize] {
    match part {
        PlaceholderPart::Sender => &[40, 55, 70],
        PlaceholderPart::Subject => &[45, 60, 75, 90],
        PlaceholderPart::Preview => &[55, 70, 85],
    }
}

/// The colour of a hidden row's bars and avatar: the foreground faintly
/// over the background, as the loading skeleton draws.
fn placeholder_color(colors: &UiColors) -> u32 {
    blend_over(colors.foreground, 0x1F, colors.background)
}

/// A hidden row's bar for `part`, on a line `line_height` tall: a solid
/// rounded bar in a box that fills the line, with no text in it.
fn placeholder(
    row: &MessageRow,
    part: PlaceholderPart,
    line_height: f32,
    colors: &UiColors,
) -> gpui::Div {
    let width = placeholder_length(row.placeholder_seed(), part, placeholder_widths(part));
    let name = match part {
        PlaceholderPart::Sender => "hidden-sender",
        PlaceholderPart::Subject => "hidden-subject",
        PlaceholderPart::Preview => "hidden-preview",
    };
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .h(rems_from_px(line_height))
        .debug_selector({
            let part = row.part(name);
            move || part
        })
        .child(
            div()
                .w(relative(width as f32 / 100.0))
                .h(rems_from_px(line_height * 0.5))
                .rounded(px(RADIUS_SM))
                .bg(rgb(placeholder_color(colors))),
        )
}

/// A hidden row's avatar: a plain circle, with no initials or colour from
/// the sender.
fn placeholder_avatar(density: DensityTokens, colors: &UiColors) -> gpui::Div {
    div()
        .size(px(density.avatar_size))
        .rounded_full()
        .bg(rgb(placeholder_color(colors)))
}

/// The unread dot. In compact rows read rows keep its space, so senders
/// line up.
fn unread_indicator(row: &MessageRow, colors: &UiColors) -> gpui::Div {
    div()
        .flex_none()
        .size(px(UNREAD_INDICATOR_SIZE))
        .rounded_full()
        .when(row.unread, |this| {
            this.bg(rgb(colors.accent)).debug_selector({
                let part = row.part("unread");
                move || part
            })
        })
}

/// The thread-count pill, for threads of more than one message.
fn thread_count(row: &MessageRow) -> Option<gpui::Div> {
    (row.message_count > 1).then(|| {
        div()
            .flex_none()
            .debug_selector({
                let part = row.part("count");
                move || part
            })
            .child(Badge::count(row.message_count).tone(BadgeTone::Neutral))
    })
}

/// The account chip and label tag, then the flag and attachment icons.
fn status_icons(row: &MessageRow, colors: &UiColors) -> Vec<gpui::Div> {
    let mut icons = Vec::new();
    if let Some(account) = row.account.clone() {
        icons.push(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .max_w(relative(0.4))
                .debug_selector({
                    let part = row.part("account");
                    move || part
                })
                .child(account_dot(account.color))
                .when(!account.name.is_empty(), |this| {
                    this.child(
                        div()
                            .min_w_0()
                            .type_style(TYPE_CAPTION)
                            .text_color(rgb(colors.muted))
                            .ellipsis()
                            .child(account.name),
                    )
                }),
        );
    }
    if let Some(label) = row.label.clone() {
        icons.push(
            div()
                .flex_none()
                .max_w(relative(0.4))
                .type_style(TYPE_CAPTION)
                .text_color(rgb(colors.muted))
                .ellipsis()
                .child(label),
        );
    }
    if let Some(note) = row.note {
        icons.push(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .debug_selector({
                    let part = row.part("note");
                    move || part
                })
                .type_style(TYPE_CAPTION)
                .text_color(rgb(colors.muted))
                .child(icon("bell", ICON_SIZE_SM, colors.muted))
                .child(note),
        );
    }
    let glyph = |part: &str, name: &'static str, color: u32| {
        div()
            .flex_none()
            .debug_selector({
                let part = row.part(part);
                move || part
            })
            .child(icon(name, ICON_SIZE_SM, color))
    };
    if row.is_flagged {
        icons.push(glyph("flag", "flag", colors.warning));
    }
    if row.has_attachments {
        icons.push(glyph("attachment", "paperclip", colors.muted));
    }
    icons
}

/// The date, or the quick actions in its place.
fn trailing(row: &MessageRow, quick_actions: Option<AnyElement>, colors: &UiColors) -> AnyElement {
    match quick_actions {
        Some(actions) => div()
            .flex()
            .flex_none()
            .items_center()
            .debug_selector({
                let part = row.part("actions");
                move || part
            })
            .child(actions)
            .into_any_element(),
        None => div()
            .id(SharedString::from(row.part("date")))
            .debug_selector({
                let part = row.part("date");
                move || part
            })
            .flex_none()
            .whitespace_nowrap()
            .type_style(TYPE_CAPTION)
            .text_color(rgb(colors.muted))
            .with_tooltip(row.date_tooltip.clone(), None)
            .child(row.date.clone())
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zmail_core::reauth::ReauthRequired;

    fn thread(message_count: usize, participants: &str) -> ThreadSummary {
        ThreadSummary {
            id: 7,
            mailbox_id: 1,
            account_id: 1,
            subject: "Q4 roadmap review".to_owned(),
            latest_sender: "Priya Raman <priya.raman@example.org>".to_owned(),
            participants: participants.to_owned(),
            preview: "Thanks Marcus".to_owned(),
            message_count,
            unread_count: 1,
            is_flagged: true,
            has_attachments: true,
            latest_message_at: "2026-03-20T09:15:00Z".to_owned(),
        }
    }

    fn row(thread: &ThreadSummary) -> MessageRow {
        let now = zmail_core::time::now();
        MessageRow::thread(
            "thread-row-7".into(),
            thread,
            &["me@example.org"],
            &now,
            HourCycle::H24,
        )
    }

    #[test]
    fn a_reminder_that_came_due_says_no_reply_yet_and_a_waiting_one_says_when_in_its_view() {
        let now = zmail_core::time::clock_at("2026-12-02T09:00:00+00:00").expect("a time");
        let mut due = row(&thread(1, ""));
        let date = due.date.clone();
        follow_up_row(
            &mut due,
            Some(&FollowUpState::NoReplyYet),
            false,
            &now,
            HourCycle::H24,
        );
        assert_eq!(due.note, Some(NO_REPLY_YET));
        assert_eq!(due.date, date, "it keeps its own date");
        assert!(due.accessible_label().ends_with(", no reply yet"));
        assert_eq!(due.clone().hidden().note, Some(NO_REPLY_YET));

        let waiting = FollowUpState::Waiting {
            remind_at: "2026-12-04T08:00:00Z".to_owned(),
        };
        let mut quiet = row(&thread(1, ""));
        follow_up_row(&mut quiet, Some(&waiting), false, &now, HourCycle::H24);
        assert_eq!(
            quiet,
            row(&thread(1, "")),
            "a waiting one is quiet elsewhere"
        );

        let mut listed = row(&thread(1, ""));
        follow_up_row(&mut listed, Some(&waiting), true, &now, HourCycle::H24);
        assert_eq!(listed.date, "Fri, 08:00");
        assert_eq!(
            listed.date_tooltip,
            "Reminds you Fri 4 Dec 2026, 08:00 if no reply"
        );
        assert_eq!(listed.note, None);
    }

    #[test]
    fn a_snoozed_row_says_when_it_comes_back_or_that_it_was_snoozed_elsewhere() {
        let now = zmail_core::time::clock_at("2026-12-02T09:00:00+00:00").expect("a time");
        let mut here = row(&thread(1, ""));
        snoozed_row(
            &mut here,
            Some(&"2026-12-03T08:00:00Z".to_owned()),
            &now,
            HourCycle::H24,
        );
        assert_eq!(here.date, "Tomorrow, 08:00");
        assert_eq!(here.date_tooltip, "Comes back Thu 3 Dec 2026, 08:00");
        assert_eq!(here.label, None);

        let mut elsewhere = row(&thread(1, ""));
        snoozed_row(&mut elsewhere, None, &now, HourCycle::H24);
        assert_eq!(elsewhere.date, "Other device");
        assert!(
            elsewhere
                .date_tooltip
                .starts_with("Snoozed on another device")
        );
        assert_eq!(elsewhere.label, None);
    }

    #[test]
    fn a_single_message_shows_its_sender() {
        let row = row(&thread(1, "Priya Raman <priya.raman@example.org>"));
        assert_eq!(row.sender, "Priya Raman");
        assert_eq!(row.avatar_name, "Priya Raman");
        assert_eq!(
            row.avatar_address.as_deref(),
            Some("priya.raman@example.org")
        );
        assert!(row.unread);
    }

    #[test]
    fn a_thread_lists_its_participants_and_counts_in_the_pill() {
        let row = row(&thread(
            3,
            "Priya Raman <priya.raman@example.org>, Me <me@example.org>",
        ));
        // The count is the pill's job, not the sender line's.
        assert_eq!(row.sender, "Priya, me");
        assert_eq!(row.message_count, 3);
        // The avatar is the latest sender's.
        assert_eq!(row.avatar_name, "Priya Raman");
    }

    #[test]
    fn empty_subjects_read_no_subject() {
        let mut summary = thread(1, "");
        summary.subject = "  ".to_owned();
        assert_eq!(row(&summary).subject, "(no subject)");
    }

    #[test]
    fn the_accessible_label_reads_the_row() {
        let row = row(&thread(3, "Priya Raman <priya.raman@example.org>"));
        let label = row.accessible_label();
        assert_eq!(
            label,
            format!(
                "Unread, Flagged, from Priya Raman, Q4 roadmap review, {}, 3 messages, has attachments",
                row.date
            )
        );
    }

    /// Privacy mode (ADR 0010): a hidden row keeps its markers and date
    /// and drops every text it would lay out, read out or show in a
    /// tooltip.
    #[test]
    fn a_hidden_row_keeps_its_markers_and_drops_its_text() {
        let mut row = row(&thread(
            3,
            "Priya Raman <priya.raman@example.org>, Me <me@example.org>",
        ));
        row.label = Some("Archive".to_owned());
        row.account = Some(RowAccount {
            id: 4,
            name: "Work".to_owned(),
            color: AccountColor::Violet,
        });
        let date = row.date.clone();
        let hidden = row.clone().hidden_when(true);
        assert!(hidden.hidden);
        for text in [
            &hidden.sender,
            &hidden.avatar_name,
            &hidden.subject,
            &hidden.snippet,
        ] {
            assert!(text.is_empty(), "{text:?} is dropped");
        }
        assert_eq!(hidden.avatar_address, None);
        assert_eq!(hidden.label, None);
        assert_eq!(hidden.message_count, 0, "the thread count is text too");
        assert_eq!(hidden.matches, RowMatches::default());
        let account = hidden.account.clone().expect("the account's colour stays");
        assert_eq!(
            (account.id, account.color, account.name.as_str()),
            (4, AccountColor::Violet, "")
        );
        assert_eq!(hidden.date_tooltip, date, "the tooltip is the date");
        assert!(hidden.unread && hidden.is_flagged && hidden.has_attachments);
        assert_eq!(
            hidden.accessible_label(),
            format!("Hidden message, unread, flagged, {date}, has attachments")
        );
        assert_eq!(
            row.clone().hidden_when(false),
            row,
            "shown rows are untouched"
        );
    }

    /// An Outbox row's tooltip is the server's error, which can name a
    /// recipient: a hidden row's is its date.
    #[test]
    fn a_hidden_outbox_row_keeps_the_error_out_of_its_tooltip() {
        let now = zmail_core::time::now();
        let mut job = job(OutboxJobState::Failed, None);
        job.last_error_message = Some("550 ana.lawyer@example.org: no such user".to_owned());
        let row = MessageRow::outbox_job("outbox-row-1".into(), &job, None, &now, HourCycle::H24);
        assert!(row.date_tooltip.contains("ana.lawyer"));
        let hidden = row.hidden_when(true);
        assert!(!hidden.date_tooltip.contains("ana.lawyer"));
        assert!(!hidden.accessible_label().contains("ana.lawyer"));
        assert!(hidden.accessible_label().contains("needs attention"));
    }

    /// The announcement from UI plan §4, Phase 8, built from a stored
    /// thread summary as the list builds it.
    #[test]
    fn a_thread_summary_reads_as_the_plan_describes() {
        let received = "2026-03-20T10:42:00Z";
        let now = zmail_core::time::clock_at(received)
            .expect("valid timestamp")
            .with_time_zone(zmail_core::time::system_zone());
        let summary = ThreadSummary {
            id: 9,
            mailbox_id: 1,
            account_id: 1,
            subject: "Lunch on Friday".to_owned(),
            latest_sender: "Alice <alice@example.org>".to_owned(),
            participants: "Alice <alice@example.org>".to_owned(),
            preview: "Are you free?".to_owned(),
            message_count: 1,
            unread_count: 1,
            is_flagged: false,
            has_attachments: true,
            latest_message_at: received.to_owned(),
        };
        let row = MessageRow::thread(
            "thread-row-9".into(),
            &summary,
            &["me@example.org"],
            &now,
            HourCycle::H24,
        );
        // Mail from today shows its time: 10:42 in UTC, whatever the
        // local zone makes of it here.
        assert!(row.date.contains(':'), "{}", row.date);
        assert_eq!(
            row.accessible_label(),
            format!(
                "Unread, from Alice, Lunch on Friday, {}, has attachments",
                row.date
            )
        );

        let mut read = summary.clone();
        read.unread_count = 0;
        read.has_attachments = false;
        read.message_count = 4;
        let row = MessageRow::thread(
            "thread-row-9".into(),
            &read,
            &["me@example.org"],
            &now,
            HourCycle::H24,
        );
        assert_eq!(
            row.accessible_label(),
            format!("from Alice, Lunch on Friday, {}, 4 messages", row.date)
        );
    }

    #[test]
    fn search_hits_are_labelled_with_their_mailbox() {
        let now = zmail_core::time::now();
        let hit = SearchHit {
            account_id: 1,
            mailbox_id: 1,
            mailbox_name: "Archive".to_owned(),
            thread_id: 2,
            subject: String::new(),
            latest_sender: "kai@example.org".to_owned(),
            participants: String::new(),
            preview: String::new(),
            unread_count: 0,
            is_flagged: false,
            has_attachments: false,
            latest_message_at: "2026-03-20T09:15:00Z".to_owned(),
            from_server: true,
        };
        let row = MessageRow::search_hit(
            "search-row-2".into(),
            &hit,
            &SearchHighlighter::new("kai"),
            &now,
            HourCycle::H24,
        );
        assert_eq!(row.sender, "kai@example.org");
        assert_eq!(row.subject, "(no subject)");
        assert_eq!(row.label.as_deref(), Some("Archive \u{2022} on server"));
        assert!(!row.unread);
        assert!(
            row.accessible_label().ends_with(", in Archive, on server"),
            "{}",
            row.accessible_label()
        );
    }

    #[test]
    fn search_hits_mark_the_query_in_subject_and_snippet() {
        let now = zmail_core::time::now();
        let hit = SearchHit {
            account_id: 1,
            mailbox_id: 1,
            mailbox_name: "Inbox".to_owned(),
            thread_id: 2,
            subject: "Budget review".to_owned(),
            latest_sender: "kai@example.org".to_owned(),
            participants: String::new(),
            preview: "Please review the budget spreadsheet".to_owned(),
            unread_count: 1,
            is_flagged: false,
            has_attachments: false,
            latest_message_at: "2026-03-20T09:15:00Z".to_owned(),
            from_server: false,
        };
        let row = MessageRow::search_hit(
            "search-row-2".into(),
            &hit,
            &SearchHighlighter::new("budg -review"),
            &now,
            HourCycle::H24,
        );
        assert_eq!(row.matches.subject, vec![0..6]);
        assert_eq!(row.matches.snippet, vec![18..24]);
        assert_eq!(&row.snippet[18..24], "budget");
    }

    fn job(state: OutboxJobState, next_attempt_at: Option<&str>) -> OutboxJobSummary {
        OutboxJobSummary {
            id: 3,
            draft_id: 4,
            account_id: 1,
            state,
            attempt_count: 3,
            next_attempt_at: next_attempt_at.map(str::to_owned),
            last_error_message: Some("421 4.7.0 try again later".to_owned()),
            send_at: None,
        }
    }

    #[test]
    fn a_scheduled_message_says_when_it_goes() {
        // Wednesday 2 December 2026, 10:00 UTC.
        let now = zmail_core::time::clock_at("2026-12-02T10:00:00Z").expect("a timestamp");
        let scheduled = OutboxJobSummary {
            state: OutboxJobState::Queued,
            attempt_count: 0,
            last_error_message: None,
            next_attempt_at: Some("2026-12-03T08:00:00Z".to_owned()),
            send_at: Some("2026-12-03T08:00:00Z".to_owned()),
            ..job(OutboxJobState::Queued, None)
        };
        let status = outbox_status(&scheduled, &now, HourCycle::H24);
        assert_eq!(status.text, "Scheduled for Tomorrow, 08:00");
        assert!(!status.failed && !status.can_retry);
        assert_eq!(
            outbox_status(&scheduled, &now, HourCycle::H12).text,
            "Scheduled for Tomorrow, 8:00 AM"
        );
        // Once it has started sending it reads as any other send.
        let sending = OutboxJobSummary {
            state: OutboxJobState::Sending,
            ..scheduled.clone()
        };
        assert_eq!(
            outbox_status(&sending, &now, HourCycle::H24).text,
            "Sending\u{2026}"
        );
    }

    #[test]
    fn outbox_status_reads_in_plain_words() {
        let now = zmail_core::time::clock_at("2026-10-18T10:00:00Z")
            .expect("a timestamp")
            .with_time_zone(zmail_core::time::system_zone());
        let text =
            |state, next: Option<&str>| outbox_status(&job(state, next), &now, HourCycle::H24).text;
        assert_eq!(text(OutboxJobState::Queued, None), "Waiting to send");
        assert_eq!(text(OutboxJobState::Sending, None), "Sending\u{2026}");
        assert_eq!(
            text(OutboxJobState::Retrying, Some("2026-10-18T10:05:00Z")),
            "Failed, retrying in 5 min"
        );
        assert_eq!(
            text(OutboxJobState::Retrying, Some("2026-10-18T10:04:01Z")),
            "Failed, retrying in 5 min",
            "waits round up"
        );
        assert_eq!(
            text(OutboxJobState::Retrying, Some("2026-10-18T10:00:30Z")),
            "Failed, retrying in 30 sec"
        );
        assert_eq!(
            text(OutboxJobState::Retrying, Some("2026-10-18T12:00:00Z")),
            "Failed, retrying in 2 h"
        );
        assert_eq!(
            text(OutboxJobState::Retrying, Some("2026-10-18T09:00:00Z")),
            "Failed, retrying now"
        );
        assert_eq!(text(OutboxJobState::Failed, None), "Couldn\u{2019}t send");
        // No state names, attempt counts, job ids or dashes.
        for state in [
            OutboxJobState::Queued,
            OutboxJobState::Sending,
            OutboxJobState::Retrying,
            OutboxJobState::Failed,
        ] {
            let status = text(state, Some("2026-10-18T10:05:00Z"));
            assert!(
                !status.contains("attempt") && !status.contains('3'),
                "{status}"
            );
            assert!(!status.contains('\u{2014}'), "{status}");
        }
        let failed = outbox_status(&job(OutboxJobState::Failed, None), &now, HourCycle::H24);
        assert!(failed.failed && failed.can_retry);
        let sending = outbox_status(&job(OutboxJobState::Sending, None), &now, HourCycle::H24);
        assert!(!sending.failed && !sending.can_retry);
        assert!(!failed.needs_reauth && !sending.needs_reauth);
    }

    #[test]
    fn a_refused_sign_in_asks_to_sign_in_again_instead_of_retrying() {
        let now = zmail_core::time::clock_at("2026-10-18T10:00:00Z")
            .expect("a timestamp")
            .with_time_zone(zmail_core::time::system_zone());
        let mut refused = job(OutboxJobState::Failed, None);
        refused.last_error_message = Some(
            ReauthRequired::new(
                ReauthReason::SendRefused,
                "535 5.7.3 Authentication unsuccessful",
            )
            .to_string(),
        );
        let status = outbox_status(&refused, &now, HourCycle::H24);
        assert_eq!(status.text, "Sign in again to send");
        assert!(status.failed && status.needs_reauth);
        assert!(!status.can_retry, "retrying the same sign-in cannot help");
    }

    #[test]
    fn an_interrupted_send_asks_to_check_sent_and_can_be_retried() {
        let now = zmail_core::time::clock_at("2026-10-18T10:00:00Z")
            .expect("a timestamp")
            .with_time_zone(zmail_core::time::system_zone());
        let mut interrupted = job(OutboxJobState::Failed, None);
        interrupted.last_error_message = Some(zmail_core::INTERRUPTED_SEND_MESSAGE.to_owned());
        let status = outbox_status(&interrupted, &now, HourCycle::H24);
        assert_eq!(status.text, "Sending interrupted, check Sent");
        assert!(status.failed && status.can_retry);
        assert!(!status.needs_reauth && status.key_change.is_none());
        let row = MessageRow::outbox_job("row".into(), &interrupted, None, &now, HourCycle::H24);
        assert_eq!(
            row.date_tooltip,
            zmail_core::INTERRUPTED_SEND_MESSAGE,
            "the whole sentence is a hover away"
        );
    }

    #[test]
    fn a_changed_recipient_key_asks_for_a_decision_instead_of_retrying() {
        let now = zmail_core::time::clock_at("2026-10-18T10:00:00Z")
            .expect("a timestamp")
            .with_time_zone(zmail_core::time::system_zone());
        let change =
            PinnedKeyChanged::new("kai@example.test", ["AB".repeat(20)], ["CD".repeat(20)]);
        let mut changed = job(OutboxJobState::Failed, None);
        changed.last_error_message = Some(change.to_string());
        let status = outbox_status(&changed, &now, HourCycle::H24);
        assert_eq!(status.text, "A recipient\u{2019}s key changed");
        assert!(status.failed && !status.needs_reauth);
        assert!(!status.can_retry, "retrying would stop again");
        assert_eq!(status.key_change, Some(change));
        // Only a failed job: a retry in progress is not a decision.
        changed.state = OutboxJobState::Retrying;
        assert_eq!(
            outbox_status(&changed, &now, HourCycle::H24).key_change,
            None
        );
    }

    #[test]
    fn a_missing_key_asks_to_fix_the_contact_or_forget_the_saved_keys() {
        let now = zmail_core::time::clock_at("2026-10-18T10:00:00Z")
            .expect("a timestamp")
            .with_time_zone(zmail_core::time::system_zone());
        let missing = zmail_core::key_change::EncryptionKeyMissing::new("kai@example.test");
        let mut failed = job(OutboxJobState::Failed, None);
        failed.last_error_message = Some(missing.to_string());
        let status = outbox_status(&failed, &now, HourCycle::H24);
        assert_eq!(status.text, "Can\u{2019}t encrypt to a recipient");
        assert!(status.failed && !status.needs_reauth);
        assert!(!status.can_retry, "the dialog offers sending again");
        assert_eq!(status.key_change, None);
        assert_eq!(status.saved_keys, Some(missing));
        failed.state = OutboxJobState::Retrying;
        assert_eq!(
            outbox_status(&failed, &now, HourCycle::H24).saved_keys,
            None
        );
    }

    #[test]
    fn outgoing_rows_name_their_recipients() {
        assert_eq!(
            recipient_line("Priya Raman <priya@example.org> +2", "Sam"),
            (
                "To: Priya Raman +2".to_owned(),
                "Priya Raman".to_owned(),
                Some("priya@example.org".to_owned())
            )
        );
        assert_eq!(
            recipient_line("kai@example.org", "Sam").0,
            "To: kai@example.org"
        );
        assert_eq!(
            recipient_line("(no recipients)", "Sam"),
            ("No recipients yet".to_owned(), "Sam".to_owned(), None)
        );
    }

    #[test]
    fn a_failed_outbox_row_says_so_in_the_danger_colour() {
        let now = zmail_core::time::now();
        let draft = DraftSummary {
            id: 4,
            account_id: 1,
            identity_id: 1,
            identity_name: "Sam".to_owned(),
            recipient_summary: "Priya Raman <priya@example.org>".to_owned(),
            subject: "Q4 estimates".to_owned(),
            attachment_count: 1,
            state: DraftState::Failed,
            updated_at: "2026-10-18T09:00:00Z".to_owned(),
        };
        let row = MessageRow::outbox_job(
            "outbox-row-3".into(),
            &job(OutboxJobState::Failed, None),
            Some(&draft),
            &now,
            HourCycle::H24,
        );
        assert_eq!(row.sender, "To: Priya Raman");
        assert_eq!(row.subject, "Q4 estimates");
        assert_eq!(row.snippet, "Couldn\u{2019}t send");
        assert_eq!(row.snippet_tone, SnippetTone::Danger);
        assert!(row.has_attachments);
        assert_eq!(row.date_tooltip, "421 4.7.0 try again later");

        let row = MessageRow::draft("draft-row-4".into(), &draft, &now, HourCycle::H24);
        assert_eq!(row.snippet, "Failed \u{2022} 1 attachment");
        assert_eq!(row.snippet_tone, SnippetTone::Danger);
    }
    /// The bundled dark and light themes, as the app loads them.
    fn bundled_colors() -> [UiColors; 2] {
        [zmail_theme::bundled::DARK, zmail_theme::bundled::LIGHT].map(|json| {
            let family = zmail_theme::ThemeFamily::from_json_str(json).expect("the theme parses");
            let theme = family.default_theme().expect("the theme has a variant");
            UiColors::from_theme(&family.summary(theme))
        })
    }

    #[test]
    fn a_selected_failed_row_draws_its_status_in_the_selection_foreground() {
        use crate::styles::contrast::{MIN_TEXT_CONTRAST, contrast_ratio};

        let mut row = row(&thread(1, ""));
        row.snippet_tone = SnippetTone::Danger;
        for colors in bundled_colors() {
            let check = |what: &str, fg: u32, bg: u32| {
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= MIN_TEXT_CONTRAST,
                    "{what}: #{fg:06X} on #{bg:06X} is {ratio:.2}:1"
                );
            };
            // On the focused selection's accent fill the status takes the
            // selection foreground, as the rest of the row does (#407).
            let selected = row_colors(true, true, &colors);
            assert_eq!(snippet_color(&row, &selected), colors.selection_foreground);
            check(
                "status on the focused selection",
                snippet_color(&row, &selected),
                row_background(true, true, &colors),
            );
            // Every text colour a row can use reads on that fill.
            for color in [
                selected.foreground,
                selected.muted,
                selected.accent,
                selected.warning,
                selected.danger,
                selected.success,
                selected.info,
            ] {
                check(
                    "row text on the focused selection",
                    color,
                    colors.selection_background,
                );
            }
            // Elsewhere it stays the danger colour: on the resting row, on
            // hover and on the grey selection of an unfocused list.
            let resting = row_colors(false, true, &colors);
            assert_eq!(snippet_color(&row, &resting), colors.danger);
            check(
                "status on a row",
                colors.danger,
                row_background(false, true, &colors),
            );
            check("status on hover", colors.danger, colors.hover_background);
            let unfocused = row_colors(true, false, &colors);
            assert_eq!(snippet_color(&row, &unfocused), colors.danger);
            check(
                "status on the unfocused selection",
                colors.danger,
                row_background(true, false, &colors),
            );
        }
    }
}
