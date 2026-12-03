//! Proton Mail accounts in the sync runtime (ADR 0004).
//!
//! A Proton account connects with a live session rather than a stored
//! secret: [`SyncService::connect`] hands the adapters a [`Credentials`].
//! The Proton half only exists with the `proton` feature, which `zmail-app`
//! does not enable until the local store is encrypted at rest (#139);
//! without it a Proton account fails to connect with a clear message and
//! is never watched.
//!
//! A Proton sync writes in two steps. First the account's events since the
//! checkpoint are applied in place: changed messages, renamed, added and
//! removed mailboxes, and the identities (the first time, its newest mail
//! replaces the empty mirror, as other protocols' snapshots do). Then,
//! while the checkpoint has a backfill cursor, the next stretch of older
//! mail is merged in without removing anything and without new-mail
//! notifications; after a refresh request the stretch is written as a
//! delta instead, so each listed message lands where Proton has it. Each step stores its
//! checkpoint, so a failure resumes where it stopped, and the next sync is
//! scheduled [`BACKFILL_PAUSE`] later until the history is complete;
//! write-back, sending and events run between the stretches. A sync that
//! stops at its event limit with events still waiting has the next start
//! as soon as it ends (#641).

use std::time::Duration;

#[cfg(not(feature = "proton"))]
use anyhow::bail;
use anyhow::{Context, Result};
use zmail_core::{OutgoingMessage, ProtocolKind, SyncTarget};

use crate::{SyncService, backoff::Backoff, wake::unless_woken};

/// The pause between two syncs that fetch older Proton mail.
#[cfg(feature = "proton")]
const BACKFILL_PAUSE: Duration = Duration::from_millis(1500);

/// `checkpoint` with the cost of the stretch that produced it, or without
/// one once the history is complete.
#[cfg(feature = "proton")]
fn with_stretch(checkpoint: &str, stretch: Option<zmail_proton::StretchCost>) -> String {
    match zmail_proton::ProtonCheckpoint::parse(checkpoint) {
        Some(parsed) => zmail_proton::ProtonCheckpoint {
            last_stretch: stretch,
            ..parsed
        }
        .to_json(),
        None => checkpoint.to_owned(),
    }
}

/// Whole milliseconds, saturating.
#[cfg(feature = "proton")]
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// The wall clock in milliseconds since the Unix epoch; 0 before it.
#[cfg(feature = "proton")]
fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, millis)
}

/// The account's saved key records a Proton send starts from: the keys the
/// user trusted and the pins remembered from verified contact cards.
#[cfg(feature = "proton")]
pub(crate) fn recipient_keys(
    store: &zmail_store::LocalStore,
    account_id: i64,
) -> Result<zmail_core::key_change::RecipientKeys> {
    Ok(zmail_core::key_change::RecipientKeys::new(
        store.trusted_recipient_keys(account_id)?,
        store.remembered_recipient_pins(account_id)?,
    ))
}

/// Saves what a Proton send saw on verified contact cards (ADR 0004,
/// "Contact cards that go missing"), whether the send went or stopped,
/// and hands back how the send went. A send that went is never reported
/// failed for a record that could not be saved, which would send it
/// again; a send that failed keeps its own error.
#[cfg(feature = "proton")]
pub(crate) fn save_noted_pins(
    store: &zmail_store::LocalStore,
    account_id: i64,
    sent: Result<()>,
    keys: &zmail_core::key_change::RecipientKeys,
) -> Result<()> {
    for pins in keys.take_noted() {
        // A record that cannot be saved now is noted again by the next
        // send that uses the card.
        let _ = store.remember_recipient_pins(account_id, &pins);
    }
    sent
}

/// What a protocol adapter connects with.
pub(crate) enum Credentials {
    /// A password or OAuth2 access token (IMAP and JMAP), wiped when
    /// dropped.
    Secret(zeroize::Zeroizing<String>),
    /// A resumed Proton session.
    #[cfg(feature = "proton")]
    Proton(std::sync::Arc<zmail_proton::ProtonSession>),
}

/// The client configuration for Proton's production API: Bridge's TLS pins
/// and Zmail's identity: Bridge's `x-pm-appversion` and a User-Agent
/// naming Zmail (ADR 0004).
#[cfg(feature = "proton")]
pub fn proton_production_config(version: &str) -> Result<zmail_proton::ClientConfig> {
    let app_version = zmail_proton::AppVersion::zmail(version)?;
    Ok(zmail_proton::ClientConfig::production(app_version)?)
}

impl SyncService {
    /// Resolves what the account's adapter connects with.
    pub(crate) async fn connect(&self, target: &SyncTarget) -> Result<Credentials> {
        match target.protocol {
            ProtocolKind::Proton => self.connect_proton(target).await,
            ProtocolKind::Imap | ProtocolKind::Jmap => {
                let secret = self.connect_secret(target).await.with_context(|| {
                    format!(
                        "missing or inaccessible credentials for account {}",
                        target.id
                    )
                })?;
                Ok(Credentials::Secret(secret))
            }
        }
    }

    /// Sets up Proton support: the API client configuration (the
    /// production host and pins, or the test harness) used for every
    /// Proton account's session.
    #[cfg(feature = "proton")]
    pub fn configure_proton(&self, config: zmail_proton::ClientConfig) -> Result<()> {
        let sessions = zmail_proton::ProtonSessions::new(config, self.inner.secrets.clone())?;
        *self
            .inner
            .proton
            .lock()
            .expect("proton session mutex should not be poisoned") =
            Some(std::sync::Arc::new(sessions));
        Ok(())
    }

    /// Sets how much of the message listing each Proton sync does. Zmail
    /// keeps Bridge's page size and its own first-sync and backfill page
    /// counts ([`zmail_proton::SyncPaging::default`]); tests use small
    /// pages so a handful of messages spans several stretches.
    #[cfg(feature = "proton")]
    pub fn set_proton_paging(&self, paging: zmail_proton::SyncPaging) {
        *self
            .inner
            .proton_paging
            .lock()
            .expect("proton paging mutex should not be poisoned") = paging;
    }

