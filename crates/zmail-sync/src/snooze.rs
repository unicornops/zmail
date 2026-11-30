//! Snoozed conversations: making an account's Snoozed folder, and waking
//! conversations when their time comes (#138, ADR 0011). Follow-up
//! reminders ("remind me if no reply") share the timer.
//!
//! The store records when each snoozed conversation comes back
//! ([`zmail_store::snoozes`]). The process that holds the sync lock wakes
//! the ones that are due: at the start of each account's sync, before its
//! queued changes are written back, so the wake reaches the server in the
//! same sync; and on a timer of its own while it runs, which sleeps until
//! the next wake time but never longer than [`SNOOZE_CHECK_INTERVAL`] and
//! looks again at once when the machine wakes from sleep (the wake signal
//! of `wake.rs` and the operating system's wake events, #171). A snooze
//! that came due while Zmail was closed wakes at its first look after
//! start.
//!
//! Follow-up reminders ([`zmail_store::follow_ups`]) are settled by the
//! same process: after each account's sync, and on the same timer, which
//! also sleeps no longer than the next reminder's time. A reminder whose
//! conversation got a reply is forgotten; a due one fires only once its
//! account has synced since its time, so the timer asks for that sync
//! and the sync settles it. Firing queues the conversation's return to
//! the Inbox, so the account syncs again to write it back.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use zmail_core::{AccountSyncSnapshot, ProtocolKind, time::Stamp};
use zmail_store::WokenSnooze;

use crate::SyncService;

/// The longest the snooze timer sleeps: a wall clock changed by hand, or
/// a sleep the wake signal missed, delays a wake by at most this much.
pub(crate) const SNOOZE_CHECK_INTERVAL: Duration = Duration::from_secs(60);

/// How long the timer sleeps when the next wake is `next` (a stored UTC
/// timestamp) and the time is `now`: until then, but at least a second
/// and at most [`SNOOZE_CHECK_INTERVAL`].
pub(crate) fn timer_delay(next: Option<&str>, now: Stamp) -> Duration {
    let Some(next) = next.and_then(zmail_core::time::parse_timestamp) else {
        return SNOOZE_CHECK_INTERVAL;
    };
    let seconds = next.seconds_since(now).max(1);
    Duration::from_secs(seconds.unsigned_abs()).min(SNOOZE_CHECK_INTERVAL)
}

/// The earlier of the next snooze wake and the next follow-up reminder
/// (both stored UTC timestamps), which the timer sleeps until.
pub(crate) fn earliest<'a>(snooze: Option<&'a str>, reminder: Option<&'a str>) -> Option<&'a str> {
    match (snooze, reminder) {
        (Some(snooze), Some(reminder)) => {
            let at = |value: &str| zmail_core::time::parse_timestamp(value);
            match (at(snooze), at(reminder)) {
                (Some(a), Some(b)) if b < a => Some(reminder),
                (None, Some(_)) => Some(reminder),
                _ => Some(snooze),
            }
        }
        (snooze, reminder) => snooze.or(reminder),
    }
}

/// The time now, as the store writes wake times.
fn now_utc() -> String {
    Stamp::now().format_utc()
}

impl SyncService {
    /// Wakes every snoozed conversation that is due, of `account_id` only
    /// when given, and returns them. Each is back in its Inbox, unread,
    /// with the change queued for its server.
    pub fn wake_due_snoozes(&self, account_id: Option<i64>) -> Result<Vec<WokenSnooze>> {
        self.inner.store.wake_due_snoozes(&now_utc(), account_id)
    }

    /// Settles the follow-up reminders, of `account_id` only when given
    /// (see the module docs), and asks for the syncs that follow: of each
    /// account whose fired reminders queued a change, and of each account
    /// in `awaiting` not asked already, which then holds the accounts
    /// still waiting for a sync after a reminder's time.
    pub(crate) fn settle_follow_up_reminders(
        &self,
        account_id: Option<i64>,
        awaiting: &mut Vec<i64>,
    ) -> Result<zmail_store::FollowUpSettlement> {
        let settlement = self
            .inner
            .store
            .settle_follow_up_reminders(&now_utc(), account_id)?;
        let mut syncs = settlement
            .fired
            .iter()
            .filter(|fired| fired.thread_id.is_some())
            .map(|fired| fired.account_id)
            .collect::<Vec<_>>();
        for account in &settlement.awaiting_sync {
            if !awaiting.contains(account) {
                syncs.push(*account);
            }
        }
        match account_id {
            Some(account_id) => {
                awaiting.retain(|account| *account != account_id);
                awaiting.extend(settlement.awaiting_sync.iter().copied());
            }
            None => awaiting.clone_from(&settlement.awaiting_sync),
        }
        syncs.sort_unstable();
        syncs.dedup();
        for account in syncs {
            self.request_sync(account);
        }
        Ok(settlement)
    }

    /// Makes sure the account has a Snoozed folder, making one on the
    /// server when it has none, and returns its id. The first snooze in
    /// an account needs it; later ones find it in the store. Proton
    /// accounts cannot snooze yet.
    ///
    /// The server work runs on the background runtime; this can be
    /// awaited from any executor.
    pub async fn ensure_snoozed_mailbox_and_wait(&self, account_id: i64) -> Result<i64> {
        let service = self.clone();
        self.inner
            .handle
            .spawn(async move { service.ensure_snoozed_mailbox(account_id).await })
            .await
            .context("the Snoozed folder worker exited before returning a result")?
    }

