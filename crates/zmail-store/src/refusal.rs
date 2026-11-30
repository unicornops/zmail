//! Changes to drafts and outbox jobs the store refuses because of the
//! state they are in.
//!
//! The text of each refusal is the store's own (it names the draft or
//! job, for logs and the command line); a frontend that shows one to the
//! user finds it with [`Refusal::of`] and says it in plain words instead,
//! [`Refusal::sentence`] (or [`Refusal::send_sentence`] when Send hit it),
//! the same in the window and the terminal UI.

use std::fmt;

use zmail_core::{DraftState, OutboxJobState};

/// Why the store refused to queue, retry, change or delete a draft or an
/// outbox job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Queueing a draft that is already queued or sending.
    DraftAlreadyQueued {
        /// The draft.
        draft_id: i64,
    },
    /// Queueing a draft that has been sent.
    DraftAlreadySent {
        /// The draft.
        draft_id: i64,
    },
    /// Queueing a draft with no recipients at all.
    DraftHasNoRecipients {
        /// The draft.
        draft_id: i64,
    },
    /// Changing or deleting a draft that is queued, sending or sent.
    DraftNotEditable {
        /// The state the draft is in.
        state: DraftState,
    },
    /// Scheduling a draft, or moving a scheduled send, to a time that has
    /// already passed (Send Later).
    SendTimePassed {
        /// The draft.
        draft_id: i64,
    },
    /// Retrying an outbox job that is sending or sent.
    JobNotRetryable {
        /// The job.
        job_id: i64,
        /// The state the job is in.
        state: OutboxJobState,
    },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DraftAlreadyQueued { draft_id } => {
                write!(f, "draft {draft_id} is already queued")
            }
            Self::DraftAlreadySent { draft_id } => {
                write!(f, "draft {draft_id} has already been sent")
            }
            Self::DraftHasNoRecipients { draft_id } => {
                write!(f, "draft {draft_id} has no recipients")
            }
            Self::DraftNotEditable { state } => {
                write!(f, "draft cannot be modified while it is {state}")
            }
            Self::SendTimePassed { draft_id } => {
                write!(f, "the time to send draft {draft_id} has already passed")
            }
            Self::JobNotRetryable { job_id, state } => {
                write!(
                    f,
                    "outbox job {job_id} cannot be requeued from state {state}"
                )
            }
        }
    }
}

impl std::error::Error for Refusal {}

impl Refusal {
    /// What Send says when the draft is already waiting in the Outbox.
    pub const ALREADY_QUEUED: &'static str =
        "This message is already in the Outbox, waiting to send.";

    /// What Send says when the draft has gone already.
    pub const ALREADY_SENT: &'static str = "This message has already been sent.";

    /// What Send says when the draft has no recipients.
    pub const NO_RECIPIENTS: &'static str = "Add at least one recipient in To before sending.";

    /// The refusal `error` is, or wraps, if any.
    pub fn of(error: &anyhow::Error) -> Option<Self> {
        error.downcast_ref::<Self>().copied()
    }

    /// The refusal in a plain sentence, without the store's ids and
    /// states.
    pub fn sentence(self) -> &'static str {
        match self {
            Self::DraftAlreadyQueued { .. } => Self::ALREADY_QUEUED,
            Self::DraftAlreadySent { .. } => Self::ALREADY_SENT,
            Self::DraftHasNoRecipients { .. } => Self::NO_RECIPIENTS,
            Self::DraftNotEditable { state } => match state {
                DraftState::Queued | DraftState::Sending => {
                    "This message is already in the Outbox, so it can't be changed."
                }
                DraftState::Sent => "This message has already been sent, so it can't be changed.",
                DraftState::Editing | DraftState::Failed => "This message can't be changed now.",
            },
            Self::SendTimePassed { .. } => zmail_core::snooze::CustomTimeError::InThePast.message(),
            Self::JobNotRetryable { state, .. } => match state {
                OutboxJobState::Sending => {
                    "This message is sending now, so there is nothing to retry."
                }
                OutboxJobState::Sent => {
                    "This message has already been sent, so there is nothing to retry."
                }
                OutboxJobState::Queued | OutboxJobState::Retrying | OutboxJobState::Failed => {
                    "This message can't be sent again now."
                }
            },
        }
    }

    /// What Send says when the store refuses to save or queue the draft as
    /// Send found it: a draft that is not editable any more is one that
    /// has been queued or sent behind the user's back.
    pub fn send_sentence(self) -> &'static str {
        match self {
            Self::DraftNotEditable {
                state: DraftState::Queued | DraftState::Sending,
            } => Self::ALREADY_QUEUED,
            Self::DraftNotEditable {
                state: DraftState::Sent,
            } => Self::ALREADY_SENT,
            refusal => refusal.sentence(),
        }
    }
}
