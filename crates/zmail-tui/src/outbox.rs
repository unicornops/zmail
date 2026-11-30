//! The Outbox and the postponed messages: lists read from the store.
//!
//! - **Outbox**: messages waiting to send, sending, and those that
//!   couldn't (failed, or refused by the server until the account signs
//!   in again, or held because a recipient's key changed or there is no
//!   key to encrypt to a recipient that needs it), with the GUI's
//!   wording. `R` sends a failed one again ([`MailActions::retry_outbox_job`]
//!   and the outbox pass, as the GUI's Retry does) and `D` takes back one
//!   that hasn't started sending (the store can't take back the others),
//!   which returns it to the postponed messages. A message scheduled with
//!   Send Later says when it goes; `D` takes it back too, and Send Now and
//!   Change Time are in the Zmail window. `F` forgets the keys Zmail
//!   saved for the recipient whose keys stopped a message, after warning
//!   that it may then go unencrypted, and sends it again
//!   ([`MailActions::forget_saved_keys_and_retry`], #649). A refused
//!   sign-in points to Setup → Accounts, where the account signs in
//!   again; trusting a recipient's new key is done in the Zmail window.
//!
//! Store refusals (a message queued or sent behind the screen's back)
//! are said in the window's plain sentences ([`App::report`]).
//! - **Postponed**: drafts being written. Enter continues one, `D`
//!   deletes one after asking.
//!
//! [`MailActions::retry_outbox_job`]: zmail_actions::MailActions::retry_outbox_job
//! [`MailActions::forget_saved_keys_and_retry`]: zmail_actions::MailActions::forget_saved_keys_and_retry

use zmail_core::{
    DraftSummary, OutboxJobState, OutboxJobSummary, is_interrupted_send,
    key_change::{
        EncryptionKeyMissing, PinnedKeyChanged, forget_saved_keys_title, forget_saved_keys_warning,
        stopped_over_keys,
    },
    reauth::ReauthReason,
    text::count_noun,
    time::{HourCycle, Stamp, ZonedDateTime, format_wake_time, parse_timestamp},
};
use zmail_security::terminal::sanitize_line;

use crate::{
    app::{App, Prompt, Screen},
    compose::{Confirm, Field},
    pane::PaneId,
};

/// A row of the Outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxRow {
    /// The job.
    pub job: OutboxJobSummary,
    /// Who it is to, filtered.
    pub to: String,
    /// Its subject, filtered.
    pub subject: String,
    /// Where it stands, as the GUI words it.
    pub status: String,
    /// It failed.
    pub failed: bool,
    /// `R` can send it again.
    pub can_retry: bool,
    /// `D` can take it back.
    pub can_cancel: bool,
    /// What the server said, filtered.
    pub error: Option<String>,
}

/// "30 sec", "5 min", "2 h", "3 days", rounded up, as the GUI's outbox
/// says it.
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

