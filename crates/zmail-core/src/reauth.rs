//! Failures that only signing in again can fix.
//!
//! When a provider refuses an account's credentials, retrying the same
//! request never helps: the user has to Re-authenticate. Protocol crates
//! return a [`ReauthRequired`] error for these, sync stores its message
//! (outbox and sync errors are kept as plain text), and the shell
//! recognises the stored text with [`ReauthReason::of_message`] to offer
//! Re-authenticate instead of a generic error and Retry.

use std::fmt;

/// Why an account has to sign in again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReauthReason {
    /// The outgoing server refused the sign-in when sending (SMTP 535):
    /// a changed password, or an OAuth2 grant without permission to send,
    /// as Microsoft 365 accounts signed in before Zmail asked for
    /// `SMTP.Send` have.
    SendRefused,
    /// The provider refused to refresh the access token (`invalid_grant`):
    /// the saved sign-in expired or was revoked. Google expires it after
    /// 7 days for clients whose app is still in Testing.
    GrantExpired,
}

impl ReauthReason {
    /// Every reason, for recognising stored messages.
    const ALL: [ReauthReason; 2] = [ReauthReason::SendRefused, ReauthReason::GrantExpired];

    /// The sentence a stored message starts with. Changing it orphans
    /// messages already stored, which then read as ordinary errors, so
    /// the sentence it replaces moves to [`Self::earlier_leads`].
    fn lead(self) -> &'static str {
        match self {
            ReauthReason::SendRefused => {
                "Sign in again to send: the mail server refused Zmail's sign-in."
            }
            ReauthReason::GrantExpired => {
                "Sign in again: the provider no longer accepts Zmail's saved sign-in."
            }
        }
    }

    /// Sentences earlier versions stored for this reason, still recognised
    /// in outbox jobs and sync statuses written before they changed.
    fn earlier_leads(self) -> &'static [&'static str] {
        match self {
            // Before #473 named the product with a capital.
            ReauthReason::SendRefused => {
                &["Sign in again to send: the mail server refused zmail's sign-in."]
            }
            ReauthReason::GrantExpired => {
                &["Sign in again: the provider no longer accepts zmail's saved sign-in."]
            }
        }
    }

    /// The reason a stored error message (an outbox job's or a sync
    /// status's) records, if it is one of these failures.
    pub fn of_message(message: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|reason| {
            std::iter::once(reason.lead())
                .chain(reason.earlier_leads().iter().copied())
                .any(|lead| message.starts_with(lead))
        })
    }
}

/// An error only signing in again can fix. Its message starts with the
/// reason's fixed sentence and ends with the server's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReauthRequired {
    /// Why.
    pub reason: ReauthReason,
    /// What the server said, for whoever wants it.
    pub detail: String,
}

impl ReauthRequired {
    /// An error for `reason` with the server's `detail`.
    pub fn new(reason: ReauthReason, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for ReauthRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason.lead())?;
        let detail = self.detail.trim();
        if !detail.is_empty() {
            write!(f, " ({detail})")?;
        }
        Ok(())
    }
}

impl std::error::Error for ReauthRequired {}

#[cfg(test)]
mod tests {
    use super::{ReauthReason, ReauthRequired};

    #[test]
    fn stored_messages_are_recognised_by_their_lead() {
        let error = ReauthRequired::new(
            ReauthReason::SendRefused,
            "535 5.7.3 Authentication unsuccessful",
        );
        let message = error.to_string();
        assert!(message.ends_with("(535 5.7.3 Authentication unsuccessful)"));
        assert_eq!(
            ReauthReason::of_message(&message),
            Some(ReauthReason::SendRefused)
        );

        let bare = ReauthRequired::new(ReauthReason::SendRefused, " ").to_string();
        assert!(!bare.contains('('), "no empty detail: {bare}");
        assert_eq!(
            ReauthReason::of_message(&bare),
            Some(ReauthReason::SendRefused)
        );
    }

    #[test]
    fn every_reason_reads_back_as_itself() {
        for reason in ReauthReason::ALL {
            let message = ReauthRequired::new(reason, "detail").to_string();
            assert_eq!(
                ReauthReason::of_message(&message),
                Some(reason),
                "{message}"
            );
        }
    }

    #[test]
    fn messages_stored_with_the_old_sentences_are_still_recognised() {
        // What outbox jobs and sync statuses stored before the product
        // name was capitalised (#473).
        for (stored, reason) in [
            (
                "Sign in again to send: the mail server refused zmail's sign-in. \
                 (535 5.7.3 Authentication unsuccessful)",
                ReauthReason::SendRefused,
            ),
            (
                "Sign in again: the provider no longer accepts zmail's saved sign-in. \
                 (invalid_grant: Token has been expired or revoked.)",
                ReauthReason::GrantExpired,
            ),
            (
                "Sign in again: the provider no longer accepts zmail's saved sign-in.",
                ReauthReason::GrantExpired,
            ),
        ] {
            assert_eq!(ReauthReason::of_message(stored), Some(reason), "{stored}");
        }
    }

    #[test]
    fn the_sentences_name_zmail_with_a_capital() {
        for reason in ReauthReason::ALL {
            let message = ReauthRequired::new(reason, "").to_string();
            assert!(message.contains("Zmail"), "{message}");
            assert!(!message.contains("zmail"), "{message}");
        }
    }

    #[test]
    fn other_errors_are_not_reauth_failures() {
        for message in [
            "",
            "failed to connect to the SMTP server using implicit TLS",
            "Connection refused",
        ] {
            assert_eq!(ReauthReason::of_message(message), None);
        }
    }
}
