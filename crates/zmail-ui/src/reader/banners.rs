//! The reader's banners on each message: the sender-safety banner and the
//! remote-content notice; over a conversation whose message bodies
//! could not be downloaded, one that says so with Retry, pointing at what
//! can fix it by the kind of failure (#718); and over a
//! conversation with a follow-up reminder (#138), when it comes due or
//! that no reply came, with Cancel Reminder or Dismiss.
//!
//! Remote content (ADR 0006, Rob's decision) is blocked by default. A
//! message that references any shows a neutral notice with "Load remote
//! content" (for that message, until Zmail quits) and "Always for this
//! sender" (stored per account and sender address); an always-allowed
//! sender's messages say so and offer "Block". A message whose sender
//! warrants a Caution or Danger warning (whether or not the user hid it),
//! or whose sender the user's mail server did not confirm (#139: a DMARC
//! pass, or an aligned SPF or DKIM pass, in its trusted
//! `Authentication-Results`), never offers "Always for this sender": only
//! this message's content can be loaded. An always-allowed sender's
//! unconfirmed message stays blocked (the store applies the choice to
//! confirmed mail only), and its notice says why. The text view itself never
//! loads anything: the choice is what HTML renderers are given.
//!
//! The notice also says how many of the message's remote images look
//! like trackers (#139: tiny or hidden images, or well-known open-tracking
//! addresses, judged by the sanitiser from the markup alone), quietly and
//! only when there are any. Trackers load with the rest when the user
//! allows remote content.
//!
//! Sender safety comes from `zmail_security::sender_safety` (#108), and
//! what the banner says from `zmail_security::sender_warning`, which the
//! terminal UI shows too. Each message gets at most one banner, at the
//! highest tier that applies:
//!
//! | Finding | Tier |
//! |---|---|
//! | The From domain imitates a well-known domain | Danger |
//! | The user's mail server says DMARC failed | Caution |
//! | The display name shows an address or website on another domain | Caution |
//! | The From domain mixes alphabets in one label | Caution |
//! | Reply-To is on an unrelated domain | Caution |
//! | The display name is a mailing list's `'member' via List` rewrite, sent from the list | Info |
//! | Reply-To is on a parent or subdomain of the From domain | Info |
//! | The From domain is written with international letters | Info |
//!
//! "Looks safe" hides the banner for that message only (stored with the
//! message); "Show details" shows the evidence the banner is based on.
//! With Settings → Privacy → Sender warnings on "Fewer warnings", Info
//! banners do not show; Caution and Danger always do.

use gpui::{AnyElement, IntoElement, SharedString, div, prelude::*};
use zmail_core::{
    ThreadMessage,
    follow_up::{FollowUpState, NO_REPLY_YET},
    participants::sender_identity,
    preferences::SenderWarnings,
    time::{HourCycle, format_wake_time, parse_timestamp},
};
use zmail_security::{
    sender_safety::SafetyTier,
    sender_warning::{sender_confirmed, sender_is_suspect, sender_warning},
};
use zmail_setup::accounts::DownloadFailure;

use crate::actions::{
    AlwaysLoadRemoteContent, BlockRemoteContent, CancelReminder, DismissSenderWarning,
    LoadRemoteContent, RetryDownload,
};
use crate::components::{Banner, BannerTone, Button, ButtonSize};

/// The banners of `message`: its sender-safety banner, unless its sender
/// looks safe, the user dismissed it, or `level` leaves its tier out; then
/// its remote-content notice, when it references remote content.
/// `remote_allowed` is "Load remote content" for this message, and
/// `trackers` how many of its remote images look like trackers.
pub(crate) fn message_banners(
    message: &ThreadMessage,
    level: SenderWarnings,
    remote_allowed: bool,
    trackers: usize,
) -> Vec<AnyElement> {
    sender_safety_banner(message, level)
        .map(IntoElement::into_any_element)
        .into_iter()
        .chain(
            remote_content_banner(message, remote_allowed, trackers)
                .map(IntoElement::into_any_element),
        )
        .collect()
}