/// Where `job` stands, in the GUI's words, and what can be done about it.
/// `wall` is `now` in the user's time zone, for when a scheduled message
/// goes.
fn status(
    job: &OutboxJobSummary,
    now: Stamp,
    wall: &ZonedDateTime,
    hour_cycle: HourCycle,
) -> (String, bool, bool, bool) {
    let refused = job
        .last_error_message
        .as_deref()
        .and_then(ReauthReason::of_message)
        .is_some();
    let key_change = job
        .last_error_message
        .as_deref()
        .and_then(PinnedKeyChanged::of_message)
        .is_some();
    let saved_keys = job
        .last_error_message
        .as_deref()
        .and_then(EncryptionKeyMissing::of_message)
        .is_some();
    // (text, failed, can retry, can take back)
    match job.state {
        OutboxJobState::Failed if refused => (
            "Sign in again to send (Setup \u{2192} Accounts)".to_owned(),
            true,
            false,
            false,
        ),
        // Trusting the new key is done in the Zmail window, where the
        // fingerprints can be compared; `F` forgets the saved keys.
        OutboxJobState::Failed if key_change => (
            "A recipient\u{2019}s key changed (F forgets saved keys; trust in the Zmail window)"
                .to_owned(),
            true,
            false,
            false,
        ),
        // `R` sends it again once the contact is fixed in Proton Mail; `F`
        // forgets the saved keys.
        OutboxJobState::Failed if saved_keys => (
            "Can\u{2019}t encrypt to a recipient (F forgets saved keys)".to_owned(),
            true,
            true,
            false,
        ),
        // Send Later: it waits here for its time, and `D` takes it back.
        OutboxJobState::Queued if job.scheduled_for().is_some() => (
            format!(
                "Scheduled for {} (Zmail must be running then)",
                format_wake_time(job.scheduled_for().unwrap_or(now), wall, hour_cycle)
            ),
            false,
            false,
            true,
        ),
        OutboxJobState::Queued => match job
            .next_attempt_at
            .as_deref()
            .and_then(parse_timestamp)
            .map(|at| at.seconds_since(now))
        {
            Some(wait) if wait > 0 => (
                format!("Sending in {}", short_duration(wait)),
                false,
                false,
                true,
            ),
            _ => ("Waiting to send".to_owned(), false, false, true),
        },
        OutboxJobState::Sending => ("Sending\u{2026}".to_owned(), false, false, false),
        OutboxJobState::Sent => ("Sent".to_owned(), false, false, false),
        OutboxJobState::Failed
            if job
                .last_error_message
                .as_deref()
                .is_some_and(is_interrupted_send) =>
        {
            (
                "Sending interrupted, check Sent".to_owned(),
                true,
                true,
                false,
            )
        }
        OutboxJobState::Failed => ("Couldn\u{2019}t send".to_owned(), true, true, false),
        OutboxJobState::Retrying => {
            let wait = job
                .next_attempt_at
                .as_deref()
                .and_then(parse_timestamp)
                .map(|at| at.seconds_since(now));
            let text = match wait {
                Some(wait) if wait > 0 => {
                    format!("Failed, retrying in {}", short_duration(wait))
                }
                _ => "Failed, retrying now".to_owned(),
            };
            (text, true, true, false)
        }
    }
}