    /// Syncs a Proton account's mail and returns the status detail and the
    /// checkpoint to record: the events become changes to just the messages
    /// they name (or a first sync replaces the mirror), then the next
    /// stretch of older mail is merged in.
    #[cfg(feature = "proton")]
    pub(crate) async fn sync_proton_mail(
        &self,
        target: &SyncTarget,
        session: &zmail_proton::ProtonSession,
    ) -> Result<(String, String)> {
        use std::collections::HashSet;

        use zmail_core::SyncPhase;

        let account_id = target.id;
        let store = &self.inner.store;
        let paging = *self
            .inner
            .proton_paging
            .lock()
            .expect("proton paging mutex should not be poisoned");
        let mailboxes: HashSet<String> = store
            .list_mailboxes(account_id)?
            .into_iter()
            .map(|mailbox| mailbox.name)
            .collect();
        let progress = |detail: &str| {
            // Progress is only shown; a failed write must not stop the sync.
            let _ = store.record_sync_progress(account_id, detail);
        };

        // What a stretch of older mail costs is kept for the sync details
        // (#478), timed from here.
        let started = std::time::Instant::now();
        let started_at_ms = unix_millis();
        let previous_stretch = target
            .checkpoint
            .as_deref()
            .and_then(zmail_proton::ProtonCheckpoint::parse)
            .and_then(|checkpoint| checkpoint.last_stretch);

        let (update, event_requests) = zmail_proton::tally(zmail_proton::discover_and_sync(
            target, session, &mailboxes, &paging, &progress,
        ))
        .await;
        let update = update?;
        match &update {
            zmail_proton::MirrorUpdate::Replace(snapshot) => {
                // A resync diffs against the whole mirror for its new-mail
                // notifications; a first sync has nothing to diff against.
                let existing = if mailboxes.is_empty() {
                    Vec::new()
                } else {
                    self.local_mirror(account_id)?
                };
                self.write_snapshot(target, &existing, snapshot)?;
                self.inner.index_wake.notify_one();
            }
            zmail_proton::MirrorUpdate::Apply { delta, created, .. } => {
                store.begin_sync_attempt(
                    account_id,
                    SyncPhase::Syncing,
                    "Writing Proton changes into the local mirror",
                )?;
                let unknown: HashSet<String> = store
                    .apply_mail_delta(account_id, delta)?
                    .into_iter()
                    .collect();
                // New mail is what the events created and the mirror did not
                // hold; an update placing older mail the backfill has not
                // reached is not.
                let arrived: HashSet<&str> = created
                    .iter()
                    .filter(|id| unknown.contains(*id))
                    .map(String::as_str)
                    .collect();
                self.notify_arrivals(
                    target,
                    crate::collect_delta_arrivals(&mailboxes, delta, &arrived),
                );
                self.inner.index_wake.notify_one();
            }
            zmail_proton::MirrorUpdate::Unchanged { .. } => {}
        }
        store.record_sync_checkpoint(account_id, update.checkpoint())?;
        let mut detail = update.detail().to_owned();
        let mut checkpoint = update.checkpoint().to_owned();

        let backfill =
            zmail_proton::backfill_older_mail(session, &checkpoint, &paging, &progress).await?;
        if let Some(backfill) = backfill {
            store.begin_sync_attempt(account_id, SyncPhase::Syncing, &backfill.snapshot.detail)?;
            let writing = std::time::Instant::now();
            // Older mail never notifies: it is history, not new mail.
            match backfill.relist_delta() {
                Some(delta) => {
                    store.apply_mail_delta(account_id, &delta)?;
                }
                None => store.merge_account_snapshot(account_id, &backfill.snapshot)?,
            }
            let write_ms = millis(writing.elapsed());
            let stretch = (!backfill.complete).then(|| zmail_proton::StretchCost {
                messages: backfill.listed,
                total_ms: millis(started.elapsed()),
                events: event_requests.into(),
                lookups: backfill.lookups.into(),
                pages: backfill.pages.into(),
                write_ms,
                ended_at_ms: unix_millis(),
                since_previous_ms: zmail_proton::StretchCost::gap_after(
                    previous_stretch.as_ref(),
                    started_at_ms,
                ),
            });
            let stored = with_stretch(&backfill.snapshot.checkpoint, stretch);
            store.record_sync_checkpoint(account_id, &stored)?;
            self.inner.index_wake.notify_one();
            checkpoint = stored;
            if !backfill.complete {
                detail = backfill.snapshot.detail;
                let service = self.clone();
                self.inner.handle.spawn(async move {
                    tokio::time::sleep(BACKFILL_PAUSE).await;
                    service.request_sync(account_id);
                });
            }
        }
        // A label whose mail could not be listed is said once, by the sync
        // that read its event; the sync itself carried on (#641).
        if let Some(warning) = update.warning() {
            detail = format!("{}. {warning}", detail.trim_end_matches('.'));
        }
        // Events still waiting past this sync's limit are read by the next
        // sync straight away, not at the next event poll 20 to 40 s later
        // (#641). Asked while this sync runs, it starts as this one ends.
        if update.events_pending() {
            self.request_sync(account_id);
        }
        // A refresh token the keychain refused is said in the account's
        // status, so the user knows why the next start would ask to sign
        // in again. The sync itself worked, and sending must carry on, so
        // this is its report rather than a failure.
        if let Err(error) = session.save_refresh_token() {
            detail = format!("Synced, but {error:#}");
        }
        // A key that does not unlock is said in the account's status,
        // naming the key and why, until the keys unlock again (#704). The
        // first sync of a session unlocks them if nothing has yet; after
        // that, opening or sending mail unlocks them and asks for a sync
        // when what it found changed (`Self::report_key_change`), and an
        // address event read by this sync unlocked that address's keys
        // again (#718).
        session.check_keys().await;
        if let Some(warning) = session.key_warning() {
            detail = format!("{}. {warning}", detail.trim_end_matches('.'));
        }
        // Contacts whose card did not verify when mail was sent to them
        // (the mail went) stay in the report until a later send finds them
        // in order: the report is what both frontends show without anything
        // being marked failed.
        if let Some(warning) = session.contact_warning() {
            detail = format!("{}. {warning}", detail.trim_end_matches('.'));
        }
        Ok((detail, checkpoint))
    }

    /// Starts signing in to a Proton account for onboarding, on the
    /// shared Proton connection. Drive its steps with [`Self::run_proton`].
    #[cfg(feature = "proton")]
    pub fn begin_proton_sign_in(
        &self,
        username: &str,
        password: &str,
    ) -> Result<zmail_proton::ProtonSignIn> {
        let sessions = self
            .proton_sessions()
            .context("Proton support has not been configured")?;
        Ok(zmail_proton::ProtonSignIn::new(
            sessions.manager().clone(),
            username,
            password,
        ))
    }