/// What the download-failed banner says, by the kind of failure (#718):
/// the account's keys point at its status in Settings → Accounts, which
/// names the key and why; a refused or ended sign-in at signing in again;
/// a server that couldn't be reached at the connection; anything else
/// says only to try again. Kept short: the error itself is logged, and a
/// key failure is in Copy Diagnostics with the account's status.
pub(crate) fn download_failed_sentence(failure: DownloadFailure) -> &'static str {
    match failure {
        DownloadFailure::Keys => {
            "Zmail is showing the preview it has. It couldn't unlock this account's keys: \
             Settings → Accounts says which, and why."
        }
        DownloadFailure::SignIn => {
            "Zmail is showing the preview it has. Sign in to this account again in Settings → \
             Accounts, then try again."
        }
        DownloadFailure::Unreachable => {
            "Zmail is showing the preview it has. Check your connection, then try again."
        }
        DownloadFailure::Other => "Zmail is showing the preview it has. Try again in a moment.",
    }
}

/// The banner over a conversation whose message bodies could not be
/// downloaded: the reader shows the stored previews, the banner says what
/// can fix it ([`download_failed_sentence`]), and Retry fetches the bodies
/// again.
pub(crate) fn download_failed_banner(thread_id: i64, failure: DownloadFailure) -> Banner {
    Banner::new(
        ("download-failed", thread_id as u64),
        download_failed_sentence(failure),
    )
    .tone(BannerTone::Caution)
    .title("Couldn't download this message")
    .action(
        div()
            .debug_selector(|| "reader-download-retry".into())
            .child(
                Button::new("reader-download-retry", "Retry")
                    .icon("refresh-cw")
                    .size(ButtonSize::Small)
                    .on_click(move |_, window, cx| {
                        window.dispatch_action(Box::new(RetryDownload { thread_id }), cx);
                    }),
            ),
    )
}

/// The banner over a conversation whose download stopped at its batch
/// budget with messages still to download (#641; a Proton download holds
/// up to 256 MiB of encrypted mail at a time): those messages show their
/// stored previews, and Download More fetches the next batch.
pub(crate) fn more_to_download_banner(thread_id: i64) -> Banner {
    Banner::new(
        ("more-to-download", thread_id as u64),
        "Some messages in this conversation still show a preview. Zmail downloads large \
         conversations a part at a time.",
    )
    .tone(BannerTone::Info)
    .title("More to download")
    .action(
        div()
            .debug_selector(|| "reader-download-more".into())
            .child(
                Button::new("reader-download-more", "Download More")
                    .icon("download")
                    .size(ButtonSize::Small)
                    .on_click(move |_, window, cx| {
                        window.dispatch_action(Box::new(RetryDownload { thread_id }), cx);
                    }),
            ),
    )
}

/// What the follow-up banner says (#138): its title, its sentence and
/// its button.
pub(crate) fn follow_up_wording(
    follow_up: &FollowUpState,
    now: &zmail_core::time::ZonedDateTime,
    hour_cycle: HourCycle,
) -> (&'static str, String, &'static str) {
    match follow_up {
        FollowUpState::NoReplyYet => (
            NO_REPLY_YET,
            "You asked to be reminded if nobody answered.".to_owned(),
            "Dismiss",
        ),
        FollowUpState::Waiting { remind_at } => (
            "Reminder set",
            match parse_timestamp(remind_at) {
                Some(at) => format!(
                    "If nobody replies, it comes back to the Inbox {}.",
                    in_sentence(&format_wake_time(at, now, hour_cycle))
                ),
                None => "If nobody replies, it comes back to the Inbox.".to_owned(),
            },
            "Cancel Reminder",
        ),
    }
}

