//! What the window says when the store refuses a change to a draft or an
//! outbox message: a plain sentence, not the store's internal text (which
//! names the draft or job by id, for logs and the command line).

use zmail_store::Refusal;

/// `error` as the window shows it: a store [`Refusal`] in plain words,
/// anything else as it reads.
pub(crate) fn plain_error(error: &anyhow::Error) -> String {
    refusal_sentence(error).map_or_else(|| error.to_string(), str::to_owned)
}

/// As [`plain_error`], but anything else with its causes too.
pub(crate) fn plain_error_in_full(error: &anyhow::Error) -> String {
    refusal_sentence(error).map_or_else(|| format!("{error:#}"), str::to_owned)
}

/// The plain sentence for `error` if it is (or wraps) a store
/// [`Refusal`]. The terminal UI says the same ([`Refusal::sentence`]).
fn refusal_sentence(error: &anyhow::Error) -> Option<&'static str> {
    Refusal::of(error).map(Refusal::sentence)
}

/// What Send's banner says when the store refuses to save or queue the
/// draft as Send found it ([`Refusal::send_sentence`]).
pub(crate) fn send_refusal(error: &anyhow::Error) -> Option<&'static str> {
    Refusal::of(error).map(Refusal::send_sentence)
}

#[cfg(test)]
mod tests {
    use zmail_core::{NewDraft, ProtocolKind};
    use zmail_store::LocalStore;

    use super::{plain_error, send_refusal};
    use crate::compose::send_checks;

    #[test]
    fn store_refusals_read_as_plain_sentences() {
        let store = LocalStore::open_ephemeral().expect("a store");
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("an account");
        let identity_id = store.list_identities(account_id).expect("identities")[0].id;
        let draft = |to: &[&str]| {
            store
                .create_draft(&NewDraft {
                    account_id,
                    identity_id,
                    to: to.iter().map(|to| (*to).to_owned()).collect(),
                    cc: Vec::new(),
                    bcc: Vec::new(),
                    subject: "Refused".to_owned(),
                    body: "Body".to_owned(),
                    threading: Default::default(),
                })
                .expect("a draft")
        };
        let queued = draft(&["recipient@example.test"]);
        store.queue_draft(queued).expect("queued");

        let again = store.queue_draft(queued).expect_err("queued twice");
        assert_eq!(plain_error(&again), send_checks::ALREADY_QUEUED);
        let delete = store.delete_draft(queued).expect_err("queued");
        assert_eq!(
            plain_error(&delete),
            "This message is already in the Outbox, so it can't be changed."
        );
        let nobody = store.queue_draft(draft(&[])).expect_err("no recipients");
        assert_eq!(plain_error(&nobody), send_checks::NO_RECIPIENTS);

        let job = store
            .claim_due_outbox_job(Some(account_id))
            .expect("claim runs")
            .expect("a job is due");
        let sending = store.retry_outbox_job(job.job_id).expect_err("sending now");
        assert_eq!(
            plain_error(&sending),
            "This message is sending now, so there is nothing to retry."
        );
        store.record_outbox_sent(job.job_id).expect("sent");
        let sent = store.queue_draft(queued).expect_err("sent");
        assert_eq!(plain_error(&sent), send_checks::ALREADY_SENT);
        let retry_sent = store.retry_outbox_job(job.job_id).expect_err("sent");
        assert_eq!(
            plain_error(&retry_sent),
            "This message has already been sent, so there is nothing to retry."
        );

        // Send says where a draft went when it cannot save it any more.
        assert_eq!(send_refusal(&delete), Some(send_checks::ALREADY_QUEUED));
        assert_eq!(send_refusal(&again), Some(send_checks::ALREADY_QUEUED));

        // A refusal wrapped in context still reads plainly.
        let wrapped = store
            .queue_draft(queued)
            .map_err(|error| error.context("queueing from the window"))
            .expect_err("sent");
        assert_eq!(plain_error(&wrapped), send_checks::ALREADY_SENT);

        // Anything else keeps its own words: no ids or states leak from the
        // refusals above.
        for message in [&again, &delete, &nobody, &sending, &sent] {
            let plain = plain_error(message);
            assert!(!plain.contains("draft "), "{plain}");
            assert!(!plain.contains("outbox job"), "{plain}");
        }
        let other = anyhow::anyhow!("failed to open the database");
        assert_eq!(plain_error(&other), "failed to open the database");
    }
}