    /// Runs a Proton sign-in step on the sync runtime. The returned future
    /// can be awaited from any executor (the UI's).
    #[cfg(feature = "proton")]
    pub fn run_proton<F>(
        &self,
        future: F,
    ) -> impl std::future::Future<Output = Result<F::Output>> + use<F>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let task = self.inner.handle.spawn(future);
        async move { task.await.context("the Proton sign-in task stopped") }
    }

    #[cfg(feature = "proton")]
    fn proton_sessions(&self) -> Option<std::sync::Arc<zmail_proton::ProtonSessions>> {
        self.inner
            .proton
            .lock()
            .expect("proton session mutex should not be poisoned")
            .clone()
    }

    #[cfg(feature = "proton")]
    async fn connect_proton(&self, target: &SyncTarget) -> Result<Credentials> {
        let sessions = self
            .proton_sessions()
            .context("Proton support has not been configured")?;
        Ok(Credentials::Proton(sessions.session(target.id).await?))
    }

    #[cfg(not(feature = "proton"))]
    async fn connect_proton(&self, _target: &SyncTarget) -> Result<Credentials> {
        bail!("this build of Zmail has no Proton Mail support")
    }

    /// Delivers an outbox message through the account's Proton session
    /// (Bridge's SMTP send path). The outbox's undo window and retries
    /// apply as for SMTP and JMAP: this runs when the job is claimed.
    pub(crate) async fn deliver_proton(
        &self,
        target: &SyncTarget,
        message: &OutgoingMessage,
    ) -> Result<()> {
        if target.protocol != ProtocolKind::Proton {
            anyhow::bail!("Proton submission needs a Proton account");
        }
        #[cfg(feature = "proton")]
        {
            let Credentials::Proton(session) = self.connect_proton(target).await? else {
                anyhow::bail!("Proton accounts need a Proton session");
            };
            let keys = recipient_keys(&self.inner.store, target.id)?;
            let sent = zmail_proton::submit_outgoing_message(&session, message, &keys).await;
            self.report_key_change(target.id, &session);
            save_noted_pins(&self.inner.store, target.id, sent, &keys)
        }
        #[cfg(not(feature = "proton"))]
        {
            let _ = message;
            self.connect_proton(target).await.map(|_| ())
        }
    }

    /// Asks for a sync of the account when what its session found
    /// unlocking the keys changed since its last sync report: a send or a
    /// body download found a key that does not unlock, or the keys
    /// unlocked again. The sync puts it in the account's status (#704).
    #[cfg(feature = "proton")]
    pub(crate) fn report_key_change(&self, account_id: i64, session: &zmail_proton::ProtonSession) {
        if session.key_warning_changed() {
            self.request_sync(account_id);
        }
    }

    /// Looks for the message an interrupted send was sending on a Proton
    /// account, by its Message-ID (see [`crate::interrupted`]).
    pub(crate) async fn find_interrupted_proton_send(
        &self,
        target: &SyncTarget,
        message_id: &str,
    ) -> Result<crate::interrupted::InterruptedSend> {
        #[cfg(feature = "proton")]
        {
            use crate::interrupted::{InterruptedSend, ResumeSend};

            let Credentials::Proton(session) = self.connect_proton(target).await? else {
                anyhow::bail!("Proton accounts need a Proton session");
            };
            Ok(
                match zmail_proton::find_outgoing_message(&session, message_id).await? {
                    zmail_proton::OutgoingTrace::Sent => InterruptedSend::Sent,
                    zmail_proton::OutgoingTrace::Draft(draft_id) => {
                        InterruptedSend::Resume(ResumeSend::ProtonDraft(draft_id))
                    }
                    zmail_proton::OutgoingTrace::None => InterruptedSend::NotSent,
                },
            )
        }
        #[cfg(not(feature = "proton"))]
        {
            let _ = message_id;
            self.connect_proton(target).await?;
            anyhow::bail!("this build of Zmail has no Proton Mail support")
        }
    }

    /// Sends the draft an interrupted send left on a Proton account, as
    /// [`Self::deliver_proton`] would have sent the message.
    pub(crate) async fn resume_proton_send(
        &self,
        target: &SyncTarget,
        draft_id: &str,
        message: &OutgoingMessage,
    ) -> Result<()> {
        #[cfg(feature = "proton")]
        {
            let Credentials::Proton(session) = self.connect_proton(target).await? else {
                anyhow::bail!("Proton accounts need a Proton session");
            };
            let keys = recipient_keys(&self.inner.store, target.id)?;
            let sent = zmail_proton::send_existing_draft(&session, draft_id, message, &keys).await;
            save_noted_pins(&self.inner.store, target.id, sent, &keys)
        }
        #[cfg(not(feature = "proton"))]
        {
            let _ = (draft_id, message);
            self.connect_proton(target).await.map(|_| ())
        }
    }

    /// Whether a Proton account has a session to resume (and this build
    /// can resume it).
    pub(crate) fn has_proton_session(&self, account_id: i64) -> bool {
        #[cfg(feature = "proton")]
        {
            self.proton_sessions().is_some()
                && zmail_proton::has_session(self.inner.secrets.as_ref(), account_id)
        }
        #[cfg(not(feature = "proton"))]
        {
            let _ = account_id;
            false
        }
    }

    /// Drops a removed account's Proton session.
    pub(crate) async fn forget_proton_session(&self, account_id: i64) {
        #[cfg(feature = "proton")]
        if let Some(sessions) = self.proton_sessions() {
            sessions.forget(account_id).await;
        }
        #[cfg(not(feature = "proton"))]
        let _ = account_id;
    }

    /// The message of a Proton send that stopped because the recipient's
    /// contact card could not be verified
    /// ([`zmail_proton::UnverifiedContactCard`]), if `error` is one. Only
    /// the user can fix that, in the Proton Mail web app, so the outbox
    /// fails the message at once with these words instead of retrying.
    pub(crate) fn unverified_contact_card(error: &anyhow::Error) -> Option<String> {
        #[cfg(feature = "proton")]
        {
            error
                .chain()
                .find_map(|cause| cause.downcast_ref::<zmail_proton::UnverifiedContactCard>())
                .map(ToString::to_string)
        }
        #[cfg(not(feature = "proton"))]
        {
            let _ = error;
            None
        }
    }

    /// Signs a removed Proton account's session out on Proton's side, in
    /// the background and best effort, so its refresh token stops working
    /// wherever a copy may be (the keychain entry that could not be
    /// deleted, a backup). `uid` and `refresh_token` are the stored
    /// session, read before the account's keychain entries were deleted;
    /// the session Zmail has open is used when there is one. Never waits
    /// for the network: removing an account works offline.
    pub fn sign_out_proton_session(
        &self,
        account_id: i64,
        uid: Option<String>,
        refresh_token: Option<zeroize::Zeroizing<String>>,
    ) {
        #[cfg(feature = "proton")]
        if let Some(sessions) = self.proton_sessions() {
            let stored = uid
                .zip(refresh_token)
                .map(|(uid, refresh_token)| zmail_proton::StoredSession::new(uid, refresh_token));
            self.inner.handle.spawn(async move {
                sessions.sign_out(account_id, stored).await;
            });
        }
        #[cfg(not(feature = "proton"))]
        let _ = (account_id, uid, refresh_token);
    }

    /// Replaces a Proton account's session with a new sign-in (Sign In
    /// Again), while the old session may still be in use: `store` keeps
    /// the new session in the account's keychain slots
    /// (`zmail_setup::proton::store_signed_in_again`).
    ///
    /// Under the account's Proton session lock, its open session is
    /// dropped and stops writing refreshed tokens to the keychain, then it
    /// is signed out on Proton's side as [`Self::sign_out_proton_session`]
    /// does (best effort: the open session, else the stored one), and only
    /// then does `store` run. No session of the account is resumed until
    /// it has finished, so the keychain ends up holding the new UID and
    /// refresh token and nothing of the old session, even when the old one
    /// refreshes during the swap ([`zmail_proton::ProtonSessions::replace`]).
    #[cfg(feature = "proton")]
    pub fn replace_proton_session<F>(
        &self,
        account_id: i64,
        store: F,
    ) -> impl std::future::Future<Output = Result<()>> + Send + 'static + use<F>
    where
        F: std::future::Future<Output = Result<()>> + Send + 'static,
    {
        let sessions = self.proton_sessions();
        async move {
            sessions
                .context("Proton support has not been configured")?
                .replace(account_id, store)
                .await
        }
    }

    /// Watches a Proton account until the next reconnect: Bridge's event
    /// loop. Every 20 s plus up to 20 s of jitter it polls the event stream
    /// from the stored checkpoint, and syncs when something changed (the
    /// sync applies the events). A wake signal syncs at once.
    pub(crate) async fn watch_proton(
        &self,
        target: &SyncTarget,
        poll_interval: Duration,
        backoff: &mut Backoff,
        wake: &mut tokio::sync::watch::Receiver<u64>,
    ) {
        #[cfg(feature = "proton")]
        {
            let _ = poll_interval;
            if unless_woken(wake, tokio::time::sleep(zmail_proton::event_poll_delay()))
                .await
                .is_none()
            {
                backoff.reset();
                self.request_sync(target.id);
                return;
            }
            let checkpoint = self
                .inner
                .store
                .sync_target(target.id)
                .ok()
                .flatten()
                .and_then(|target| target.checkpoint)
                .filter(|checkpoint| !checkpoint.is_empty());
            let Some(checkpoint) = checkpoint else {
                // Never synced: the first sync sets the checkpoint.
                self.request_sync(target.id);
                return;
            };
            if zmail_proton::ProtonCheckpoint::parse(&checkpoint)
                .is_some_and(|checkpoint| checkpoint.backfill_pending())
            {
                // Older mail is still to come. Each sync schedules the next
                // stretch; this carries on after one that failed.
                backoff.reset();
                self.request_sync(target.id);
                return;
            }
            let changed = match self.connect_proton(target).await {
                Ok(Credentials::Proton(session)) => {
                    zmail_proton::has_new_events(&session, &checkpoint).await
                }
                Ok(Credentials::Secret(_)) => Ok(false),
                Err(error) => Err(error),
            };
            match changed {
                Ok(true) => {
                    backoff.reset();
                    self.request_sync(target.id);
                }
                Ok(false) => backoff.reset(),
                Err(_) => {
                    let _ = unless_woken(wake, tokio::time::sleep(backoff.next_delay())).await;
                }
            }
        }
        #[cfg(not(feature = "proton"))]
        {
            // Without Proton support no Proton account is watched; this
            // only keeps the loop from spinning if one ever is.
            let _ = (target, backoff);
            let _ = unless_woken(wake, tokio::time::sleep(poll_interval)).await;
        }
    }
}

#[cfg(all(test, feature = "proton"))]
mod tests {
    use std::sync::{Arc, Condvar, Mutex};

    use anyhow::Result;
    use zeroize::Zeroizing;
    use zmail_proton_api::{
        Auth, SaltedKeyPass,
        mock::{MockServer, Recorded, Reply},
    };
    use zmail_security::{InMemorySecretStore, SecretSlot, SecretStore};
    use zmail_store::LocalStore;

    use crate::SyncService;

    /// A send stopped by an unverifiable contact card is recognised
    /// through the send error's context, with the words the outbox shows.
    #[test]
    fn an_unverified_contact_card_is_found_through_the_send_error_context() {
        let error = anyhow::Error::new(zmail_proton::UnverifiedContactCard {
            recipient: "bob@example.org".to_owned(),
            reason: "signature verification failed".to_owned(),
        })
        .context("failed to get recipients")
        .context("failed to send the message through Proton");
        let message = SyncService::unverified_contact_card(&error).expect("found");
        assert!(message.starts_with("Not sent: the Proton contact for bob@example.org"));
        assert!(message.contains("Proton Mail web app"), "{message}");
        assert!(!message.contains("signature verification failed"));
        assert!(SyncService::unverified_contact_card(&anyhow::anyhow!("other")).is_none());
    }