/// "Tomorrow, 08:00" as it reads inside a sentence: "tomorrow, 08:00";
/// a weekday keeps its capital.
fn in_sentence(text: &str) -> String {
    match text.split_once(',') {
        Some((day @ ("Today" | "Tomorrow"), rest)) => format!("{},{rest}", day.to_lowercase()),
        _ => format!("on {text}"),
    }
}

/// The banner over a conversation with a follow-up reminder.
pub(crate) fn follow_up_banner(follow_up: &FollowUpState, hour_cycle: HourCycle) -> Banner {
    let (title, sentence, button) =
        follow_up_wording(follow_up, &zmail_core::time::now(), hour_cycle);
    Banner::new("follow-up", sentence)
        .tone(BannerTone::Info)
        .title(title)
        .action(
            div().debug_selector(|| "reader-follow-up".into()).child(
                Button::new("reader-follow-up", button)
                    .icon("bell")
                    .size(ButtonSize::Small)
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(CancelReminder), cx);
                    }),
            ),
        )
}

/// What a message's remote content is allowed to do, as its banner says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteContentState {
    /// Blocked: the default.
    Blocked,
    /// "Load remote content" for this message.
    AllowedForMessage,
    /// "Always for this sender".
    AllowedForSender,
}

/// The remote-content state of `message`, or `None` when it references
/// no remote content.
pub(crate) fn remote_content_state(
    message: &ThreadMessage,
    remote_allowed: bool,
) -> Option<RemoteContentState> {
    if !message.has_remote_content {
        return None;
    }
    Some(if message.remote_content_sender_allowed {
        RemoteContentState::AllowedForSender
    } else if remote_allowed {
        RemoteContentState::AllowedForMessage
    } else {
        RemoteContentState::Blocked
    })
}

/// The sentence on `message`'s remote-content notice in `state`, when
/// `trackers` of its remote images look like trackers.
pub(crate) fn remote_content_notice(
    message: &ThreadMessage,
    state: RemoteContentState,
    trackers: usize,
) -> String {
    let trackers = trackers_clause(trackers);
    match state {
        RemoteContentState::Blocked
            if !sender_is_suspect(message) && !sender_confirmed(message) =>
        {
            format!(
                "Remote content is blocked in this message to protect your privacy{trackers}. The sender isn't confirmed, so it can be loaded for this message only."
            )
        }
        RemoteContentState::Blocked => {
            format!("Remote content is blocked in this message to protect your privacy{trackers}.")
        }
        RemoteContentState::AllowedForMessage => {
            format!("Remote content is allowed in this message until Zmail quits{trackers}.")
        }
        RemoteContentState::AllowedForSender => {
            let address = sender_identity(&message.sender)
                .1
                .unwrap_or_else(|| sender_identity(&message.sender).0);
            format!("Remote content from {address} is always allowed{trackers}.")
        }
    }
}

/// What the notice's first sentence adds for `count` images that look
/// like trackers (`zmail_security::html`, #139): nothing for none.
fn trackers_clause(count: usize) -> String {
    match count {
        0 => String::new(),
        1 => ", including 1 image that looks like a tracker".to_owned(),
        count => format!(", including {count} images that look like trackers"),
    }
}

