//! Changes to drafts and outbox jobs the store refuses because of the
//! state they are in.
//!
//! The text of each refusal is the store's own (it names the draft or
//! job, for logs and the command line); a frontend that shows one to the
//! user downcasts the `anyhow::Error` to [`Refusal`] and says it in plain
//! words instead.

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