impl App {
    /// Reads the Outbox: every message not sent yet, newest change first.
    pub(crate) fn load_outbox(&mut self) {
        let jobs = match self.store.list_outbox_jobs(None) {
            Ok(jobs) => jobs,
            Err(error) => return self.report(error),
        };
        // The store's times are the system clock's.
        let now = Stamp::now();
        let wall = zmail_core::time::now().with_time_zone(self.now().time_zone().clone());
        self.outbox = jobs
            .into_iter()
            .filter(|job| job.state != OutboxJobState::Sent)
            .map(|job| {
                let draft = self.store.draft_detail(job.draft_id).ok().flatten();
                let (status, failed, can_retry, can_cancel) =
                    status(&job, now, &wall, self.hour_cycle);
                OutboxRow {
                    to: draft
                        .as_ref()
                        .map(|draft| {
                            draft
                                .to
                                .iter()
                                .chain(&draft.cc)
                                .chain(&draft.bcc)
                                .map(|recipient| sanitize_line(recipient))
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default(),
                    subject: draft
                        .as_ref()
                        .map(|draft| sanitize_line(&draft.subject))
                        .unwrap_or_default(),
                    error: job
                        .last_error_message
                        .as_deref()
                        .map(sanitize_line)
                        .filter(|error| !error.is_empty()),
                    status,
                    failed,
                    can_retry,
                    can_cancel,
                    job,
                }
            })
            .collect();
        self.outbox_cursor = self.outbox_cursor.min(self.outbox.len().saturating_sub(1));
    }

    /// Reads the postponed messages.
    pub(crate) fn load_postponed(&mut self) {
        self.postponed = self.postponed_drafts();
        self.postponed_cursor = self
            .postponed_cursor
            .min(self.postponed.len().saturating_sub(1));
    }

    /// Opens the Outbox.
    pub(crate) fn open_outbox(&mut self) {
        self.list_from = self.screen;
        self.load_outbox();
        self.goto(Screen::Outbox);
        self.reveal.insert(PaneId::Outbox);
    }

    /// Opens the postponed messages.
    pub(crate) fn open_postponed(&mut self) {
        if !matches!(self.screen, Screen::Postponed | Screen::Help) {
            self.list_from = self.screen;
        }
        self.load_postponed();
        self.goto(Screen::Postponed);
        self.reveal.insert(PaneId::Postponed);
    }

    /// `R` in the Outbox: sends a failed message again.
    pub(crate) fn retry_outbox(&mut self) {
        let Some(row) = self.outbox.get(self.outbox_cursor).cloned() else {
            self.status = Some("The Outbox is empty".to_owned());
            return;
        };
        if !row.can_retry {
            self.status = Some(format!("{}: nothing to retry", row.status));
            return;
        }
        match self.actions.retry_outbox_job(row.job.id, &mut |_| {}) {
            Ok(()) => {
                // As the GUI's Retry: the pass runs here when this Zmail
                // syncs, else the one that does picks it up.
                if let Some(sync) = &self.sync {
                    let _ = sync.process_outbox(Some(row.job.account_id));
                }
                self.status = Some("Queued for another send attempt".to_owned());
            }
            Err(error) => self.report(error),
        }
        self.load_outbox();
    }

    /// `F` in the Outbox: asks before forgetting the keys Zmail saved for
    /// the recipient whose keys stopped the message, since it may then go
    /// unencrypted.
    pub(crate) fn ask_forget_saved_keys(&mut self) {
        let Some(row) = self.outbox.get(self.outbox_cursor) else {
            self.status = Some("The Outbox is empty".to_owned());
            return;
        };
        match stopped_over_keys(&row.job) {
            Some(recipient) => {
                self.prompt = Some(Prompt::ForgetSavedKeys {
                    job_id: row.job.id,
                    recipient,
                });
            }
            None => self.status = Some(format!("{}: no saved keys to forget", row.status)),
        }
    }

    /// Forgets the keys saved for `recipient`, confirmed, and sends job
    /// `job_id` again.
    pub(crate) fn forget_saved_keys(&mut self, job_id: i64, recipient: &str) {
        match self
            .actions
            .forget_saved_keys_and_retry(job_id, recipient, &mut |_| {})
        {
            Ok(account_id) => {
                // As `R`: the pass runs here when this Zmail syncs, else
                // the one that does picks it up.
                if let Some(sync) = &self.sync {
                    let _ = sync.process_outbox(Some(account_id));
                }
                self.status = Some("Saved keys forgotten. Sending the message again.".to_owned());
            }
            Err(error) => self.report(error),
        }
        self.load_outbox();
    }

    /// `D` in the Outbox: takes back a message that hasn't started sending.
    pub(crate) fn cancel_outbox(&mut self) {
        let Some(row) = self.outbox.get(self.outbox_cursor).cloned() else {
            self.status = Some("The Outbox is empty".to_owned());
            return;
        };
        if !row.can_cancel {
            self.status = Some(format!(
                "{}: only a message that hasn't started sending can be taken back",
                row.status
            ));
            return;
        }
        match self
            .actions
            .cancel_send(row.job.id, row.job.draft_id, &mut |_| {})
        {
            Ok(true) => {
                if self
                    .pending_send
                    .is_some_and(|pending| pending.job_id == row.job.id)
                {
                    self.pending_send = None;
                }
                self.status = Some("Taken back: it is with your postponed messages (C)".to_owned());
            }
            Ok(false) => {
                self.status = Some("Too late: the message has started sending".to_owned());
            }
            Err(error) => self.report(error),
        }
        self.load_outbox();
    }

    /// Enter in the Outbox: what the server said, in full, on the status
    /// line.
    pub(crate) fn outbox_details(&mut self) {
        if let Some(row) = self.outbox.get(self.outbox_cursor) {
            self.status = Some(match &row.error {
                Some(error) => format!("{}: {error}", row.status),
                None => row.status.clone(),
            });
        }
    }

    /// Enter on a postponed message: continues it.
    pub(crate) fn continue_postponed(&mut self) {
        let Some(draft) = self.postponed.get(self.postponed_cursor).cloned() else {
            self.status = Some("No postponed messages".to_owned());
            return;
        };
        self.open_compose(draft.id, false, Field::Body);
    }

    /// `D` on a postponed message: asks before deleting it.
    pub(crate) fn delete_postponed(&mut self) {
        if let Some(draft) = self.postponed.get(self.postponed_cursor) {
            self.prompt = Some(Prompt::Confirm(Confirm::DeleteDraft(draft.id)));
        }
    }

    /// Deletes postponed draft `draft_id`, confirmed.
    pub(crate) fn delete_draft(&mut self, draft_id: i64) {
        match self.actions.delete_draft(draft_id, &mut |_| {}) {
            Ok(()) => self.status = Some("Postponed message deleted".to_owned()),
            Err(error) => self.report(error),
        }
        self.load_postponed();
        if self.postponed.is_empty() && self.screen == Screen::Postponed {
            self.goto(self.list_from);
        }
    }

    /// The postponed message rows' text: To and subject, filtered.
    pub(crate) fn postponed_label(draft: &DraftSummary) -> (String, String) {
        let to = sanitize_line(&draft.recipient_summary);
        let subject = sanitize_line(&draft.subject);
        (
            if to.is_empty() {
                "(no recipients)".to_owned()
            } else {
                to
            },
            if subject.is_empty() {
                "(no subject)".to_owned()
            } else {
                subject
            },
        )
    }
}

/// The warning `F` asks before forgetting the keys saved for
/// `recipient`: the desktop app's words, filtered for the terminal.
pub(crate) fn forget_question(recipient: &str) -> String {
    sanitize_line(&format!(
        "{} {} (y/n)",
        forget_saved_keys_title(recipient),
        forget_saved_keys_warning(recipient)
    ))
}

#[cfg(test)]
mod tests {
    use zmail_core::{
        OutboxJobState, OutboxJobSummary,
        key_change::{EncryptionKeyMissing, PinnedKeyChanged},
        time::{HourCycle, clock_at, parse_timestamp},
    };

    use super::{short_duration, status};

    #[test]
    fn a_scheduled_message_says_when_it_goes_and_can_be_taken_back() {
        let now = parse_timestamp("2026-12-02T10:00:00Z").expect("a timestamp");
        let wall = clock_at("2026-12-02T10:00:00Z").expect("a clock");
        let job = OutboxJobSummary {
            id: 3,
            draft_id: 4,
            account_id: 1,
            state: OutboxJobState::Queued,
            attempt_count: 0,
            next_attempt_at: Some("2026-12-03T08:00:00Z".to_owned()),
            last_error_message: None,
            send_at: Some("2026-12-03T08:00:00Z".to_owned()),
        };
        let (text, failed, can_retry, can_cancel) = status(&job, now, &wall, HourCycle::H24);
        assert_eq!(
            text,
            "Scheduled for Tomorrow, 08:00 (Zmail must be running then)"
        );
        assert!(!failed && !can_retry && can_cancel);
    }

    #[test]
    fn recipient_key_failures_offer_forget_and_point_to_the_zmail_window_for_trust() {
        let now = parse_timestamp("2026-10-18T10:00:00Z").expect("a timestamp");
        let wall = clock_at("2026-10-18T10:00:00Z").expect("a clock");
        let job = |message: String| OutboxJobSummary {
            id: 3,
            draft_id: 4,
            account_id: 1,
            state: OutboxJobState::Failed,
            attempt_count: 1,
            next_attempt_at: None,
            last_error_message: Some(message),
            send_at: None,
        };
        let (text, failed, can_retry, _) = status(
            &job(
                PinnedKeyChanged::new("kai@example.test", ["AB".repeat(20)], ["CD".repeat(20)])
                    .to_string(),
            ),
            now,
            &wall,
            HourCycle::H24,
        );
        assert_eq!(
            text,
            "A recipient\u{2019}s key changed (F forgets saved keys; trust in the Zmail window)"
        );
        assert!(failed && !can_retry);
        let (text, failed, can_retry, _) = status(
            &job(EncryptionKeyMissing::new("kai@example.test").to_string()),
            now,
            &wall,
            HourCycle::H24,
        );
        assert_eq!(
            text,
            "Can\u{2019}t encrypt to a recipient (F forgets saved keys)"
        );
        assert!(
            failed && can_retry,
            "R sends again once the contact is fixed"
        );
    }

    #[test]
    fn waits_read_as_the_guis_outbox_says_them() {
        assert_eq!(short_duration(0), "1 sec");
        assert_eq!(short_duration(45), "45 sec");
        assert_eq!(short_duration(61), "2 min");
        assert_eq!(short_duration(3 * 60 * 60), "3 h");
        assert_eq!(short_duration(2 * 24 * 60 * 60 + 1), "3 days");
    }
}
