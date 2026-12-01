//! A stand-in for the outbox's sending, for tests of a frontend.
//!
//! An outbox pass claims each due job and delivers it through the
//! account's server, and a pass in the process that syncs first settles
//! the sends a stopped process left unfinished, by asking the server.
//! A [`SyncService`](crate::SyncService) built with
//! [`with_outbox_sender`](crate::SyncService::with_outbox_sender) hands
//! every pass to an [`OutboxSender`] instead, which decides what the pass
//! does: a frontend's view tests note what would have been sent and leave
//! the outbox as it is, so nothing sends and nothing writes to the store
//! behind the test's back. Every other part of the service works as usual.

use anyhow::Result;
use zmail_store::LocalStore;

/// Takes over a sync service's outbox passes (see the module docs).
pub trait OutboxSender: Send + Sync {
    /// Runs one outbox pass over the due messages of `account_id`, or of
    /// every account for `None`, and returns how many it tried.
    ///
    /// It is called wherever the service would have sent: on the
    /// service's runtime for the passes that sending, retrying and the
    /// outbox poll start, and within
    /// [`process_outbox_and_wait`](crate::SyncService::process_outbox_and_wait),
    /// whose count includes what this returns.
    fn send_due(&self, store: &LocalStore, account_id: Option<i64>) -> Result<usize>;
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, Mutex},
        thread,
        time::{Duration, Instant},
    };

    use anyhow::Result;
    use zmail_core::OutboxJobState;
    use zmail_store::LocalStore;

    use super::OutboxSender;
    use crate::{
        SyncService,
        interrupted::tests::{SmtpServer, interrupt, job, queued_message, runtime},
    };

    /// Notes the account of every pass it is handed, and says it tried
    /// `tried` messages.
    struct Passes {
        accounts: Mutex<Vec<Option<i64>>>,
        tried: usize,
    }

    impl OutboxSender for Passes {
        fn send_due(&self, _store: &LocalStore, account_id: Option<i64>) -> Result<usize> {
            self.accounts.lock().expect("the passes").push(account_id);
            Ok(self.tried)
        }
    }

    fn passes(tried: usize) -> Arc<Passes> {
        Arc::new(Passes {
            accounts: Mutex::new(Vec::new()),
            tried,
        })
    }

    #[test]
    fn every_outbox_pass_goes_to_the_sender_and_nothing_is_sent() {
        let server = SmtpServer::start(Duration::ZERO);
        let (store, secrets, account_id, _) = queued_message(server.port);
        let runtime = runtime();
        let sender = passes(1);
        let service = SyncService::with_outbox_sender(
            runtime.handle().clone(),
            store.clone(),
            secrets,
            sender.clone(),
        )
        .expect("the service starts");
        assert!(service.runs_sync());

        // The pass that waits returns what the sender tried.
        assert_eq!(
            service
                .process_outbox_and_wait(Some(account_id))
                .expect("the pass runs"),
            1
        );
        // The passes Send and Retry Now start in the background go to it
        // too.
        service
            .process_outbox(Some(account_id))
            .expect("the pass starts");
        // With the outbox poll's first pass, which is for every account.
        let reached = |accounts: &[Option<i64>]| {
            accounts.contains(&None)
                && accounts.iter().filter(|account| account.is_some()).count() == 2
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        while !reached(&sender.accounts.lock().expect("the passes")) {
            assert!(Instant::now() < deadline, "the passes reach the sender");
            thread::sleep(Duration::from_millis(10));
        }

        let queued = job(&store);
        assert_eq!(queued.state, OutboxJobState::Queued);
        assert_eq!(queued.attempt_count, 0);
        assert_eq!(*server.connections.lock().expect("the count"), 0);
    }

    #[test]
    fn an_interrupted_send_is_left_alone_with_a_sender() {
        let server = SmtpServer::start(Duration::ZERO);
        let (store, secrets, account_id, job_id) = queued_message(server.port);
        interrupt(&store, job_id);
        let runtime = runtime();
        let service = SyncService::with_outbox_sender(
            runtime.handle().clone(),
            store.clone(),
            secrets,
            passes(0),
        )
        .expect("the service starts");
        // Silent for long enough to count as interrupted.
        service.set_interrupted_send_after(Duration::ZERO);

        assert_eq!(
            service
                .process_outbox_and_wait(Some(account_id))
                .expect("the pass runs"),
            0
        );
        let sending = job(&store);
        assert_eq!(sending.state, OutboxJobState::Sending);
        assert_eq!(sending.attempt_count, 1);
        assert_eq!(*server.connections.lock().expect("the count"), 0);
    }
}