fn remote_content_banner(
    message: &ThreadMessage,
    remote_allowed: bool,
    trackers: usize,
) -> Option<Banner> {
    let state = remote_content_state(message, remote_allowed)?;
    let message_id = message.id;
    let id = message_id as u64;
    let always = || {
        div()
            .debug_selector(move || format!("remote-content-always-{message_id}"))
            .child(
                Button::new(("remote-content-always", id), "Always for this sender")
                    .size(ButtonSize::Small)
                    .tooltip(SharedString::from(
                        "Load remote content in every message from this sender",
                    ))
                    .on_click(move |_, window, cx| {
                        window
                            .dispatch_action(Box::new(AlwaysLoadRemoteContent { message_id }), cx);
                    }),
            )
    };
    let offers_always = !sender_is_suspect(message) && sender_confirmed(message);
    let notice = remote_content_notice(message, state, trackers);
    let banner = match state {
        RemoteContentState::Blocked => Banner::new(("remote-content", id), notice)
            .action(
                div()
                    .debug_selector(move || format!("remote-content-load-{message_id}"))
                    .child(
                        Button::new(("remote-content-load", id), "Load remote content")
                            .icon("eye")
                            .size(ButtonSize::Small)
                            .tooltip(SharedString::from(
                                "Allow this message's remote images and styles until Zmail quits",
                            ))
                            .on_click(move |_, window, cx| {
                                window.dispatch_action(
                                    Box::new(LoadRemoteContent { message_id }),
                                    cx,
                                );
                            }),
                    ),
            )
            .when(offers_always, |banner| banner.action(always())),
        RemoteContentState::AllowedForMessage => Banner::new(("remote-content", id), notice)
            .when(offers_always, |banner| banner.action(always())),
        RemoteContentState::AllowedForSender => Banner::new(("remote-content", id), notice).action(
            div()
                .debug_selector(move || format!("remote-content-block-{message_id}"))
                .child(
                    Button::new(("remote-content-block", id), "Block")
                        .icon("eye-off")
                        .size(ButtonSize::Small)
                        .tooltip(SharedString::from(
                            "Block remote content from this sender again",
                        ))
                        .on_click(move |_, window, cx| {
                            window.dispatch_action(Box::new(BlockRemoteContent { message_id }), cx);
                        }),
                ),
        ),
    };
    Some(banner)
}

fn sender_safety_banner(message: &ThreadMessage, level: SenderWarnings) -> Option<Banner> {
    let warning = sender_warning(message, level)?;
    let message_id = message.id;
    let tone = match warning.tier {
        SafetyTier::Info => BannerTone::Info,
        SafetyTier::Caution => BannerTone::Caution,
        SafetyTier::Danger => BannerTone::Danger,
    };
    let mut banner = Banner::new(("sender-safety", message_id as u64), warning.message)
        .tone(tone)
        .title(warning.title)
        .action(
            div()
                .debug_selector(|| format!("sender-safety-dismiss-{message_id}"))
                .child(
                    Button::new(("sender-safety-dismiss", message_id as u64), "Looks safe")
                        .icon("check")
                        .size(ButtonSize::Small)
                        .tooltip(SharedString::from("Hide this warning for this message"))
                        .on_click(move |_, window, cx| {
                            window
                                .dispatch_action(Box::new(DismissSenderWarning { message_id }), cx);
                        }),
                ),
        );
    for (label, value) in warning.details {
        banner = banner.detail(label, value);
    }
    Some(banner)
}

#[cfg(test)]
mod tests {
    use zmail_core::{
        follow_up::FollowUpState,
        time::{HourCycle, clock_at},
    };

    use super::follow_up_wording;

    #[test]
    fn the_follow_up_banner_says_when_or_that_no_reply_came() {
        let now = clock_at("2026-12-02T09:00:00+00:00").expect("a time");
        let waiting = |remind_at: &str| {
            follow_up_wording(
                &FollowUpState::Waiting {
                    remind_at: remind_at.to_owned(),
                },
                &now,
                HourCycle::H24,
            )
        };
        assert_eq!(
            waiting("2026-12-03T08:00:00Z"),
            (
                "Reminder set",
                "If nobody replies, it comes back to the Inbox tomorrow, 08:00.".to_owned(),
                "Cancel Reminder"
            )
        );
        assert_eq!(
            waiting("2026-12-04T08:00:00Z").1,
            "If nobody replies, it comes back to the Inbox on Fri, 08:00."
        );
        assert_eq!(
            follow_up_wording(&FollowUpState::NoReplyYet, &now, HourCycle::H24),
            (
                "No reply yet",
                "You asked to be reminded if nobody answered.".to_owned(),
                "Dismiss"
            )
        );
    }
}