    /// A Proton send reads the account's saved keys, and what it saw on
    /// verified contact cards is saved for the next one, failed or not.
    #[test]
    fn a_send_reads_the_saved_keys_and_saves_the_pins_it_saw() {
        use zmail_core::{
            ProtocolKind,
            key_change::{RecipientKeys, RecipientPins},
        };
        use zmail_store::LocalStore;

        const PINNED: &str = "0123456789ABCDEF0123456789ABCDEF01234567";
        const SERVED: &str = "89ABCDEF0123456789ABCDEF0123456789ABCDEF";
        let store = LocalStore::open_ephemeral().expect("store should open");
        let account_id = store
            .create_demo_account(ProtocolKind::Proton)
            .expect("account");
        let other = store
            .create_demo_account(ProtocolKind::Proton)
            .expect("account");
        store
            .trust_recipient_key(account_id, "bob@example.org", SERVED)
            .expect("trusted");
        store
            .remember_recipient_pins(
                account_id,
                &RecipientPins::new("bob@example.org", [PINNED.to_owned()], false),
            )
            .expect("remembered");

        let keys: RecipientKeys = super::recipient_keys(&store, account_id).expect("keys");
        assert_eq!(keys.trusted.len(), 1);
        assert_eq!(
            keys.pins_for("Bob@example.org").map(|pins| pins.encrypt),
            Some(false)
        );
        assert!(
            super::recipient_keys(&store, other)
                .expect("keys")
                .pins
                .is_empty()
        );

        keys.note(RecipientPins::new(
            "bob@example.org",
            [SERVED.to_owned()],
            true,
        ));
        keys.note(RecipientPins::new("alice@example.org", [], true));
        super::save_noted_pins(&store, account_id, Ok(()), &keys).expect("saved");
        assert!(keys.take_noted().is_empty(), "saved once");
        assert_eq!(
            store.remembered_recipient_pins(account_id).expect("pins"),
            [
                RecipientPins::new("alice@example.org", [], true),
                RecipientPins::new("bob@example.org", [SERVED.to_owned()], true),
            ]
        );
        assert!(
            store
                .remembered_recipient_pins(other)
                .expect("pins")
                .is_empty()
        );
    }

    // Issue #464: signing in to a Proton account again while its session
    // is still in use. The old session may refresh at any moment, and its
    // auth handler writes each new refresh token to the account's keychain
    // slot, so the swap must leave the new session alone in the keychain.

    const ACCOUNT: i64 = 7;
    /// The access token the old session holds once resumed. Requests with
    /// it are refused, so the old session refreshes on its next request.
    const STALE_ACCESS: &str = "old-access-2";

    /// A gate one thread opens and others wait at.
    #[derive(Clone, Default)]
    struct Latch(Arc<(Mutex<bool>, Condvar)>);

    impl Latch {
        fn open(&self) {
            let (open, changed) = &*self.0;
            *open.lock().expect("latch") = true;
            changed.notify_all();
        }

        /// Blocks until the latch opens. On a runtime worker (the mock
        /// server and the keychain wait there) the worker's other tasks
        /// are handed on first, so they do not wait with it.
        fn wait(&self) {
            tokio::task::block_in_place(|| {
                let (open, changed) = &*self.0;
                let mut guard = open.lock().expect("latch");
                while !*guard {
                    guard = changed.wait(guard).expect("latch");
                }
            });
        }

        /// Waits off the async workers.
        async fn reached(&self) {
            let latch = self.clone();
            tokio::task::spawn_blocking(move || latch.wait())
                .await
                .expect("the wait finished");
        }
    }

    /// A keychain that can hold one write of a refresh token half done.
    #[derive(Default)]
    struct Keychain {
        inner: InMemorySecretStore,
        /// The refresh token whose write is held, if any.
        held: Option<&'static str>,
        /// Opened when the held write starts.
        held_started: Latch,
        /// The held write goes on once this opens.
        release: Latch,
        /// Opened when the held write is done.
        held_done: Latch,
    }

    impl Keychain {
        fn read(&self, slot: SecretSlot) -> Option<String> {
            self.inner
                .get_account_secret_from_slot(ACCOUNT, slot)
                .ok()
                .map(|secret| secret.as_str().to_owned())
        }
    }

    impl SecretStore for Keychain {
        fn set_account_secret(&self, account_id: i64, secret: &str) -> Result<()> {
            self.inner.set_account_secret(account_id, secret)
        }

        fn get_account_secret(&self, account_id: i64) -> Result<Zeroizing<String>> {
            self.inner.get_account_secret(account_id)
        }

        fn delete_account_secret(&self, account_id: i64) -> Result<()> {
            self.inner.delete_account_secret(account_id)
        }

        fn set_account_secret_in_slot(
            &self,
            account_id: i64,
            slot: SecretSlot,
            secret: &str,
        ) -> Result<()> {
            if slot == SecretSlot::ProtonRefreshToken && self.held == Some(secret) {
                self.held_started.open();
                self.release.wait();
                self.inner
                    .set_account_secret_in_slot(account_id, slot, secret)?;
                self.held_done.open();
                return Ok(());
            }
            if self.held.is_some() && slot == SecretSlot::ProtonKeyPass && secret == "new-key-pass"
            {
                // The new session's last write: a held write still under
                // way finishes first, as it would if nothing waited for it.
                self.release.open();
                self.held_done.wait();
            }
            self.inner
                .set_account_secret_in_slot(account_id, slot, secret)
        }

        fn get_account_secret_from_slot(
            &self,
            account_id: i64,
            slot: SecretSlot,
        ) -> Result<Zeroizing<String>> {
            self.inner.get_account_secret_from_slot(account_id, slot)
        }

        fn delete_account_secret_in_slot(&self, account_id: i64, slot: SecretSlot) -> Result<()> {
            self.inner.delete_account_secret_in_slot(account_id, slot)
        }
    }

    fn tokens(uid: &str, access: &str, refresh: &str) -> Reply {
        Reply::json(
            200,
            serde_json::json!({"Code": 1000, "UID": uid, "AccessToken": access, "RefreshToken": refresh, "Scope": "full mail"}),
        )
    }

