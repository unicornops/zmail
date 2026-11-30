//! Automatic replies (#138): changing an account's when the user saves
//! one, on its JMAP server (`VacationResponse`) or, for an IMAP account,
//! as Zmail's Sieve script on its ManageSieve server
//! (`zmail_imap::sieve`); and reading an IMAP account's now and then
//! after a sync. A JMAP sync reads its own with the account's mail
//! (`zmail_jmap::discover_and_sync`). Each is recorded in the store.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use zmail_core::{
    ProtocolKind, SyncTarget,
    auto_reply::{AutoReply, AutoReplyChange, OWN_FILTERS_REFUSAL},
};
use zmail_imap::sieve::{self, SieveAutoReply, SieveUpdate, managesieve::SieveServer};

use crate::SyncService;

/// How long after reading an IMAP account's automatic reply it is read
/// again (a change made in Zmail is recorded as it is saved).
const SIEVE_RECHECK: Duration = Duration::from_secs(30 * 60);
/// How long after finding no ManageSieve server (or none with automatic
/// replies) it is looked for again.
const SIEVE_NOT_OFFERED_RECHECK: Duration = Duration::from_secs(6 * 60 * 60);

/// When an IMAP account's ManageSieve server is next asked, and for
/// which server and user name: new server settings make it due at once.
#[derive(Debug)]
pub(crate) struct SieveCheck {
    server: (String, String),
    next: Instant,
}

/// Said when a server turns out not to offer automatic replies.
const NOT_OFFERED: &str = "this account's server doesn't offer automatic replies";

impl SyncService {
    /// Sends `change` to the account's server and records the automatic
    /// reply the server then holds, which it returns. An empty change,
    /// an account that is gone and a Proton account are errors before
    /// anything is sent; so are a server that doesn't offer automatic
    /// replies, an IMAP server running the user's own Sieve filters
    /// (recorded, so the account says why), and the server's refusal,
    /// with its reason.
    ///
    /// Runs on the background runtime; awaiting it from another executor
    /// only waits for it.
    pub async fn set_auto_reply_and_wait(
        &self,
        account_id: i64,
        change: AutoReplyChange,
    ) -> Result<AutoReply> {
        let service = self.clone();
        self.inner
            .handle
            .spawn(async move { service.set_auto_reply(account_id, &change).await })
            .await
            .context("the automatic reply worker exited before returning a result")?
    }

    async fn set_auto_reply(&self, account_id: i64, change: &AutoReplyChange) -> Result<AutoReply> {
        if change.is_empty() {
            bail!("nothing changed");
        }
        let target = self
            .inner
            .store
            .sync_target(account_id)?
            .context("that account no longer exists")?;
        match target.protocol {
            ProtocolKind::Jmap => {
                let secret = self.connect_secret(&target).await?;
                let reply = zmail_jmap::update_auto_reply(&target, &secret, change).await?;
                self.inner
                    .store
                    .record_auto_reply(account_id, Some(&reply))?;
                Ok(reply)
            }
            ProtocolKind::Imap => {
                let secret = self.connect_secret(&target).await?;
                let server = SieveServer::for_imap_endpoint(&target.endpoint)?;
                let update = sieve::update_auto_reply(
                    &server,
                    &target.username,
                    &secret,
                    target.auth,
                    change,
                )
                .await?;
                self.next_sieve_check(&target, SIEVE_RECHECK);
                match update {
                    SieveUpdate::Saved { reply, limits } => {
                        self.inner.store.record_auto_reply_with_limits(
                            account_id,
                            Some(&reply),
                            limits,
                        )?;
                        Ok(reply)
                    }
                    SieveUpdate::OwnFilters { reply, limits } => {
                        self.inner.store.record_auto_reply_with_limits(
                            account_id,
                            Some(&reply),
                            limits,
                        )?;
                        bail!(OWN_FILTERS_REFUSAL)
                    }
                    SieveUpdate::NotOffered => {
                        self.inner.store.record_auto_reply(account_id, None)?;
                        bail!(NOT_OFFERED)
                    }
                }
            }
            ProtocolKind::Proton => bail!("Zmail can't set Proton Mail's automatic replies yet"),
        }
    }

    /// When the account's ManageSieve server is next asked, `after` from
    /// now.
    fn next_sieve_check(&self, target: &SyncTarget, after: Duration) {
        if let Ok(mut checks) = self.inner.sieve_checks.lock() {
            checks.insert(
                target.id,
                SieveCheck {
                    server: (target.endpoint.clone(), target.username.clone()),
                    next: Instant::now() + after,
                },
            );
        }
    }

    /// After an IMAP sync: reads the account's automatic reply from its
    /// ManageSieve server when it is due, and records it. No server, or
    /// one without automatic replies, clears what was recorded; a read
    /// that fails otherwise (a refused sign-in, say) leaves it.
    pub(crate) async fn refresh_sieve_auto_reply(&self, target: &SyncTarget, secret: &str) {
        let due = self
            .inner
            .sieve_checks
            .lock()
            .map(|checks| {
                checks.get(&target.id).is_none_or(|check| {
                    check.next <= Instant::now()
                        || check.server.0 != target.endpoint
                        || check.server.1 != target.username
                })
            })
            .unwrap_or(false);
        if !due {
            return;
        }
        let Ok(server) = SieveServer::for_imap_endpoint(&target.endpoint) else {
            return;
        };
        let read = sieve::read_auto_reply(&server, &target.username, secret, target.auth).await;
        let store = &self.inner.store;
        let after = match read {
            Ok(SieveAutoReply::Read { reply, limits }) => {
                let _ = store.record_auto_reply_with_limits(target.id, Some(&reply), limits);
                SIEVE_RECHECK
            }
            Ok(SieveAutoReply::NotOffered) => {
                let _ = store.record_auto_reply(target.id, None);
                SIEVE_NOT_OFFERED_RECHECK
            }
            Err(_) => SIEVE_RECHECK,
        };
        self.next_sieve_check(target, after);
    }
}