    async fn ensure_snoozed_mailbox(&self, account_id: i64) -> Result<i64> {
        if let Some(mailbox_id) = self.inner.store.snoozed_mailbox_id(account_id)? {
            return Ok(mailbox_id);
        }
        let Some(target) = self.inner.store.sync_target(account_id)? else {
            bail!("account {account_id} no longer exists");
        };
        let mailbox = match target.protocol {
            ProtocolKind::Imap => {
                let secret = self.connect_secret(&target).await?;
                zmail_imap::ensure_snoozed_mailbox(&target, &secret).await?
            }
            ProtocolKind::Jmap => {
                let secret = self.connect_secret(&target).await?;
                zmail_jmap::ensure_snoozed_mailbox(&target, &secret).await?
            }
            ProtocolKind::Proton => {
                bail!("Snooze isn't available for Proton Mail accounts yet.")
            }
        };
        // Added without touching anything else; the next sync lists it.
        self.inner.store.merge_account_snapshot(
            account_id,
            &AccountSyncSnapshot {
                checkpoint: String::new(),
                detail: String::new(),
                identities: None,
                mailboxes: vec![mailbox],
            },
        )?;
        self.inner
            .store
            .snoozed_mailbox_id(account_id)?
            .context("the Snoozed folder was made but is not stored")
    }

    /// Starts the snooze timer once (see the module docs).
    pub(crate) fn start_snooze_timer(&self) {
        if self
            .inner
            .snooze_timer_started
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let service = self.clone();
        let mut wake = self.inner.wake.subscribe();
        self.inner.handle.spawn(async move {
            // The accounts asked to sync for a due reminder already.
            let mut awaiting = Vec::new();
            loop {
                if let Ok(woken) = service.wake_due_snoozes(None) {
                    let mut accounts = woken
                        .iter()
                        .map(|woken| woken.account_id)
                        .collect::<Vec<_>>();
                    accounts.sort_unstable();
                    accounts.dedup();
                    for account_id in accounts {
                        service.request_sync(account_id);
                    }
                }
                let _ = service.settle_follow_up_reminders(None, &mut awaiting);
                let next = service.inner.store.next_snooze_wake().ok().flatten();
                let now = Stamp::now();
                // A reminder already due waits for its account's sync,
                // which settles it; the timer need not hurry for it.
                let reminder = service
                    .inner
                    .store
                    .next_follow_up_reminder()
                    .ok()
                    .flatten()
                    .filter(|at| zmail_core::time::parse_timestamp(at).is_some_and(|at| at > now));
                let delay = timer_delay(earliest(next.as_deref(), reminder.as_deref()), now);
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    changed = wake.changed() => {
                        if changed.is_err() {
                            tokio::time::sleep(delay).await;
                        }
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zmail_core::MailboxSnapshot;
    use zmail_security::InMemorySecretStore;
    use zmail_store::LocalStore;

    use super::*;

    fn service() -> (Arc<LocalStore>, SyncService) {
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let service = SyncService::new(
            tokio::runtime::Handle::current(),
            store.clone(),
            InMemorySecretStore::shared(),
        );
        (store, service)
    }

    #[tokio::test]
    async fn a_stored_snoozed_folder_is_used_without_asking_the_server() {
        let (store, service) = service();
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account");
        store
            .merge_account_snapshot(
                account_id,
                &AccountSyncSnapshot {
                    checkpoint: String::new(),
                    detail: String::new(),
                    identities: None,
                    mailboxes: vec![MailboxSnapshot {
                        name: "Snoozed".to_owned(),
                        role: Some("snoozed".to_owned()),
                        ..MailboxSnapshot::default()
                    }],
                },
            )
            .expect("merges");
        let stored = store
            .snoozed_mailbox_id(account_id)
            .expect("lookup")
            .expect("stored");

        assert_eq!(
            service
                .ensure_snoozed_mailbox_and_wait(account_id)
                .await
                .expect("found"),
            stored
        );
    }

    #[tokio::test]
    async fn proton_accounts_cannot_snooze_yet() {
        let (store, service) = service();
        let account_id = store
            .create_demo_account(ProtocolKind::Proton)
            .expect("account");

        let error = service
            .ensure_snoozed_mailbox_and_wait(account_id)
            .await
            .expect_err("refused");

        assert_eq!(
            error.to_string(),
            "Snooze isn't available for Proton Mail accounts yet."
        );
        assert!(
            store
                .snoozed_mailbox_id(account_id)
                .expect("lookup")
                .is_none()
        );
    }

    fn at(rfc3339: &str) -> Stamp {
        zmail_core::time::parse_timestamp(rfc3339).expect("a time")
    }

    #[test]
    fn the_timer_wakes_for_the_earlier_of_a_snooze_and_a_reminder() {
        let snooze = "2026-12-03T08:00:00Z";
        let reminder = "2026-12-02T09:30:00Z";
        assert_eq!(earliest(Some(snooze), Some(reminder)), Some(reminder));
        assert_eq!(earliest(Some(reminder), Some(snooze)), Some(reminder));
        assert_eq!(earliest(None, Some(snooze)), Some(snooze));
        assert_eq!(earliest(Some(snooze), None), Some(snooze));
        assert_eq!(earliest(None, None), None);
    }

    #[test]
    fn the_timer_sleeps_until_the_next_wake_but_never_long() {
        let now = at("2026-12-02T09:00:00Z");
        assert_eq!(
            timer_delay(Some("2026-12-02T09:00:20Z"), now),
            Duration::from_secs(20)
        );
        assert_eq!(
            timer_delay(Some("2026-12-03T08:00:00Z"), now),
            SNOOZE_CHECK_INTERVAL
        );
        assert_eq!(timer_delay(None, now), SNOOZE_CHECK_INTERVAL);
        assert_eq!(
            timer_delay(Some("2026-12-02T08:00:00Z"), now),
            Duration::from_secs(1),
            "one already due is looked at again in a second"
        );
        assert_eq!(timer_delay(Some("not a time"), now), SNOOZE_CHECK_INTERVAL);
    }
}