    /// Proton for the old and new sessions: each refresh token is good
    /// once; `refresh` answers the old session's second refresh.
    fn proton(request: &Recorded, refresh: impl Fn() -> Reply) -> Reply {
        match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/auth/v4/refresh") => match request.json()["RefreshToken"].as_str() {
                Some("old-1") => tokens("uid-old", STALE_ACCESS, "old-2"),
                Some("old-2") => refresh(),
                Some("new-1") => tokens("uid-new", "new-access-2", "new-2"),
                _ => Reply::json(
                    422,
                    serde_json::json!({"Code": 10013, "Error": "Invalid refresh token"}),
                ),
            },
            ("DELETE", "/auth/v4") => Reply::json(200, serde_json::json!({"Code": 1000})),
            _ if request.header("authorization") == Some(&format!("Bearer {STALE_ACCESS}")) => {
                Reply::json(
                    401,
                    serde_json::json!({"Code": 401, "Error": "Invalid access token"}),
                )
            }
            _ => Reply::json(
                200,
                serde_json::json!({"Code": 1000, "User": {"ID": "user-1", "Name": "rob", "Email": "rob@proton.test"}}),
            ),
        }
    }

    /// A sync service with Proton on `server`, and the old session
    /// stored for the account.
    fn service(
        runtime: &tokio::runtime::Runtime,
        server: &MockServer,
        keychain: &Arc<Keychain>,
    ) -> SyncService {
        let store = Arc::new(LocalStore::open_ephemeral().expect("store"));
        let service = SyncService::new(runtime.handle().clone(), store, keychain.clone());
        service
            .configure_proton(zmail_proton_api::mock::config(&server.url, None))
            .expect("Proton");
        for (slot, secret) in [
            (SecretSlot::ProtonUid, "uid-old"),
            (SecretSlot::ProtonRefreshToken, "old-1"),
            (SecretSlot::ProtonKeyPass, "old-key-pass"),
        ] {
            keychain
                .inner
                .set_account_secret_in_slot(ACCOUNT, slot, secret)
                .expect("stored");
        }
        service
    }

    /// What Sign In Again stores: the new session, as
    /// `ProtonSignIn::store` writes it.
    fn store_new_session(
        keychain: &Arc<Keychain>,
    ) -> impl Future<Output = Result<()>> + Send + 'static {
        let keychain = keychain.clone();
        async move {
            let auth = Auth {
                uid: "uid-new".to_owned(),
                access_token: "new-access-1".to_owned().into(),
                refresh_token: "new-1".to_owned().into(),
                ..Auth::default()
            };
            zmail_proton::store_new_session(
                keychain.as_ref(),
                ACCOUNT,
                &auth,
                &SaltedKeyPass::from_secret("new-key-pass"),
            )
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        // The mock server and the keychain hold threads while they wait.
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("runtime")
    }

    fn assert_only_the_new_session_is_kept(keychain: &Keychain) {
        assert_eq!(
            keychain.read(SecretSlot::ProtonUid).as_deref(),
            Some("uid-new")
        );
        assert_eq!(
            keychain.read(SecretSlot::ProtonRefreshToken).as_deref(),
            Some("new-1"),
            "the old session's refreshed token must not be written over the new one"
        );
        assert_eq!(
            keychain.read(SecretSlot::ProtonKeyPass).as_deref(),
            Some("new-key-pass")
        );
    }

    // Issue #478: a stretch of older mail stores what it cost, request by
    // request, in the checkpoint the sync details read.
    #[test]
    fn a_backfill_stretch_records_its_requests_and_rate_limiting() {
        use std::sync::atomic::{AtomicBool, Ordering};

        use zmail_core::ProtocolKind;

        fn meta(id: &str, time: i64) -> serde_json::Value {
            serde_json::json!({
                "ID": id, "AddressID": "addr-1", "ConversationID": format!("c-{id}"),
                "LabelIDs": ["0", "5"], "Subject": format!("Subject {id}"),
                "Sender": {"Name": "Alice", "Address": "alice@example.com"},
                "ToList": [{"Name": "", "Address": "rob@proton.test"}],
                "Flags": 1, "Time": time, "Unread": 0, "NumAttachments": 0,
            })
        }
        let ok = |body: serde_json::Value| {
            let mut body = body;
            body["Code"] = serde_json::json!(1000);
            Reply::json(200, body)
        };

        let runtime = runtime();
        let limited_once = Arc::new(AtomicBool::new(false));
        let server = {
            let limited_once = limited_once.clone();
            runtime.block_on(MockServer::start(move |request, _| {
                let path = request.path.split('?').next().unwrap_or_default();
                match (request.method.as_str(), path) {
                    ("POST", "/auth/v4/refresh") => tokens("uid-1", "access-1", "refresh-2"),
                    ("GET", "/core/v4/events/ev-1") => {
                        ok(serde_json::json!({"EventID": "ev-2", "More": 0}))
                    }
                    ("GET", "/core/v4/addresses") => {
                        if !limited_once.swap(true, Ordering::SeqCst) {
                            return Reply::json(
                                429,
                                serde_json::json!({"Code": 2028, "Error": "Too many requests"}),
                            )
                            .with_header("Retry-After", "0");
                        }
                        ok(serde_json::json!({"Addresses": [{
                            "ID": "addr-1", "Email": "rob@proton.test", "Status": 1,
                            "Type": 1, "Order": 1, "DisplayName": "Rob"
                        }]}))
                    }
                    ("GET", "/core/v4/labels") => {
                        let labels = if request.path.contains("Type=4") {
                            serde_json::json!([
                                {"ID": "0", "Name": "Inbox", "Path": "Inbox", "Type": 4},
                                {"ID": "5", "Name": "All Mail", "Path": "All Mail", "Type": 4}
                            ])
                        } else {
                            serde_json::json!([])
                        };
                        ok(serde_json::json!({"Labels": labels}))
                    }
                    ("POST", "/mail/v4/messages") => {
                        // Pages of four from the cursor, which comes back
                        // first.
                        let end_id = request.json()["EndID"].as_str().unwrap_or("").to_owned();
                        let start: i64 = end_id
                            .strip_prefix('m')
                            .and_then(|number| number.parse().ok())
                            .expect("a cursor");
                        let page: Vec<_> = (0..4)
                            .map(|step| {
                                let number = start - step;
                                meta(&format!("m{number}"), 1_700_000_000 + number)
                            })
                            .collect();
                        ok(serde_json::json!({"Messages": page}))
                    }
                    ("GET", "/core/v4/users") => user_reply(true),
                    other => panic!("unexpected request {other:?}"),
                }
            }))
        };

        let keychain = Arc::new(Keychain::default());
        let store = Arc::new(LocalStore::open_ephemeral().expect("store"));
        let account_id = store
            .create_demo_account(ProtocolKind::Proton)
            .expect("account");
        for (slot, secret) in [
            (SecretSlot::ProtonUid, "uid-1"),
            (SecretSlot::ProtonRefreshToken, "refresh-1"),
            (SecretSlot::ProtonKeyPass, "key-pass"),
        ] {
            keychain
                .inner
                .set_account_secret_in_slot(account_id, slot, secret)
                .expect("stored");
        }
        let service = SyncService::new(runtime.handle().clone(), store.clone(), keychain);
        service
            .configure_proton(zmail_proton_api::mock::config(&server.url, None))
            .expect("Proton");
        service.set_proton_paging(zmail_proton::SyncPaging {
            page_size: 4,
            first_sync_pages: 1,
            backfill_pages_per_run: 2,
        });
        // A mirror with mail, part way through its older mail, whose last
        // stretch ended a moment ago.
        store
            .merge_account_snapshot(
                account_id,
                &zmail_core::AccountSyncSnapshot {
                    checkpoint: String::new(),
                    detail: String::new(),
                    identities: None,
                    mailboxes: vec![zmail_core::MailboxSnapshot {
                        name: "INBOX".to_owned(),
                        role: Some("inbox".to_owned()),
                        ..zmail_core::MailboxSnapshot::default()
                    }],
                },
            )
            .expect("mirror");
        let previous = zmail_proton::ProtonCheckpoint {
            event_id: "ev-1".to_owned(),
            backfill_end_id: Some("m100".to_owned()),
            listed: 400,
            total: Some(10_000),
            labels: [("0", "INBOX"), ("5", "All Mail")]
                .into_iter()
                .map(|(id, name)| (id.to_owned(), name.to_owned()))
                .collect(),
            relist: false,
            last_stretch: Some(zmail_proton::StretchCost {
                ended_at_ms: super::unix_millis().saturating_sub(1_500),
                ..zmail_proton::StretchCost::default()
            }),
        };
        store
            .record_sync_checkpoint(account_id, previous.to_json())
            .expect("checkpoint");
        let target = store
            .sync_target(account_id)
            .expect("target")
            .expect("the account");

        let (_, checkpoint) = runtime.block_on(async {
            let session = service
                .proton_sessions()
                .expect("Proton is configured")
                .session(account_id)
                .await
                .expect("the session resumes");
            service
                .sync_proton_mail(&target, &session)
                .await
                .expect("synced")
        });

        let stored = zmail_proton::ProtonCheckpoint::parse(&checkpoint).expect("checkpoint");
        assert_eq!(stored.backfill_end_id.as_deref(), Some("m94"));
        let stretch = stored.last_stretch.expect("the stretch cost");
        assert_eq!(stretch.messages, 6, "two pages of three after the cursor");
        assert_eq!(stretch.events.requests, 1);
        // The addresses (once, retried after a 429) and three label types.
        assert_eq!(
            (stretch.lookups.requests, stretch.lookups.rate_limited),
            (4, 1)
        );
        assert_eq!((stretch.pages.requests, stretch.pages.rate_limited), (2, 0));
        assert_eq!(stretch.requests().requests, 7);
        assert!(stretch.lookups.waited_ms < 1_000, "Retry-After: 0");
        assert!(stretch.total_ms >= stretch.write_ms);
        assert!(stretch.ended_at_ms >= previous.last_stretch.expect("set").ended_at_ms);
        let gap = stretch.since_previous_ms.expect("a stretch just ended");
        assert!((1_500..60_000).contains(&gap), "{gap}");
        assert!(stretch.messages_per_minute().is_some());
        // What the store holds is what the sync returned.
        let summary = store
            .list_accounts()
            .expect("accounts")
            .into_iter()
            .find(|account| account.id == account_id)
            .expect("the account");
        assert_eq!(
            summary.sync_status.checkpoint.as_deref(),
            Some(checkpoint.as_str())
        );
        drop(server);
    }

    /// The old session's refresh is answered only once the new session is
    /// stored: what it then gets is written nowhere.
    #[test]
    fn a_refresh_answered_after_the_swap_leaves_the_new_session_alone() {
        let runtime = runtime();
        let keychain = Arc::new(Keychain::default());
        let refresh_started = Latch::default();
        let answer_refresh = Latch::default();
        let server = {
            let (started, answer) = (refresh_started.clone(), answer_refresh.clone());
            runtime.block_on(MockServer::start(move |request, _| {
                proton(request, || {
                    started.open();
                    answer.wait();
                    tokens("uid-old", "old-access-3", "old-3")
                })
            }))
        };
        let service = service(&runtime, &server, &keychain);

        runtime.block_on(async {
            let sessions = service.proton_sessions().expect("Proton is configured");
            let old = sessions
                .session(ACCOUNT)
                .await
                .expect("the old session resumes");
            assert_eq!(
                keychain.read(SecretSlot::ProtonRefreshToken).as_deref(),
                Some("old-2")
            );
            // A request on the old session refreshes it, and Proton is slow
            // to answer.
            let request = tokio::spawn(async move { old.client().get_user().await.map(|_| ()) });
            refresh_started.reached().await;

            service
                .replace_proton_session(ACCOUNT, store_new_session(&keychain))
                .await
                .expect("replaced");
            answer_refresh.open();
            let _ = request.await.expect("the request finished");
            assert_only_the_new_session_is_kept(&keychain);

            // The old session was signed out on Proton's side, and the next
            // sync resumes the new one.
            let signed_out = server.requests().into_iter().any(|request| {
                request.method == "DELETE" && request.header("x-pm-uid") == Some("uid-old")
            });
            assert!(signed_out, "the old session is signed out");
            let new = sessions
                .session(ACCOUNT)
                .await
                .expect("the new session resumes");
            assert_eq!(new.client().uid(), "uid-new");
            assert_eq!(
                keychain.read(SecretSlot::ProtonRefreshToken).as_deref(),
                Some("new-2")
            );
        });
    }

    /// The old session's refreshed token is being written when the swap
    /// starts: that write finishes before the new session goes in.
    #[test]
    fn a_refresh_written_during_the_swap_leaves_the_new_session_alone() {
        let runtime = runtime();
        let keychain = Arc::new(Keychain {
            held: Some("old-3"),
            ..Keychain::default()
        });
        let server = {
            let release = keychain.release.clone();
            runtime.block_on(MockServer::start(move |request, _| {
                if request.method == "DELETE" {
                    // Once the old session is signed out, the held write
                    // may finish.
                    release.open();
                }
                proton(request, || tokens("uid-old", "old-access-3", "old-3"))
            }))
        };
        let service = service(&runtime, &server, &keychain);

        runtime.block_on(async {
            let sessions = service.proton_sessions().expect("Proton is configured");
            let old = sessions
                .session(ACCOUNT)
                .await
                .expect("the old session resumes");
            let request = tokio::spawn(async move { old.client().get_user().await.map(|_| ()) });
            keychain.held_started.reached().await;

            service
                .replace_proton_session(ACCOUNT, store_new_session(&keychain))
                .await
                .expect("replaced");
            let _ = request.await.expect("the request finished");
            assert_only_the_new_session_is_kept(&keychain);
        });
    }

    /// Opens a latch when dropped, so a test that fails while the mock
    /// server waits at it still lets the server finish.
    struct OpenOnDrop(Latch);

    impl Drop for OpenOnDrop {
        fn drop(&mut self) {
            self.0.open();
        }
    }

    /// Issue #649: the sessions lock is per account. Signing one account
    /// in again holds its own lock across the old session's sign-out,
    /// which may take up to `SIGN_OUT_TIMEOUT`; another Proton account's
    /// session resumes meanwhile, so its sync does not wait for it.
    #[test]
    fn signing_one_account_in_again_does_not_hold_up_another() {
        const OTHER: i64 = 8;
        let runtime = runtime();
        let keychain = Arc::new(Keychain::default());
        let sign_out_started = Latch::default();
        let finish_sign_out = Latch::default();
        let _finish = OpenOnDrop(finish_sign_out.clone());
        let server = {
            let (started, finish) = (sign_out_started.clone(), finish_sign_out.clone());
            runtime.block_on(MockServer::start(move |request, _| {
                if request.method == "DELETE" && request.header("x-pm-uid") == Some("uid-old") {
                    // Proton is slow to sign the old session out.
                    started.open();
                    finish.wait();
                }
                if request.path == "/auth/v4/refresh"
                    && request.json()["RefreshToken"].as_str() == Some("other-1")
                {
                    return tokens("uid-other", "other-access-2", "other-2");
                }
                proton(request, || tokens("uid-old", "old-access-3", "old-3"))
            }))
        };
        let service = service(&runtime, &server, &keychain);
        for (slot, secret) in [
            (SecretSlot::ProtonUid, "uid-other"),
            (SecretSlot::ProtonRefreshToken, "other-1"),
            (SecretSlot::ProtonKeyPass, "other-key-pass"),
        ] {
            keychain
                .inner
                .set_account_secret_in_slot(OTHER, slot, secret)
                .expect("stored");
        }

        runtime.block_on(async {
            let sessions = service.proton_sessions().expect("Proton is configured");
            sessions
                .session(ACCOUNT)
                .await
                .expect("the old session resumes");
            let replace =
                tokio::spawn(service.replace_proton_session(ACCOUNT, store_new_session(&keychain)));
            sign_out_started.reached().await;

            let other =
                tokio::time::timeout(std::time::Duration::from_secs(5), sessions.session(OTHER))
                    .await
                    .expect("another account's session resumes while one signs in again")
                    .expect("the other session resumes");
            assert_eq!(other.client().uid(), "uid-other");

            finish_sign_out.open();
            replace.await.expect("the swap finished").expect("replaced");
            assert_only_the_new_session_is_kept(&keychain);
        });
    }

    /// Issue #649 (from #460): a Proton send checks its envelope when it
    /// sends, before anything reaches Proton, so an address that went bad
    /// after the draft was queued fails the job at once, naming it,
    /// instead of being retried.
    #[test]
    fn a_proton_send_to_an_invalid_address_fails_at_once_naming_it() {
        use zmail_core::{NewDraft, OutboxJobState, ProtocolKind};

        let runtime = runtime();
        let server = runtime.block_on(MockServer::start(|request, _| {
            match request.path.as_str() {
                "/auth/v4/refresh" => tokens("uid-1", "access-1", "refresh-2"),
                _ => Reply::json(200, serde_json::json!({"Code": 1000})),
            }
        }));
        let store = Arc::new(LocalStore::open_ephemeral().expect("store"));
        let account_id = store
            .create_demo_account(ProtocolKind::Proton)
            .expect("account");
        let secrets = InMemorySecretStore::shared();
        for (slot, secret) in [
            (SecretSlot::ProtonUid, "uid-1"),
            (SecretSlot::ProtonRefreshToken, "refresh-1"),
            (SecretSlot::ProtonKeyPass, "key-pass"),
        ] {
            secrets
                .set_account_secret_in_slot(account_id, slot, secret)
                .expect("stored");
        }
        let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
        service
            .configure_proton(zmail_proton_api::mock::config(&server.url, None))
            .expect("Proton");
        let identity_id = store.list_identities(account_id).expect("identities")[0].id;
        let draft_id = store
            .create_draft(&NewDraft {
                account_id,
                identity_id,
                to: vec!["bob@example.org".to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Spoiled".to_owned(),
                body: "Never sent".to_owned(),
                threading: Default::default(),
            })
            .expect("draft");
        store.queue_draft(draft_id).expect("queued");
        let mut job = store
            .claim_due_outbox_job(Some(account_id))
            .expect("claimed")
            .expect("due");
        // As an identity edited after queueing, or a job an older Zmail
        // queued, could leave it: the store checked it when it was queued.
        job.message.bcc = vec!["Eve <eve@example.org\r\nBcc: mallory@example.org>".to_owned()];

        let delivered = runtime.block_on(service.deliver_outbox_job(&job));
        service.record_attempt(&job, delivered).expect("recorded");
        let after = store
            .list_outbox_jobs(Some(account_id))
            .expect("jobs")
            .into_iter()
            .find(|summary| summary.id == job.job_id)
            .expect("job");
        assert_eq!(after.state, OutboxJobState::Failed, "{after:?}");
        assert_eq!(after.attempt_count, 1, "{after:?}");
        assert_eq!(after.next_attempt_at, None, "{after:?}");
        assert_eq!(
            after.last_error_message.as_deref(),
            Some(
                "Not an address Zmail can send to: Eve <eve@example.org\\r\\nBcc: mallory@example.org>"
            )
        );
        let asked: Vec<String> = server
            .requests()
            .into_iter()
            .map(|request| format!("{} {}", request.method, request.path))
            .filter(|request| !request.ends_with("/auth/v4/refresh"))
            .collect();
        assert!(
            asked.is_empty(),
            "nothing but the session was asked of Proton: {asked:?}"
        );
    }

    // Issue #641: what the Proton tests below share.

    fn ok(mut body: serde_json::Value) -> Reply {
        body["Code"] = serde_json::json!(1000);
        Reply::json(200, body)
    }

    const USER_KEY: &str =
        include_str!("../../zmail-proton-api/src/testdata/keys/user-key-password.asc");
    const ADDRESS_KEY: &str =
        include_str!("../../zmail-proton-api/src/testdata/keys/address-key.asc");

    /// The user, with one key locked with "password" (the key password
    /// `synced_proton_account` stores), or with a key that cannot be read.
    fn user_reply(readable: bool) -> Reply {
        let key = if readable { USER_KEY } else { "not a key" };
        ok(
            serde_json::json!({"User": {"ID": "user-1", "Name": "rob", "Keys": [
                {"ID": "user-key", "PrivateKey": key, "Primary": 1, "Active": 1, "Flags": 3},
            ]}}),
        )
    }

    /// An address with one key, `private_key`, and the token that opens
    /// `ADDRESS_KEY` with the user key.
    fn address(id: &str, email: &str, private_key: &str) -> serde_json::Value {
        serde_json::json!({"ID": id, "Email": email, "Status": 1, "Type": 1, "Order": 1,
            "DisplayName": "Rob", "Keys": [{"ID": format!("{id}-key"), "PrivateKey": private_key,
                "Token": include_str!("../../zmail-proton-api/src/testdata/keys/address-key-token.asc"),
                "Signature": include_str!(
                    "../../zmail-proton-api/src/testdata/keys/address-key-token-signature.asc"
                ),
                "Primary": 1, "Active": 1, "Flags": 3}]})
    }

    /// Proton's answers for a sync that reads events: the session
    /// refresh, the user and its keys, the address and the labels (Inbox, All Mail and
    /// `user_labels`); `None` for anything else.
    fn account_reply(request: &Recorded, user_labels: &serde_json::Value) -> Option<Reply> {
        let path = request.path.split('?').next().unwrap_or_default();
        Some(match (request.method.as_str(), path) {
            ("POST", "/auth/v4/refresh") => tokens("uid-1", "access-1", "refresh-2"),
            ("GET", "/core/v4/users") => user_reply(true),
            ("GET", "/core/v4/addresses") => ok(serde_json::json!({"Addresses": [
                address("addr-1", "rob@proton.test", ADDRESS_KEY),
            ]})),
            ("GET", "/core/v4/labels") => {
                let labels = if request.path.contains("Type=4") {
                    serde_json::json!([
                        {"ID": "0", "Name": "Inbox", "Path": "Inbox", "Type": 4},
                        {"ID": "5", "Name": "All Mail", "Path": "All Mail", "Type": 4}
                    ])
                } else if request.path.contains("Type=1") {
                    user_labels.clone()
                } else {
                    serde_json::json!([])
                };
                ok(serde_json::json!({"Labels": labels}))
            }
            _ => return None,
        })
    }

    /// A Proton account whose mirror holds the Inbox and All Mail, with
    /// its checkpoint at event `e0` and all of its history listed.
    fn synced_proton_account(
        runtime: &tokio::runtime::Runtime,
        server: &MockServer,
    ) -> (Arc<LocalStore>, SyncService, i64) {
        use zmail_core::ProtocolKind;

        let keychain = Arc::new(Keychain::default());
        let store = Arc::new(LocalStore::open_ephemeral().expect("store"));
        let account_id = store
            .create_demo_account(ProtocolKind::Proton)
            .expect("account");
        for (slot, secret) in [
            (SecretSlot::ProtonUid, "uid-1"),
            (SecretSlot::ProtonRefreshToken, "refresh-1"),
            (SecretSlot::ProtonKeyPass, "password"),
        ] {
            keychain
                .inner
                .set_account_secret_in_slot(account_id, slot, secret)
                .expect("stored");
        }
        let service = SyncService::new(runtime.handle().clone(), store.clone(), keychain);
        service
            .configure_proton(zmail_proton_api::mock::config(&server.url, None))
            .expect("Proton");
        let mailbox = |name: &str, role: &str| zmail_core::MailboxSnapshot {
            name: name.to_owned(),
            role: Some(role.to_owned()),
            ..zmail_core::MailboxSnapshot::default()
        };
        store
            .merge_account_snapshot(
                account_id,
                &zmail_core::AccountSyncSnapshot {
                    checkpoint: String::new(),
                    detail: String::new(),
                    identities: None,
                    mailboxes: vec![mailbox("INBOX", "inbox"), mailbox("All Mail", "all")],
                },
            )
            .expect("mirror");
        let checkpoint = zmail_proton::ProtonCheckpoint {
            event_id: "e0".to_owned(),
            labels: [("0", "INBOX"), ("5", "All Mail")]
                .into_iter()
                .map(|(id, name)| (id.to_owned(), name.to_owned()))
                .collect(),
            ..zmail_proton::ProtonCheckpoint::default()
        };
        store
            .record_sync_checkpoint(account_id, checkpoint.to_json())
            .expect("checkpoint");
        (store, service, account_id)
    }

    fn sync_status(store: &LocalStore, account_id: i64) -> zmail_core::SyncStatusSummary {
        store
            .list_accounts()
            .expect("accounts")
            .into_iter()
            .find(|account| account.id == account_id)
            .expect("the account")
            .sync_status
    }

    /// Issue #641 (row 31): a sync that stops at its event limit with more
    /// events waiting starts the next straight away, rather than leaving
    /// the rest to the next event poll 20 to 40 seconds later. One
    /// requested sync reads the whole backlog.
    #[test]
    fn a_sync_that_stops_at_its_event_limit_carries_on_straight_away() {
        const BACKLOG: usize = 1_050;

        let runtime = runtime();
        let server = runtime.block_on(MockServer::start(|request, _| {
            if let Some(reply) = account_reply(request, &serde_json::json!([])) {
                return reply;
            }
            let from: usize = request
                .path
                .strip_prefix("/core/v4/events/e")
                .and_then(|number| number.parse().ok())
                .unwrap_or_else(|| panic!("unexpected request {:?}", request.path));
            let next = from + 1;
            ok(serde_json::json!({
                "EventID": format!("e{next}"),
                "More": i64::from(next < BACKLOG),
            }))
        }));
        let (store, service, account_id) = synced_proton_account(&runtime, &server);

        service
            .sync_account_and_wait(account_id)
            .expect("the sync worked");

        let status = sync_status(&store, account_id);
        let checkpoint = zmail_proton::ProtonCheckpoint::parse(
            status.checkpoint.as_deref().expect("a checkpoint"),
        )
        .expect("a Proton checkpoint");
        assert_eq!(
            checkpoint.event_id,
            format!("e{BACKLOG}"),
            "the whole backlog was read"
        );
        let events_read = server
            .requests()
            .iter()
            .filter(|request| request.path.starts_with("/core/v4/events/"))
            .count();
        assert_eq!(events_read, BACKLOG, "each event read once, and no more");
        drop(server);
    }

    /// Issue #641 (row 32): a label added on Proton whose message list
    /// stays stale after the retries no longer fails every sync. Its
    /// mailbox is added, the account's report warns once, and the next
    /// sync carries on from after the event.
    #[test]
    fn a_label_whose_list_stays_stale_warns_once_and_the_sync_carries_on() {
        let runtime = runtime();
        let server = runtime.block_on(MockServer::start(|request, _| {
            let labels = serde_json::json!([
                {"ID": "l-stale", "Name": "Receipts", "Path": "Receipts", "Type": 1}
            ]);
            if let Some(reply) = account_reply(request, &labels) {
                return reply;
            }
            match (request.method.as_str(), request.path.as_str()) {
                ("GET", "/core/v4/events/e0") => ok(serde_json::json!({
                    "EventID": "e1", "More": 0,
                    "Labels": [{"ID": "l-stale", "Action": 1, "Label": labels[0]}],
                })),
                ("GET", "/core/v4/events/e1") => {
                    ok(serde_json::json!({"EventID": "e1", "More": 0}))
                }
                ("POST", "/mail/v4/messages") => {
                    assert_eq!(request.json()["LabelID"], "l-stale");
                    ok(serde_json::json!({"Messages": [], "Stale": 1}))
                }
                other => panic!("unexpected request {other:?}"),
            }
        }));
        let (store, service, account_id) = synced_proton_account(&runtime, &server);

        service
            .sync_account_and_wait(account_id)
            .expect("the sync carries on past the label");
        let status = sync_status(&store, account_id);
        assert!(
            status.detail.contains("Labels/Receipts"),
            "the report names the label: {:?}",
            status.detail
        );
        assert!(
            store
                .list_mailboxes(account_id)
                .expect("mailboxes")
                .iter()
                .any(|mailbox| mailbox.name == "Labels/Receipts"),
            "the label's mailbox is added"
        );
        let checkpoint = zmail_proton::ProtonCheckpoint::parse(
            status.checkpoint.as_deref().expect("a checkpoint"),
        )
        .expect("a Proton checkpoint");
        assert_eq!(checkpoint.event_id, "e1", "the event is not read again");

        service
            .sync_account_and_wait(account_id)
            .expect("the next sync works");
        let status = sync_status(&store, account_id);
        assert!(
            !status.detail.contains("Labels/Receipts"),
            "warned once: {:?}",
            status.detail
        );
        assert_eq!(status.failure_count, 0);
        drop(server);
    }

    /// Proton for a sync with no new events, whose user key is readable
    /// once `fixed` is set, and whose addresses are `addresses`.
    fn keyed_server(
        runtime: &tokio::runtime::Runtime,
        fixed: Arc<std::sync::atomic::AtomicBool>,
        addresses: serde_json::Value,
    ) -> MockServer {
        runtime.block_on(MockServer::start(move |request, _| {
            let path = request.path.split('?').next().unwrap_or_default();
            match (request.method.as_str(), path) {
                ("GET", "/core/v4/users") => {
                    user_reply(fixed.load(std::sync::atomic::Ordering::SeqCst))
                }
                ("GET", "/core/v4/addresses") => {
                    ok(serde_json::json!({"Addresses": addresses.clone()}))
                }
                ("GET", "/core/v4/events/e0") => {
                    ok(serde_json::json!({"EventID": "e0", "More": 0}))
                }
                _ => account_reply(request, &serde_json::json!([]))
                    .unwrap_or_else(|| panic!("unexpected request {:?}", request.path)),
            }
        }))
    }

    /// Issue #704: a user key that does not unlock is said in the
    /// account's status, naming the key and why, while the sync itself
    /// works; once the keys unlock again (opening mail, say), a sync is
    /// asked for and the status no longer says it.
    #[test]
    fn a_user_key_that_does_not_unlock_is_in_the_status_until_it_unlocks() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let runtime = runtime();
        let fixed = Arc::new(AtomicBool::new(false));
        let server = keyed_server(
            &runtime,
            fixed.clone(),
            serde_json::json!([address("addr-1", "rob@proton.test", ADDRESS_KEY)]),
        );
        let (store, service, account_id) = synced_proton_account(&runtime, &server);

        service
            .sync_account_and_wait(account_id)
            .expect("the sync works");
        let status = sync_status(&store, account_id);
        assert_eq!(status.phase, zmail_core::SyncPhase::Idle);
        assert_eq!(status.failure_count, 0);
        assert!(
            status.detail.contains(
                "Zmail could not unlock this account's keys, so it cannot read or send mail: \
                 Proton key with ID user-key could not be unlocked: Zmail could not read it ("
            ),
            "{:?}",
            status.detail
        );
        assert!(!status.detail.contains("password"), "{:?}", status.detail);

        // The keys unlock when next needed (opening a message), which
        // asks for a sync, and the status follows.
        fixed.store(true, Ordering::SeqCst);
        runtime.block_on(async {
            let session = service
                .proton_sessions()
                .expect("Proton is configured")
                .session(account_id)
                .await
                .expect("the session");
            session.unlocked_keys().await.expect("the keys unlock");
            service.report_key_change(account_id, &session);
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let status = sync_status(&store, account_id);
            // The sync's own progress replaces the status while it runs;
            // its report is what it leaves.
            if status.phase == zmail_core::SyncPhase::Idle
                && !status.detail.contains("could not unlock")
            {
                assert_eq!(status.failure_count, 0);
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the status still says {:?}",
                status.detail
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        drop(server);
    }

    /// Issue #704: an address whose keys do not unlock is named in the
    /// account's status with its key and why; the account's other
    /// addresses unlock, and the sync works.
    #[test]
    fn an_address_whose_keys_do_not_unlock_is_in_the_status() {
        let runtime = runtime();
        let server = keyed_server(
            &runtime,
            Arc::new(std::sync::atomic::AtomicBool::new(true)),
            serde_json::json!([
                address("addr-1", "rob@proton.test", ADDRESS_KEY),
                address("addr-2", "old@proton.test", "not a key"),
            ]),
        );
        let (store, service, account_id) = synced_proton_account(&runtime, &server);

        service
            .sync_account_and_wait(account_id)
            .expect("the sync works");
        let status = sync_status(&store, account_id);
        assert_eq!(status.phase, zmail_core::SyncPhase::Idle);
        assert!(
            status.detail.contains(
                "Zmail could not unlock the keys of old@proton.test, so its mail cannot be \
                 read and Zmail cannot send from it: Proton key with ID addr-2-key could not \
                 be unlocked: Zmail could not read it ("
            ),
            "{:?}",
            status.detail
        );
        assert!(
            !status.detail.contains("rob@proton.test"),
            "{:?}",
            status.detail
        );

        // The keys are unlocked once a session: the next sync says the
        // same without unlocking them again.
        let unlocks = || {
            server
                .requests()
                .iter()
                .filter(|request| request.path.starts_with("/core/v4/users"))
                .count()
        };
        let before = unlocks();
        service
            .sync_account_and_wait(account_id)
            .expect("the next sync works");
        assert_eq!(unlocks(), before);
        assert!(
            sync_status(&store, account_id)
                .detail
                .contains("Proton key with ID addr-2-key could not be unlocked")
        );
        drop(server);
    }

    /// Issue #718: an address event unlocks that address's keys again, so
    /// the account's status follows a key fixed or broken on Proton's
    /// side at the sync that reads the event, without signing in again.
    #[test]
    fn an_address_event_updates_the_key_warning_in_the_status() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Stage 0: old@'s key is broken. Stage 1: it was fixed, and an
        // event says the address changed. Stage 2: it broke again.
        let stage = Arc::new(AtomicUsize::new(0));
        let runtime = runtime();
        let server = {
            let stage = stage.clone();
            runtime.block_on(MockServer::start(move |request, _| {
                let stage = stage.load(Ordering::SeqCst);
                let path = request.path.split('?').next().unwrap_or_default();
                match (request.method.as_str(), path) {
                    ("GET", "/core/v4/addresses") => {
                        let old_key = if stage == 1 { ADDRESS_KEY } else { "not a key" };
                        ok(serde_json::json!({"Addresses": [
                            address("addr-1", "rob@proton.test", ADDRESS_KEY),
                            address("addr-2", "old@proton.test", old_key),
                        ]}))
                    }
                    ("GET", "/core/v4/events/e0") if stage >= 1 => {
                        ok(serde_json::json!({"EventID": "e1", "More": 0,
                            "Addresses": [{"ID": "addr-2", "Action": 2}]}))
                    }
                    ("GET", "/core/v4/events/e1") if stage >= 2 => {
                        ok(serde_json::json!({"EventID": "e2", "More": 0,
                            "Addresses": [{"ID": "addr-2", "Action": 2}]}))
                    }
                    ("GET", "/core/v4/events/e0" | "/core/v4/events/e1" | "/core/v4/events/e2") => {
                        let id = path.rsplit('/').next().unwrap_or_default();
                        ok(serde_json::json!({"EventID": id, "More": 0}))
                    }
                    _ => account_reply(request, &serde_json::json!([]))
                        .unwrap_or_else(|| panic!("unexpected request {:?}", request.path)),
                }
            }))
        };
        let (store, service, account_id) = synced_proton_account(&runtime, &server);
        let broken = "Zmail could not unlock the keys of old@proton.test, so its mail cannot be \
                      read and Zmail cannot send from it: Proton key with ID addr-2-key could \
                      not be unlocked";

        service.sync_account_and_wait(account_id).expect("synced");
        let status = sync_status(&store, account_id);
        assert!(status.detail.contains(broken), "{:?}", status.detail);

        stage.store(1, Ordering::SeqCst);
        service.sync_account_and_wait(account_id).expect("synced");
        let status = sync_status(&store, account_id);
        assert_eq!(status.phase, zmail_core::SyncPhase::Idle);
        assert!(
            !status.detail.contains("could not unlock"),
            "{:?}",
            status.detail
        );

        stage.store(2, Ordering::SeqCst);
        service.sync_account_and_wait(account_id).expect("synced");
        let status = sync_status(&store, account_id);
        assert!(status.detail.contains(broken), "{:?}", status.detail);
        drop(server);
    }
}
