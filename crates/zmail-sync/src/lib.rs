//! Background runtime bootstrap and sync supervision for Phase 3.

mod auto_reply;
#[cfg(test)]
mod auto_reply_tests;
mod backoff;
mod identities;
mod imap_watch;
mod interrupted;
mod outbox_sender;
mod proton;
mod snooze;
#[cfg(feature = "proton")]
pub use proton::proton_production_config;
mod wake;

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use backoff::Backoff;
use interrupted::InterruptedSend;
pub use outbox_sender::OutboxSender;
use proton::Credentials;
use tokio::{
    runtime::{Builder, Handle},
    sync::oneshot,
    time::sleep,
};
use wake::{WakeSignal, unless_woken};
use zeroize::Zeroizing;
use zmail_core::{
    AuthKind, INTERRUPTED_SEND_MESSAGE, MailboxSnapshot, OutboxJobState, PendingOutboxJob,
    ProtocolKind, RuntimeSummary, SubmissionKind, SyncPhase, SyncTarget, UnconfirmedSend,
    is_interrupted_send,
    key_change::{EncryptionKeyMissing, PinnedKeyChanged},
    reauth::{ReauthReason, ReauthRequired},
    time::parse_timestamp,
};
use zmail_notify::{NewMailArrival, NewMailBatch, Notifier};
use zmail_security::{SecretSlot, SecretStore};
use zmail_smtp::SubmissionConfig;
use zmail_store::{LocalStore, SyncLock};

mod indexer;
#[cfg(test)]
mod indexer_tests;
pub mod power;
#[cfg(test)]
mod send_later_tests;
mod server_search;
pub mod unsubscribe;

pub use indexer::{INDEX_BATCH_SIZE, INDEX_MAX_MESSAGE_BYTES, IndexPause, IndexReport};
pub use server_search::{SEARCH_SYNC_COOLDOWN, SERVER_SEARCH_MAX_HITS, ServerSearchReport};

const OUTBOX_POLL_INTERVAL: Duration = Duration::from_secs(5);
const OUTBOX_RETRY_BASE_DELAY: Duration = Duration::from_secs(30);
const MAX_OUTBOX_ATTEMPTS: usize = 3;
/// How long [`SyncService::process_outbox_and_wait`] waits for the messages
/// another outbox pass in this process is sending.
const OUTBOX_WAIT_LIMIT: Duration = Duration::from_secs(300);
/// How often a process sending an outbox message renews its claim on the
/// job ([`LocalStore::renew_outbox_claim`]), so the process that syncs
/// never takes a long send for an interrupted one.
const OUTBOX_HEARTBEAT_INTERVAL: Duration = if cfg!(test) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(15)
};
const MAIL_WATCHER_POLL_INTERVAL: Duration = Duration::from_secs(60);
const MAX_PENDING_OP_ATTEMPTS: i64 = 5;
/// How often a service built with [`SyncService::with_sync_lock`] tries the
/// sync lock while another process holds it, and, while it syncs, looks
/// for accounts another process added.
const SYNC_LOCK_INTERVAL: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(5)
};

/// What a frontend shows while another Zmail process syncs the store
/// ([`SyncService::runs_sync`] is `false`).
pub const SYNCS_ELSEWHERE: &str = "Sync runs in another Zmail window";
/// Refreshed tokens are recorded as expiring this many seconds early so a
/// connection attempt never races the true expiry.
const OAUTH2_REFRESH_MARGIN_SECS: i64 = 60;

/// Dedicated Tokio runtime host for background tasks.
#[derive(Debug)]
pub struct BackgroundRuntime {
    handle: Handle,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<thread::JoinHandle<()>>,
    summary: RuntimeSummary,
}

impl BackgroundRuntime {
    /// Starts a dedicated multithreaded Tokio runtime and verifies that task execution works.
    pub fn start(worker_threads: usize) -> Result<Self> {
        let (handle_tx, handle_rx) = mpsc::sync_channel(1);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        let join_handle = thread::Builder::new()
            .name("zmail-tokio-runtime".to_owned())
            .spawn(move || {
                let runtime = match Builder::new_multi_thread()
                    .worker_threads(worker_threads)
                    .thread_name("zmail-tokio-worker")
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = handle_tx.send(Err(error.to_string()));
                        return;
                    }
                };

                if handle_tx.send(Ok(runtime.handle().clone())).is_err() {
                    return;
                }

                runtime.block_on(async move {
                    let _ = shutdown_rx.await;
                });
            })
            .context("failed to spawn the dedicated tokio runtime thread")?;

        let handle = handle_rx
            .recv()
            .context("tokio runtime thread exited before it reported readiness")?
            .map_err(anyhow::Error::msg)?;

        Self::probe(&handle)?;

        Ok(Self {
            handle,
            shutdown_tx: Some(shutdown_tx),
            join_handle: Some(join_handle),
            summary: RuntimeSummary {
                worker_threads,
                bridge_verified: true,
            },
        })
    }

    /// Returns a cloneable Tokio handle for async protocol services.
    pub fn handle(&self) -> &Handle {
        &self.handle
    }

    /// Returns the startup summary presented by the shell.
    pub fn summary(&self) -> RuntimeSummary {
        self.summary.clone()
    }

    fn probe(handle: &Handle) -> Result<()> {
        let (probe_tx, probe_rx) = mpsc::sync_channel(1);
        handle.spawn(async move {
            let _ = probe_tx.send(());
        });

        probe_rx
            .recv_timeout(Duration::from_secs(1))
            .context("tokio runtime probe did not complete within one second")?;

        Ok(())
    }
}

impl Drop for BackgroundRuntime {
    fn drop(&mut self) {
        if let Some(shutdown_tx) = self.shutdown_tx.take() {
            let _ = shutdown_tx.send(());
        }

        if let Some(join_handle) = self.join_handle.take() {
            let _ = join_handle.join();
        }
    }
}

/// What opening a conversation downloaded
/// ([`SyncService::download_thread_bodies_and_wait`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BodyDownload {
    /// Messages whose bodies (or, on JMAP, headers) were stored.
    pub hydrated: usize,
    /// The download stopped at its batch budget with messages of the
    /// conversation still to download (Proton, #641). Downloading again
    /// fetches the next batch.
    pub more_to_download: bool,
}

impl BodyDownload {
    /// A download that left nothing behind.
    fn complete(hydrated: usize) -> Self {
        Self {
            hydrated,
            more_to_download: false,
        }
    }
}

/// Cloneable handle for background account supervisors.
#[derive(Clone)]
pub struct SyncService {
    inner: Arc<SyncServiceInner>,
}

struct SyncServiceInner {
    handle: Handle,
    store: Arc<LocalStore>,
    secrets: Arc<dyn SecretStore>,
    active_accounts: Mutex<HashSet<i64>>,
    /// Accounts whose running sync must run once more when it finishes,
    /// because a change was reported while it ran. Always locked after
    /// `active_accounts`.
    resync_requested: Mutex<HashSet<i64>>,
    outbox_supervisor_started: AtomicBool,
    /// The outbox jobs an outbox pass in this process has claimed and not
    /// finished trying, with their accounts. A job is added in the same
    /// step as its claim, so a pass that finds nothing left to claim sees
    /// every job another pass is still sending.
    outbox_sending: Mutex<HashMap<i64, i64>>,
    /// Woken whenever a job leaves `outbox_sending`.
    outbox_settled: tokio::sync::Notify,
    /// How long a `Sending` job's sender may stay silent before the job
    /// counts as an interrupted send (see [`interrupted`]).
    interrupted_send_after: Mutex<Duration>,
    /// Interrupted sends whose check failed (the server could not be
    /// asked), and when to check each again.
    interrupted_rechecks: Mutex<HashMap<i64, Instant>>,
    watched_accounts: Mutex<HashSet<i64>>,
    watcher_poll_interval: Mutex<Option<Duration>>,
    notifier: Mutex<Option<Arc<dyn Notifier>>>,
    indexer_started: AtomicBool,
    /// Wakes the background indexer, for example after a sync.
    index_wake: tokio::sync::Notify,
    /// Accounts with an indexing pass running.
    indexing_accounts: Mutex<HashSet<i64>>,
    power_monitor: Mutex<Arc<dyn power::PowerMonitor>>,
    /// When a server search last ran a sync for each account, so a burst
    /// of searches cannot run back-to-back full syncs.
    search_syncs: Mutex<std::collections::HashMap<i64, std::time::Instant>>,
    /// What each JMAP server refused in a search's filter this session,
    /// so later searches do not ask again (#642).
    jmap_search_filters: zmail_jmap::SearchFilterMemory,
    /// When each IMAP account's ManageSieve server is next asked for its
    /// automatic reply, and the endpoint and user name it was asked for
    /// (`auto_reply.rs`).
    sieve_checks: Mutex<HashMap<i64, auto_reply::SieveCheck>>,
    /// Raised after a sleep or network change so watchers reconnect now.
    wake: WakeSignal,
    wake_watchdog_started: AtomicBool,
    /// Whether the snooze timer (`snooze.rs`) is running.
    snooze_timer_started: AtomicBool,
    /// Proton sessions, one per account, once `configure_proton` ran.
    #[cfg(feature = "proton")]
    proton: Mutex<Option<Arc<zmail_proton::ProtonSessions>>>,
    /// How much of the message listing each Proton sync does.
    #[cfg(feature = "proton")]
    proton_paging: Mutex<zmail_proton::SyncPaging>,
    /// Whether this service syncs (ADR 0007). Always for [`SyncService::new`];
    /// for [`SyncService::with_sync_lock`], only while it holds the store's
    /// sync lock. Changes only with `deferred` locked.
    syncs: AtomicBool,
    /// The store's sync lock, while this service holds it.
    sync_lock: Mutex<Option<SyncLock>>,
    /// What the frontend started while another process synced, started
    /// when this service takes the sync lock over.
    deferred: Mutex<Deferred>,
    /// What takes over every outbox pass, for a service built with
    /// [`SyncService::with_outbox_sender`]; `None` sends through the
    /// accounts' servers.
    outbox_sender: Option<Arc<dyn OutboxSender>>,
}

/// Background work a frontend started while another process held the sync
/// lock (see [`SyncService::with_sync_lock`]).
#[derive(Debug, Default, Clone, Copy)]
struct Deferred {
    bootstrap: bool,
    watchers: bool,
    indexing: bool,
}

/// An outbox job a pass in this process is sending: taken off
/// [`SyncServiceInner::outbox_sending`] when dropped, once the attempt is
/// recorded or the pass ends early.
struct SendingJob<'a> {
    inner: &'a SyncServiceInner,
    job_id: i64,
}

impl Drop for SendingJob<'_> {
    fn drop(&mut self) {
        if let Ok(mut sending) = self.inner.outbox_sending.lock() {
            sending.remove(&self.job_id);
        }
        self.inner.outbox_settled.notify_waiters();
    }
}

impl std::fmt::Debug for SyncService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SyncService")
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for SyncServiceInner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SyncServiceInner")
            .finish_non_exhaustive()
    }
}

impl SyncService {
    /// Creates a new sync service on top of the dedicated Tokio runtime.
    ///
    /// It syncs whenever asked, whatever other processes do; the
    /// command-line tools use it. Frontends that sync in the background use
    /// [`SyncService::with_sync_lock`].
    pub fn new(handle: Handle, store: Arc<LocalStore>, secrets: Arc<dyn SecretStore>) -> Self {
        let service = Self::build(handle, store, secrets, true, None);
        service.start_outbox_supervisor();
        service
    }

    /// Creates a sync service that syncs only while this process holds the
    /// store's sync lock ([`SyncLock`], ADR 0007), so a GUI and a terminal
    /// UI open on one store never both sync it.
    ///
    /// With the lock it behaves exactly like [`SyncService::new`]. Without
    /// it ([`SyncService::runs_sync`] is `false`), it leaves syncing to the
    /// process that holds the lock:
    ///
    /// - syncs, mail watchers, background indexing and outbox passes are
    ///   not started; [`bootstrap_existing_accounts`](Self::bootstrap_existing_accounts),
    ///   [`start_mail_watcher`](Self::start_mail_watcher) and
    ///   [`start_background_indexing`](Self::start_background_indexing) are
    ///   remembered instead;
    /// - the frontend's changes still go to the store, where the holder
    ///   picks them up: its outbox poll claims due outbox jobs within
    ///   seconds, and its next sync writes queued changes (pending
    ///   operations) back, as it does for its own;
    /// - fetching a message body on demand and the server search still
    ///   run here, since they only read from the server.
    ///
    /// Every few seconds it tries the lock again, and once the holder has
    /// quit it takes over: it starts the outbox poll and whatever was
    /// remembered. While it syncs, it also starts syncing accounts another
    /// process added.
    pub fn with_sync_lock(
        handle: Handle,
        store: Arc<LocalStore>,
        secrets: Arc<dyn SecretStore>,
    ) -> Result<Self> {
        Self::locking(handle, store, secrets, None)
    }

    /// Like [`SyncService::with_sync_lock`], with every outbox pass handed
    /// to `sender` instead of the accounts' servers (see [`OutboxSender`]):
    /// for a frontend's tests, which must not send. It is in place before
    /// the first pass, so no pass of this service ever sends.
    pub fn with_outbox_sender(
        handle: Handle,
        store: Arc<LocalStore>,
        secrets: Arc<dyn SecretStore>,
        sender: Arc<dyn OutboxSender>,
    ) -> Result<Self> {
        Self::locking(handle, store, secrets, Some(sender))
    }

    fn locking(
        handle: Handle,
        store: Arc<LocalStore>,
        secrets: Arc<dyn SecretStore>,
        outbox_sender: Option<Arc<dyn OutboxSender>>,
    ) -> Result<Self> {
        let lock = store.try_sync_lock()?;
        let service = Self::build(handle, store, secrets, lock.is_some(), outbox_sender);
        if let Some(lock) = lock {
            *service
                .inner
                .sync_lock
                .lock()
                .expect("sync lock mutex should not be poisoned") = Some(lock);
            service.start_outbox_supervisor();
        }
        service.start_sync_lock_supervisor();
        Ok(service)
    }

    /// Creates a sync service for a one-off command (the CLI's `sync`,
    /// `send`, `process-outbox`…) that syncs only if this process gets the
    /// store's sync lock now, and then holds it until the service is
    /// dropped, so a frontend started meanwhile leaves sync to it.
    ///
    /// When another Zmail process holds the lock,
    /// [`runs_sync`](Self::runs_sync) is `false` and the service behaves as
    /// [`SyncService::with_sync_lock`]'s does without it (store writes,
    /// queued sends, the server search and body fetches still work), but it
    /// never takes sync over: a command is over before that would help.
    pub fn for_command(
        handle: Handle,
        store: Arc<LocalStore>,
        secrets: Arc<dyn SecretStore>,
    ) -> Result<Self> {
        let lock = store.try_sync_lock()?;
        let service = Self::build(handle, store, secrets, lock.is_some(), None);
        if let Some(lock) = lock {
            *service
                .inner
                .sync_lock
                .lock()
                .expect("sync lock mutex should not be poisoned") = Some(lock);
            service.start_outbox_supervisor();
        }
        Ok(service)
    }

    fn build(
        handle: Handle,
        store: Arc<LocalStore>,
        secrets: Arc<dyn SecretStore>,
        syncs: bool,
        outbox_sender: Option<Arc<dyn OutboxSender>>,
    ) -> Self {
        Self {
            inner: Arc::new(SyncServiceInner {
                handle,
                store,
                secrets,
                active_accounts: Mutex::new(HashSet::new()),
                resync_requested: Mutex::new(HashSet::new()),
                outbox_supervisor_started: AtomicBool::new(false),
                outbox_sending: Mutex::new(HashMap::new()),
                outbox_settled: tokio::sync::Notify::new(),
                interrupted_send_after: Mutex::new(interrupted::INTERRUPTED_SEND_AFTER),
                interrupted_rechecks: Mutex::new(HashMap::new()),
                watched_accounts: Mutex::new(HashSet::new()),
                watcher_poll_interval: Mutex::new(None),
                notifier: Mutex::new(None),
                indexer_started: AtomicBool::new(false),
                index_wake: tokio::sync::Notify::new(),
                indexing_accounts: Mutex::new(HashSet::new()),
                power_monitor: Mutex::new(Arc::new(power::SystemPowerMonitor)),
                search_syncs: Mutex::new(std::collections::HashMap::new()),
                jmap_search_filters: zmail_jmap::SearchFilterMemory::default(),
                sieve_checks: Mutex::new(HashMap::new()),
                wake: WakeSignal::new(),
                wake_watchdog_started: AtomicBool::new(false),
                snooze_timer_started: AtomicBool::new(false),
                #[cfg(feature = "proton")]
                proton: Mutex::new(None),
                #[cfg(feature = "proton")]
                proton_paging: Mutex::new(zmail_proton::SyncPaging::default()),
                syncs: AtomicBool::new(syncs),
                sync_lock: Mutex::new(None),
                deferred: Mutex::new(Deferred::default()),
                outbox_sender,
            }),
        }
    }

    /// Whether this process syncs: `false` while another Zmail process
    /// holds the store's sync lock (see [`SyncService::with_sync_lock`]),
    /// when frontends say so with [`SYNCS_ELSEWHERE`].
    pub fn runs_sync(&self) -> bool {
        self.inner.syncs.load(Ordering::SeqCst)
    }

    /// Whether this process holds the store's sync lock: not just syncing,
    /// as [`SyncService::new`] does beside the holder, but the only process
    /// that does by rights.
    fn holds_sync_lock(&self) -> bool {
        self.inner
            .sync_lock
            .lock()
            .expect("sync lock mutex should not be poisoned")
            .is_some()
    }

    /// `true` when this service syncs; otherwise records `defer` for the
    /// takeover and returns `false`. Checked under the `deferred` lock, so
    /// a request is either run here or seen by the takeover, never lost.
    fn syncs_or_defer(&self, defer: impl FnOnce(&mut Deferred)) -> bool {
        let mut deferred = self
            .inner
            .deferred
            .lock()
            .expect("deferred work mutex should not be poisoned");
        if self.runs_sync() {
            return true;
        }
        defer(&mut deferred);
        false
    }

    /// For a service built with [`SyncService::with_sync_lock`]: every
    /// [`SYNC_LOCK_INTERVAL`], tries the sync lock while another process
    /// holds it, and while this service syncs, starts syncing accounts that
    /// appeared in the store (added by another process).
    fn start_sync_lock_supervisor(&self) {
        let service = self.clone();
        // The accounts the frontend syncs itself, at startup or after a
        // takeover; the supervisor syncs only the ones added after.
        let account_ids = |service: &Self| {
            service.inner.store.list_sync_targets().ok().map(|targets| {
                targets
                    .iter()
                    .map(|target| target.id)
                    .collect::<HashSet<_>>()
            })
        };
        let mut known = account_ids(self);
        self.inner.handle.spawn(async move {
            loop {
                sleep(SYNC_LOCK_INTERVAL).await;
                if !service.runs_sync() {
                    if let Ok(Some(lock)) = service.inner.store.try_sync_lock() {
                        known = account_ids(&service);
                        service.take_over_sync(lock);
                    }
                    continue;
                }
                let Ok(targets) = service.inner.store.list_sync_targets() else {
                    continue;
                };
                let current = targets
                    .iter()
                    .map(|target| target.id)
                    .collect::<HashSet<_>>();
                if let Some(known) = &known
                    && current.iter().any(|id| !known.contains(id))
                {
                    let added = current.difference(known).copied().collect::<Vec<_>>();
                    let _ = service.sync_accounts(added);
                    let watching = service
                        .inner
                        .watcher_poll_interval
                        .lock()
                        .expect("watcher poll interval mutex should not be poisoned")
                        .is_some();
                    if watching {
                        let _ = service.sync_watchers();
                    }
                }
                known = Some(current);
            }
        });
    }

    /// Starts syncing in this process now that it holds the sync lock: the
    /// outbox poll and whatever the frontend started while it waited.
    fn take_over_sync(&self, lock: SyncLock) {
        *self
            .inner
            .sync_lock
            .lock()
            .expect("sync lock mutex should not be poisoned") = Some(lock);
        let deferred = {
            let mut deferred = self
                .inner
                .deferred
                .lock()
                .expect("deferred work mutex should not be poisoned");
            self.inner.syncs.store(true, Ordering::SeqCst);
            std::mem::take(&mut *deferred)
        };
        self.start_outbox_supervisor();
        if deferred.bootstrap {
            let _ = self.bootstrap_existing_accounts();
        }
        if deferred.watchers {
            let _ = self.sync_watchers();
        }
        if deferred.indexing {
            self.start_background_indexing();
        }
    }

    /// Schedules sync jobs for every configured account and returns the number started.
    pub fn bootstrap_existing_accounts(&self) -> Result<usize> {
        if !self.syncs_or_defer(|deferred| deferred.bootstrap = true) {
            return Ok(0);
        }
        self.sync_accounts(
            self.inner
                .store
                .list_sync_targets()?
                .into_iter()
                .map(|target| target.id),
        )
    }

    /// Starts a sync for every configured account and returns the number started.
    pub fn sync_all(&self) -> Result<usize> {
        self.bootstrap_existing_accounts()
    }

    /// Starts a sync for a single account. Returns `false` if one is
    /// already running, or another process syncs ([`Self::runs_sync`]).
    pub fn sync_account(&self, account_id: i64) -> Result<bool> {
        if !self.runs_sync() || !self.mark_account_active(account_id) {
            return Ok(false);
        }

        let service = self.clone();
        self.inner.handle.spawn(async move {
            let _ = service.run_sync_job(account_id).await;
        });

        Ok(true)
    }

    /// Starts a sync for a change the server reported.
    ///
    /// Unlike [`SyncService::sync_account`], a request that arrives while a
    /// sync is already running is not dropped: the running sync runs once
    /// more when it finishes, so a change reported mid-sync always reaches
    /// the store. Requests during one run coalesce into a single rerun.
    pub fn request_sync(&self, account_id: i64) {
        if !self.runs_sync() {
            return;
        }
        let mut active = self
            .inner
            .active_accounts
            .lock()
            .expect("active account tracking mutex should not be poisoned");
        if active.insert(account_id) {
            drop(active);
            let service = self.clone();
            self.inner.handle.spawn(async move {
                let _ = service.run_sync_job(account_id).await;
            });
        } else {
            self.inner
                .resync_requested
                .lock()
                .expect("resync request mutex should not be poisoned")
                .insert(account_id);
        }
    }

    /// Runs a sync for a single account and blocks the caller until completion.
    pub fn sync_account_and_wait(&self, account_id: i64) -> Result<()> {
        if !self.runs_sync() {
            bail!("{SYNCS_ELSEWHERE}");
        }
        if !self.mark_account_active(account_id) {
            bail!("a sync is already running for account {account_id}");
        }

        let service = self.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        self.inner.handle.spawn(async move {
            let result = service.run_sync_job(account_id).await;
            let _ = tx.send(result.map_err(|error| error.to_string()));
        });

        rx.recv()
            .context("the sync worker exited before returning a result")?
            .map_err(anyhow::Error::msg)
    }

    /// Resolves the secret a protocol adapter should use to connect.
    ///
    /// Password accounts return the stored password. OAuth2 accounts return
    /// the current access token, refreshing it first when the recorded
    /// expiry has passed, so sessions survive access-token expiry without
    /// user interaction. Access tokens stored in the legacy single-secret
    /// slot by the token-paste flow are honored as a fallback.
    ///
    /// The secret comes in a buffer that wipes it when dropped (#474);
    /// adapters borrow it as `&str`. Copies the protocol libraries make
    /// are noted where each adapter hands it over (ADR 0005 §3).
    pub async fn connect_secret(&self, target: &SyncTarget) -> Result<Zeroizing<String>> {
        if target.auth == AuthKind::ProtonSession {
            bail!("Proton accounts connect with a session, not a stored secret");
        }
        if target.auth != AuthKind::OAuth2 {
            return self
                .inner
                .secrets
                .get_account_secret(target.id)
                .with_context(|| {
                    format!(
                        "missing or inaccessible credentials for account {}",
                        target.id
                    )
                });
        }

        let refresh_token = self
            .inner
            .secrets
            .get_account_secret_from_slot(target.id, SecretSlot::RefreshToken)
            .ok()
            .filter(|token| !token.is_empty());
        if let Some(refresh_token) = refresh_token {
            // The recorded expiry is the provider's true expiry; the margin
            // keeps refreshes ahead of it so a connection attempt never
            // races a token boundary.
            let expired = target
                .oauth2
                .as_ref()
                .and_then(|config| config.access_token_expires_at)
                .is_some_and(|expires_at| expires_at - OAUTH2_REFRESH_MARGIN_SECS <= unix_now());
            if expired {
                self.refresh_oauth2_token(target, &refresh_token)
                    .await
                    .with_context(|| {
                        format!(
                            "failed to refresh the OAuth2 access token for account {}",
                            target.id
                        )
                    })?;
            }
        }

        self.inner
            .secrets
            .get_account_secret_from_slot(target.id, SecretSlot::AccessToken)
            .or_else(|_| self.inner.secrets.get_account_secret(target.id))
            .with_context(|| format!("missing OAuth2 access token for account {}", target.id))
    }

    /// Exchanges the refresh token for a new access token and persists the
    /// resulting grant (access token, rotated refresh token, expiry).
    async fn refresh_oauth2_token(&self, target: &SyncTarget, refresh_token: &str) -> Result<()> {
        let config = target.oauth2.as_ref().with_context(|| {
            format!(
                "account {} has no stored OAuth2 client configuration",
                target.id
            )
        })?;
        let client_secret = self
            .inner
            .secrets
            .get_account_secret_from_slot(target.id, SecretSlot::ClientSecret)
            .ok()
            .filter(|secret| !secret.is_empty());

        // The provider's token endpoint is reached with a blocking client on
        // a dedicated thread; the blocking HTTP runtime must not run inside
        // the sync runtime's async workers.
        let endpoint = config.token_endpoint.clone();
        let client_id = config.client_id.clone();
        let token = Zeroizing::new(refresh_token.to_owned());
        let (tx, rx) = oneshot::channel();
        thread::Builder::new()
            .name("zmail-oauth2-refresh".to_owned())
            .spawn(move || {
                let _ = tx.send(zmail_auth::refresh_access_token(
                    &endpoint,
                    &client_id,
                    client_secret.as_ref().map(|secret| secret.as_str()),
                    &token,
                ));
            })
            .context("failed to spawn the OAuth2 refresh thread")?;
        let tokens = rx
            .await
            .context("the OAuth2 refresh thread exited before returning")?
            .map_err(refused_grant)?;

        // `zmail-auth` hands the new grant over in wiping buffers (#649).
        // The token endpoint's response body, read by `reqwest` and
        // decoded by `serde_json`, is freed without wiping.
        self.inner.secrets.set_account_secret_in_slot(
            target.id,
            SecretSlot::AccessToken,
            &tokens.access_token,
        )?;
        if let Some(refresh_token) = tokens
            .refresh_token
            .as_ref()
            .filter(|token| !token.is_empty())
        {
            self.inner.secrets.set_account_secret_in_slot(
                target.id,
                SecretSlot::RefreshToken,
                refresh_token,
            )?;
        }
        let expires_at = tokens
            .expires_in
            .map(|lifetime| unix_now() + lifetime as i64);
        self.inner
            .store
            .set_account_oauth2_expiry(target.id, expires_at)?;
        Ok(())
    }

    /// Fetches and stores the bodies of a thread's not-yet-hydrated messages,
    /// and the reply headers of messages stored before Zmail kept them
    /// (on JMAP, which syncs bodies with the message, the bodies the disk
    /// budget evicted and those headers).
    pub fn hydrate_thread_body(&self, account_id: i64, thread_id: i64) -> Result<bool> {
        let service = self.clone();
        self.inner.handle.spawn(async move {
            if let Err(error) = service.hydrate_thread_body_job(account_id, thread_id).await {
                // Offline opens keep the stored preview; hydration failures are
                // not surfaced as errors.
                let _ = error;
            }
        });
        Ok(true)
    }

    /// Fetches and stores the bodies of a thread's not-yet-hydrated messages,
    /// blocking until the fetch completes. Returns the number hydrated.
    ///
    /// The protocol work runs on the background runtime so its Tokio timers
    /// stay valid; awaiting this from a non-Tokio executor (such as the GUI
    /// executor) only waits for the spawned job and never polls it in place.
    pub async fn hydrate_thread_body_and_wait(
        &self,
        account_id: i64,
        thread_id: i64,
    ) -> Result<usize> {
        self.download_thread_bodies_and_wait(account_id, thread_id)
            .await
            .map(|download| download.hydrated)
    }

    /// [`Self::hydrate_thread_body_and_wait`], saying too whether messages
    /// are still to download: a Proton download stops at its batch budget
    /// (#462), and the reader then says there is more (#641).
    pub async fn download_thread_bodies_and_wait(
        &self,
        account_id: i64,
        thread_id: i64,
    ) -> Result<BodyDownload> {
        let service = self.clone();
        self.inner
            .handle
            .spawn(async move { service.hydrate_thread_body_job(account_id, thread_id).await })
            .await
            .context("the hydration worker exited before returning a result")?
    }

    /// Fetches and stores the bodies of a thread's not-yet-hydrated messages.
    ///
    /// Must be polled from the background Tokio runtime; use
    /// [`SyncService::hydrate_thread_body`] or
    /// [`SyncService::hydrate_thread_body_and_wait`] from other executors.
    async fn hydrate_thread_body_job(
        &self,
        account_id: i64,
        thread_id: i64,
    ) -> Result<BodyDownload> {
        let Some(target) = self.inner.store.sync_target(account_id)? else {
            bail!("account {account_id} no longer exists");
        };
        let Some(missing) = self.inner.store.messages_missing_bodies(thread_id)? else {
            bail!("thread {thread_id} does not exist");
        };
        if missing.is_empty() {
            return Ok(BodyDownload::default());
        }
        if target.protocol == ProtocolKind::Jmap {
            // JMAP delivers bodies with the sync snapshot: what is missing
            // is a body the disk budget evicted or the server left out, and
            // the reply headers of mail stored before Zmail kept them.
            return self
                .hydrate_jmap_messages(&target, thread_id, &missing)
                .await
                .map(BodyDownload::complete);
        }

        let thread = self
            .inner
            .store
            .thread_view(thread_id)?
            .with_context(|| format!("thread {thread_id} does not exist"))?;
        let (by_uid, more_to_download): (
            std::collections::HashMap<String, zmail_core::HydratedBody>,
            bool,
        ) = match self.connect(&target).await? {
            Credentials::Secret(secret) => {
                let uids = missing
                    .iter()
                    .filter_map(|(_, remote_id)| remote_id.parse::<u32>().ok())
                    .collect::<Vec<_>>();
                let bodies =
                    zmail_imap::fetch_message_bodies(&target, &secret, &thread.mailbox_name, &uids)
                        .await?
                        .into_iter()
                        .map(|(uid, body)| (uid.to_string(), body))
                        .collect();
                (bodies, false)
            }
            #[cfg(feature = "proton")]
            Credentials::Proton(session) => {
                let ids = missing
                    .iter()
                    .map(|(_, remote_id)| remote_id.clone())
                    .collect::<Vec<_>>();
                let fetched = zmail_proton::fetch_message_bodies(
                    &target,
                    &session,
                    &thread.mailbox_name,
                    &ids,
                )
                .await?;
                (
                    fetched.bodies.into_iter().collect(),
                    fetched.more_to_download,
                )
            }
        };

        let mut hydrated = 0;
        for (message_id, remote_id) in &missing {
            let Some(body) = by_uid.get(remote_id) else {
                continue;
            };
            self.inner.store.hydrate_message_body(*message_id, body)?;
            hydrated += 1;
        }
        Ok(BodyDownload {
            hydrated,
            more_to_download,
        })
    }

    /// Fetches and stores what a JMAP thread's `missing` messages
    /// (`(row id, email id)` pairs) lack: the body of each message without
    /// one, which opening it downloads at once rather than leaving to the
    /// background indexer (#641), and the reply headers of the rest.
    /// Returns the number stored.
    async fn hydrate_jmap_messages(
        &self,
        target: &SyncTarget,
        thread_id: i64,
        missing: &[(i64, String)],
    ) -> Result<usize> {
        let without_bodies: std::collections::HashSet<i64> = self
            .inner
            .store
            .messages_without_bodies(thread_id)?
            .into_iter()
            .collect();
        let (bodies, headers): (Vec<_>, Vec<_>) =
            missing
                .iter()
                .cloned()
                .partition(|(message_id, remote_id)| {
                    without_bodies.contains(message_id) && !remote_id.is_empty()
                });
        let mut stored = 0;
        if !bodies.is_empty() {
            let secret = self.connect_secret(target).await?;
            let mut ids: Vec<String> = Vec::with_capacity(bodies.len());
            for (_, remote_id) in &bodies {
                if !ids.contains(remote_id) {
                    ids.push(remote_id.clone());
                }
            }
            let fetched: std::collections::HashMap<String, zmail_core::HydratedBody> =
                zmail_jmap::fetch_message_bodies(target, &secret, &ids)
                    .await?
                    .into_iter()
                    .collect();
            for (message_id, remote_id) in &bodies {
                if let Some(body) = fetched.get(remote_id) {
                    self.inner.store.hydrate_message_body(*message_id, body)?;
                    stored += 1;
                }
            }
        }
        if !headers.is_empty() {
            stored += self.fetch_jmap_headers(target, &headers).await?;
        }
        Ok(stored)
    }

    /// Fetches and stores the reply headers of a JMAP account's messages
    /// (`(row id, email id)` pairs). Returns the number stored.
    async fn fetch_jmap_headers(
        &self,
        target: &SyncTarget,
        messages: &[(i64, String)],
    ) -> Result<usize> {
        let secret = self.connect_secret(target).await?;
        let ids = messages
            .iter()
            .map(|(_, remote_id)| remote_id.clone())
            .collect::<Vec<_>>();
        let headers: std::collections::HashMap<String, zmail_core::MessageHeaders> =
            zmail_jmap::fetch_message_headers(target, &secret, &ids)
                .await?
                .into_iter()
                .collect();
        let mut stored = 0;
        for (message_id, remote_id) in messages {
            if let Some(headers) = headers.get(remote_id)
                && self.inner.store.set_message_headers(*message_id, headers)?
            {
                stored += 1;
            }
        }
        Ok(stored)
    }

    /// Installs the new-mail notifier the sync reports arrivals through.
    ///
    /// Without one, syncs run silently, which keeps CLI runs headless.
    pub fn set_notifier(&self, notifier: Arc<dyn Notifier>) {
        *self
            .inner
            .notifier
            .lock()
            .expect("notifier mutex should not be poisoned") = Some(notifier);
    }

    /// Runs a sync for every configured account and blocks until all of them finish.
    pub fn sync_all_and_wait(&self) -> Result<()> {
        for account in self.inner.store.list_sync_targets()? {
            self.sync_account_and_wait(account.id)?;
        }
        Ok(())
    }

    /// Starts background mail watchers for every configured account and
    /// returns the number started.
    ///
    /// IMAP accounts hold one NOTIFY connection where the server offers it,
    /// otherwise IDLE connections for Inbox, Sent and Drafts plus a
    /// `STATUS` poller for every other mailbox, within
    /// [`zmail_imap::MAX_WATCH_CONNECTIONS`]. JMAP accounts hold one push
    /// connection (event source, or WebSocket when only that opens). Both
    /// trigger a sync as soon as the server reports a change and fall back
    /// to the poll interval when the server lacks the capability.
    pub fn start_mail_watcher(&self) -> Result<usize> {
        self.start_mail_watcher_with_interval(MAIL_WATCHER_POLL_INTERVAL)
    }

    /// Starts the background mail watcher with an explicit poll interval.
    ///
    /// Idempotent: accounts that already have a running watcher keep
    /// theirs, and accounts added since the last call start one.
    pub fn start_mail_watcher_with_interval(&self, poll_interval: Duration) -> Result<usize> {
        {
            let mut interval = self
                .inner
                .watcher_poll_interval
                .lock()
                .expect("watcher poll interval mutex should not be poisoned");
            if interval.is_none() {
                *interval = Some(poll_interval);
            }
        }
        self.sync_watchers()
    }

    /// Ensures every configured account has a running mail watcher.
    ///
    /// Accounts that already have a watcher are skipped; accounts added
    /// after startup start watching immediately. Returns the number of
    /// newly started watchers.
    pub fn sync_watchers(&self) -> Result<usize> {
        if !self.syncs_or_defer(|deferred| deferred.watchers = true) {
            return Ok(0);
        }
        let poll_interval = {
            let mut interval = self
                .inner
                .watcher_poll_interval
                .lock()
                .expect("watcher poll interval mutex should not be poisoned");
            if interval.is_none() {
                *interval = Some(MAIL_WATCHER_POLL_INTERVAL);
            }
            interval.expect("the watcher poll interval is always set")
        };
        self.start_wake_watchdog();

        let mut started = 0;
        for target in self.inner.store.list_sync_targets()? {
            if !self.mark_watched(target.id) {
                continue;
            }
            // Only spawn watchers for accounts with resolvable credentials;
            // a later `sync_watchers` call retries accounts whose secrets
            // appear afterwards.
            let has_secret = match target.protocol {
                ProtocolKind::Proton => self.has_proton_session(target.id),
                ProtocolKind::Imap | ProtocolKind::Jmap => {
                    self.inner.secrets.get_account_secret(target.id).is_ok()
                        || self
                            .inner
                            .secrets
                            .get_account_secret_from_slot(target.id, SecretSlot::AccessToken)
                            .is_ok()
                }
            };
            if !has_secret {
                self.unwatch_account(target.id);
                continue;
            }
            let service = self.clone();
            self.inner.handle.spawn(async move {
                service.run_mail_watcher(target, poll_interval).await;
            });
            started += 1;
        }
        Ok(started)
    }

    /// Registers an account as watched, returning `true` when it is new.
    fn mark_watched(&self, account_id: i64) -> bool {
        let mut watched = self
            .inner
            .watched_accounts
            .lock()
            .expect("watched account mutex should not be poisoned");
        watched.insert(account_id)
    }

    /// Removes an account from the watcher registry so a later
    /// `sync_watchers` call can watch it again.
    fn unwatch_account(&self, account_id: i64) {
        let mut watched = self
            .inner
            .watched_accounts
            .lock()
            .expect("watched account mutex should not be poisoned");
        watched.remove(&account_id);
    }

    /// Waits for server-side changes for one account and syncs until the
    /// account disappears.
    ///
    /// Credentials are re-resolved on every reconnect so OAuth2 accounts
    /// pick up refreshed access tokens without restarting the watcher.
    async fn run_mail_watcher(&self, mut target: SyncTarget, poll_interval: Duration) {
        let mut backoff = Backoff::reconnect();
        let mut notify_allowed = true;
        let mut wake = self.inner.wake.subscribe();
        loop {
            // Stop watching accounts that no longer exist so the watcher
            // registry slot is free if the id is ever reused.
            if !self.account_exists(target.id) {
                self.unwatch_account(target.id);
                self.forget_proton_session(target.id).await;
                return;
            }
            // Each connection reads the account's server again, so one
            // whose server settings changed (#469) connects to the new
            // server once woken, never to the old one.
            if let Ok(Some(current)) = self.inner.store.sync_target(target.id) {
                target = current;
            }

            if target.protocol == ProtocolKind::Proton {
                self.watch_proton(&target, poll_interval, &mut backoff, &mut wake)
                    .await;
                continue;
            }

            let Ok(secret) = self.connect_secret(&target).await else {
                // A transient refresh failure (for example an offline token
                // endpoint) backs off and retries like a dropped connection;
                // permanent account deletion is caught by the check above.
                if unless_woken(&mut wake, sleep(backoff.next_delay()))
                    .await
                    .is_none()
                {
                    backoff.reset();
                }
                continue;
            };

            match target.protocol {
                ProtocolKind::Imap => {
                    self.watch_imap(
                        &target,
                        &secret,
                        poll_interval,
                        &mut backoff,
                        &mut notify_allowed,
                        &mut wake,
                    )
                    .await;
                }
                ProtocolKind::Jmap => {
                    self.watch_jmap_push(&target, &secret, poll_interval, &mut backoff, &mut wake)
                        .await;
                }
                ProtocolKind::Proton => unreachable!("Proton accounts are watched above"),
            }
        }
    }

    /// Holds one JMAP push connection until it ends, syncing on connect
    /// and on every reported mail change, then waits before the caller
    /// reconnects.
    ///
    /// Servers without a usable push transport are polled at
    /// `poll_interval` instead. A wake signal drops the connection (or cuts
    /// the wait short) so the caller reconnects at once.
    async fn watch_jmap_push(
        &self,
        target: &SyncTarget,
        secret: &str,
        poll_interval: Duration,
        backoff: &mut Backoff,
        wake: &mut tokio::sync::watch::Receiver<u64>,
    ) {
        let account_id = target.id;
        let mut connected_at = None;
        let result = unless_woken(
            wake,
            zmail_jmap::watch_mail_changes(
                target,
                secret,
                zmail_jmap::PushPreference::Auto,
                |event| {
                    // Every connect resyncs: changes made while no stream
                    // was open are not replayed by the server.
                    if let zmail_jmap::PushEvent::Connected(_) = event {
                        connected_at = Some(Instant::now());
                    }
                    self.request_sync(account_id);
                },
            ),
        )
        .await;
        let wait = match result {
            None => {
                backoff.reset();
                return;
            }
            Some(Ok(zmail_jmap::PushEnd::Unsupported)) => {
                backoff.reset();
                poll_interval
            }
            Some(Ok(zmail_jmap::PushEnd::Closed(_)) | Err(_)) => {
                backoff.after_disconnect(connected_at.map(|at: Instant| at.elapsed()))
            }
        };
        if unless_woken(wake, sleep(wait)).await.is_none() {
            backoff.reset();
        }
        if matches!(result, Some(Ok(zmail_jmap::PushEnd::Unsupported))) {
            self.request_sync(account_id);
        }
    }

    /// Starts processing due outbox jobs in the background. While another
    /// process syncs ([`Self::runs_sync`]), its outbox poll sends them.
    pub fn process_outbox(&self, account_id: Option<i64>) -> Result<()> {
        if !self.runs_sync() {
            return Ok(());
        }
        let service = self.clone();
        self.inner.handle.spawn(async move {
            let _ = service.process_due_outbox_jobs(account_id).await;
        });
        Ok(())
    }

    /// Processes due outbox jobs and blocks until every one has been tried:
    /// the ones this pass claims, and the ones another pass in this process
    /// (the outbox poll, a finished sync's, [`Self::queue_draft_and_send`]'s)
    /// claimed first and is still sending. Returns how many were tried.
    ///
    /// The process that holds the sync lock first settles the sends that
    /// were interrupted (see [`interrupted`]), as its outbox poll does, and
    /// counts the ones it settled.
    ///
    /// Gives up with an error after [`OUTBOX_WAIT_LIMIT`]. A job another
    /// process is sending (only with [`SyncService::new`], which syncs
    /// whatever holds the sync lock) is not waited for.
    pub fn process_outbox_and_wait(&self, account_id: Option<i64>) -> Result<usize> {
        if !self.runs_sync() {
            bail!("{SYNCS_ELSEWHERE}");
        }
        let service = self.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        self.inner.handle.spawn(async move {
            let result = async {
                let recovered = service.recover_interrupted_sends(account_id).await?;
                let processed = service.process_due_outbox_jobs(account_id).await?;
                let waited = tokio::time::timeout(
                    OUTBOX_WAIT_LIMIT,
                    service.wait_for_outbox_sends(account_id),
                )
                .await
                .map_err(|_| {
                    anyhow!(
                        "outbox messages were still sending after {} seconds",
                        OUTBOX_WAIT_LIMIT.as_secs()
                    )
                })?;
                anyhow::Ok(recovered + processed + waited)
            }
            .await;
            let _ = tx.send(result.map_err(|error| error.to_string()));
        });

        rx.recv()
            .context("the outbox worker exited before returning a result")?
            .map_err(anyhow::Error::msg)
    }

    /// Requeues the account's messages whose sending was refused for its
    /// sign-in ([`ReauthRequired`]) and sends them, once the user has
    /// signed in again. Returns how many were requeued.
    pub fn retry_refused_sends(&self, account_id: i64) -> Result<usize> {
        let refused = self
            .inner
            .store
            .list_outbox_jobs(Some(account_id))?
            .into_iter()
            .filter(|job| {
                job.state == OutboxJobState::Failed
                    && job
                        .last_error_message
                        .as_deref()
                        .and_then(ReauthReason::of_message)
                        .is_some()
            })
            .map(|job| job.id)
            .collect::<Vec<_>>();
        for job_id in &refused {
            self.inner.store.retry_outbox_job(*job_id)?;
        }
        if !refused.is_empty() {
            self.process_outbox(Some(account_id))?;
        }
        Ok(refused.len())
    }

    /// Trusts the new key of the recipient whose key change stopped an
    /// outbox message ([`PinnedKeyChanged`]), and sends the message again.
    ///
    /// The trust is read from the job's own failure: exactly that
    /// recipient and the served key the send would use, on the job's
    /// account. `fingerprint` is the key the user was shown; if the failure
    /// names another one by now, nothing is trusted.
    pub fn trust_new_key_and_retry(&self, job_id: i64, fingerprint: &str) -> Result<()> {
        let job = self
            .inner
            .store
            .list_outbox_jobs(None)?
            .into_iter()
            .find(|job| job.id == job_id)
            .with_context(|| format!("outbox job {job_id} does not exist"))?;
        let change = job
            .last_error_message
            .as_deref()
            .filter(|_| job.state == OutboxJobState::Failed)
            .and_then(PinnedKeyChanged::of_message)
            .with_context(|| format!("outbox job {job_id} is not waiting for a key decision"))?;
        let Some(new_key) = change
            .new_fingerprint()
            .filter(|new_key| new_key.eq_ignore_ascii_case(fingerprint))
        else {
            bail!("the key for {} changed again", change.recipient);
        };
        self.inner
            .store
            .trust_recipient_key(job.account_id, &change.recipient, new_key)?;
        self.inner.store.retry_outbox_job(job_id)?;
        self.process_outbox(Some(job.account_id))
    }

    /// Forgets every key Zmail saved for the recipient whose keys stopped
    /// an outbox message ([`PinnedKeyChanged`] or
    /// [`EncryptionKeyMissing`]): the pins remembered from their contact
    /// card and the new keys the user trusted, on the job's account. Then
    /// sends the message again, as if Zmail had never seen the card.
    ///
    /// `recipient` is the address the user was shown; if the job's
    /// failure names another, nothing is forgotten.
    pub fn forget_saved_keys_and_retry(&self, job_id: i64, recipient: &str) -> Result<()> {
        let job = self
            .inner
            .store
            .list_outbox_jobs(None)?
            .into_iter()
            .find(|job| job.id == job_id)
            .with_context(|| format!("outbox job {job_id} does not exist"))?;
        let named = job
            .last_error_message
            .as_deref()
            .filter(|_| job.state == OutboxJobState::Failed)
            .and_then(|message| {
                PinnedKeyChanged::of_message(message)
                    .map(|change| change.recipient)
                    .or_else(|| {
                        EncryptionKeyMissing::of_message(message).map(|missing| missing.recipient)
                    })
            })
            .with_context(|| format!("outbox job {job_id} did not stop over a recipient's keys"))?;
        if !named.trim().eq_ignore_ascii_case(recipient.trim()) {
            bail!("outbox job {job_id} stopped over the keys of {named}, not {recipient}");
        }
        self.inner
            .store
            .forget_recipient_keys(job.account_id, &named)?;
        self.inner.store.retry_outbox_job(job_id)?;
        self.process_outbox(Some(job.account_id))
    }

    /// Queues a draft and immediately schedules outbox processing for its account.
    pub fn queue_draft_and_send(&self, draft_id: i64) -> Result<i64> {
        self.queue_draft_and_send_after(draft_id, Duration::ZERO)
    }

    /// Queues a draft to send once `delay` (the undo-send window) has
    /// passed, and returns its outbox job id.
    ///
    /// The store will not hand the job out before then, whoever asks: this
    /// call's own pass, a sync, the outbox poll, a restart or a wake from
    /// sleep. Until a pass claims it,
    /// [`LocalStore::cancel_queued_outbox_job`] can take it back. A pass is
    /// scheduled for just after the window ends, so the message goes out
    /// then rather than at the next poll.
    pub fn queue_draft_and_send_after(&self, draft_id: i64, delay: Duration) -> Result<i64> {
        let draft = self
            .inner
            .store
            .draft_detail(draft_id)?
            .with_context(|| format!("draft {draft_id} does not exist"))?;
        let job_id = self.inner.store.queue_draft_after(draft_id, delay)?;
        self.process_outbox_after(Some(draft.account_id), delay)?;
        Ok(job_id)
    }

    /// Send Later: queues a draft to send at `at` and returns its outbox
    /// job id. It waits in this device's outbox, and whichever Zmail holds
    /// the sync lock sends it at the first outbox pass after `at` (its
    /// poll runs every few seconds), or when it next starts if none was
    /// running then. Until then [`LocalStore::cancel_queued_outbox_job`]
    /// takes it back, and nothing sends it early: it never takes Send's
    /// immediate pass.
    pub fn schedule_draft(&self, draft_id: i64, at: zmail_core::time::Stamp) -> Result<i64> {
        self.inner.store.schedule_draft(draft_id, at)
    }

    /// Sends a scheduled message now instead of at its time, once `delay`
    /// (the undo-send window) has passed, as Send does. Returns `false`
    /// when it is no longer waiting (it has started sending, or gone).
    pub fn send_scheduled_now(&self, job_id: i64, delay: Duration) -> Result<bool> {
        let account_id = self
            .inner
            .store
            .list_unsent_outbox_jobs(None)?
            .into_iter()
            .find(|job| job.id == job_id)
            .map(|job| job.account_id);
        if !self.inner.store.send_scheduled_now(job_id, delay)? {
            return Ok(false);
        }
        self.process_outbox_after(account_id, delay)?;
        Ok(true)
    }

    /// Runs an outbox pass for `account_id` once `delay` has passed, when
    /// this process syncs; otherwise the syncing process's outbox poll
    /// sends what is due.
    fn process_outbox_after(&self, account_id: Option<i64>, delay: Duration) -> Result<()> {
        if !self.runs_sync() {
            // The syncing process's outbox poll sends it once it is due.
        } else if delay.is_zero() {
            self.process_outbox(account_id)?;
        } else {
            let service = self.clone();
            self.inner.handle.spawn(async move {
                // The store rounds the due time up to the next second.
                sleep(delay + Duration::from_secs(1)).await;
                let _ = service.process_due_outbox_jobs(account_id).await;
            });
        }
        Ok(())
    }

    fn sync_accounts<I>(&self, account_ids: I) -> Result<usize>
    where
        I: IntoIterator<Item = i64>,
    {
        let mut started = 0;
        for account_id in account_ids {
            if self.sync_account(account_id)? {
                started += 1;
            }
        }
        Ok(started)
    }

    fn start_outbox_supervisor(&self) {
        if self
            .inner
            .outbox_supervisor_started
            .swap(true, Ordering::SeqCst)
        {
            return;
        }

        // Snoozed conversations wake where the outbox is sent: in the
        // process that syncs.
        self.start_snooze_timer();
        let service = self.clone();
        self.inner.handle.spawn(async move {
            loop {
                // Before the first pass, so a send interrupted before this
                // process took the sync lock is settled at once.
                let _ = service.recover_interrupted_sends(None).await;
                let _ = service.process_due_outbox_jobs(None).await;
                sleep(OUTBOX_POLL_INTERVAL).await;
            }
        });
    }

    fn mark_account_active(&self, account_id: i64) -> bool {
        let mut active = self
            .inner
            .active_accounts
            .lock()
            .expect("active account tracking mutex should not be poisoned");
        active.insert(account_id)
    }

    async fn run_sync_job(self, account_id: i64) -> Result<()> {
        loop {
            let result = self.run_sync_with_retries(account_id).await;
            // The rerun check and the release happen under the active lock,
            // which `request_sync` also holds, so a request is either seen
            // here or starts its own sync; it is never lost in between.
            let mut active = self
                .inner
                .active_accounts
                .lock()
                .expect("active account tracking mutex should not be poisoned");
            let rerun = self
                .inner
                .resync_requested
                .lock()
                .expect("resync request mutex should not be poisoned")
                .remove(&account_id);
            if !rerun {
                active.remove(&account_id);
                return result;
            }
        }
    }

    async fn run_sync_with_retries(&self, account_id: i64) -> Result<()> {
        const MAX_ATTEMPTS: usize = 2;

        for attempt in 1..=MAX_ATTEMPTS {
            match self.run_single_sync(account_id).await {
                Ok(()) => return Ok(()),
                // Signing in again is the only fix, so a second attempt
                // would fail the same way.
                Err(error) if attempt < MAX_ATTEMPTS && reauth_required(&error).is_none() => {
                    let delay = Duration::from_secs((attempt * 2) as u64);
                    self.inner.store.record_sync_backoff(
                        account_id,
                        format!("Sync failed, retrying in {}s", delay.as_secs()),
                        error.to_string(),
                    )?;
                    sleep(delay).await;
                }
                Err(error) => {
                    self.inner.store.record_sync_failure(
                        account_id,
                        "Sync failed after retry",
                        failure_message(&error),
                    )?;
                    return Err(error);
                }
            }
        }

        unreachable!("retry loop should always return");
    }

    async fn run_single_sync(&self, account_id: i64) -> Result<()> {
        self.inner.store.begin_sync_attempt(
            account_id,
            SyncPhase::Connecting,
            "Establishing protocol session",
        )?;

        let Some(target) = self.inner.store.sync_target(account_id)? else {
            bail!("account {account_id} no longer exists");
        };
        // `connect` names the problem itself: missing credentials, or a
        // Proton session that has ended and needs signing in again.
        let credentials = self.connect(&target).await?;
        // Full-snapshot adapters diff against the mirror as it was before
        // the write-back below. Proton reads the mirror only when its
        // events need it (see `proton.rs`).
        let existing_mailboxes = match &credentials {
            Credentials::Secret(_) => self.local_mirror(account_id)?,
            #[cfg(feature = "proton")]
            Credentials::Proton(_) => Vec::new(),
        };

        // Snoozed conversations that are due come back first, so their
        // return is written back with the rest (`snooze.rs`).
        self.wake_due_snoozes(Some(account_id))?;

        // Locally applied mailbox operations are written back before the
        // snapshot is fetched, so the fetched state includes them. Failed
        // operations stay queued and are retried by the next sync.
        let pending_ops = self
            .inner
            .store
            .list_pending_ops(account_id)
            .with_context(|| {
                format!("failed to load pending operations for account {account_id}")
            })?;
        if !pending_ops.is_empty() {
            self.inner.store.begin_sync_attempt(
                account_id,
                SyncPhase::Connecting,
                format!(
                    "Writing back {} pending mailbox operations",
                    pending_ops.len()
                ),
            )?;
            let report = match &credentials {
                Credentials::Secret(secret) => match target.protocol {
                    ProtocolKind::Imap => {
                        zmail_imap::apply_pending_ops(&target, secret, &pending_ops).await?
                    }
                    ProtocolKind::Jmap => {
                        zmail_jmap::apply_pending_ops(&target, secret, &pending_ops).await?
                    }
                    ProtocolKind::Proton => bail!("Proton accounts need a Proton session"),
                },
                #[cfg(feature = "proton")]
                Credentials::Proton(session) => {
                    zmail_proton::apply_pending_ops(&target, session, &pending_ops).await?
                }
            };
            for op_id in &report.applied {
                self.inner
                    .store
                    .complete_pending_op(*op_id)
                    .with_context(|| format!("failed to complete pending operation {op_id}"))?;
            }
            for (op_id, error) in &report.failed {
                // After the retry budget the operation moves to the dead
                // letter: no more drain attempts, and the snapshot merge
                // becomes server-authoritative for it again.
                let attempts = pending_ops
                    .iter()
                    .find(|op| op.id == *op_id)
                    .map(|op| op.attempts)
                    .unwrap_or(0);
                let result = if attempts.saturating_add(1) >= MAX_PENDING_OP_ATTEMPTS {
                    self.inner
                        .store
                        .mark_pending_op_dead(*op_id, error)
                        .with_context(|| format!("failed to dead-letter operation {op_id}"))
                } else {
                    self.inner
                        .store
                        .record_pending_op_failure(*op_id, error)
                        .with_context(|| {
                            format!("failed to record pending operation {op_id} failure")
                        })
                };
                result?;
            }
        }

        self.inner.store.begin_sync_attempt(
            account_id,
            SyncPhase::Discovering,
            format!(
                "Discovering {} capabilities, identities, and mailbox changes",
                target.protocol
            ),
        )?;

        let (detail, checkpoint) = match &credentials {
            Credentials::Secret(secret) => {
                let mut existing_mailboxes = existing_mailboxes;
                let snapshot = match target.protocol {
                    ProtocolKind::Imap => {
                        zmail_imap::discover_and_sync(&target, secret, &existing_mailboxes).await?
                    }
                    ProtocolKind::Jmap => {
                        let sync =
                            zmail_jmap::discover_and_sync(&target, secret, &existing_mailboxes)
                                .await?;
                        let mut snapshot = sync.snapshot;
                        // The server's identities go in first, so mail
                        // from an identity new to Zmail is filed under it.
                        if let Some(identities) = &sync.identities {
                            let report = self
                                .inner
                                .store
                                .merge_server_identities(account_id, identities)?;
                            if let Some(note) = identities::sync_note(&report) {
                                snapshot.detail = format!("{} \u{2022} {note}", snapshot.detail);
                            }
                        }
                        // The automatic reply as the server holds it, or
                        // none when it offers none; one that couldn't be
                        // read leaves the stored one.
                        match &sync.auto_reply {
                            Some(zmail_jmap::ServerAutoReply::Read(reply)) => {
                                self.inner
                                    .store
                                    .record_auto_reply(account_id, Some(reply))?;
                            }
                            Some(zmail_jmap::ServerAutoReply::NotOffered) => {
                                self.inner.store.record_auto_reply(account_id, None)?;
                            }
                            None => {}
                        }
                        // Mailboxes whose paths changed are renamed in
                        // place first, so they keep their rows and queued
                        // changes when the snapshot is written (#512).
                        if !sync.renamed.is_empty() {
                            self.inner.store.apply_mail_delta(
                                account_id,
                                &zmail_core::MailDelta {
                                    renamed: sync.renamed.clone(),
                                    ..zmail_core::MailDelta::default()
                                },
                            )?;
                            rename_mirror(&mut existing_mailboxes, &sync.renamed);
                        }
                        snapshot
                    }
                    ProtocolKind::Proton => bail!("Proton accounts need a Proton session"),
                };
                self.write_snapshot(&target, &existing_mailboxes, &snapshot)?;
                (snapshot.detail, snapshot.checkpoint)
            }
            // Proton writes its newest mail, then the next stretch of older
            // mail, each as it arrives (see `proton.rs`).
            #[cfg(feature = "proton")]
            Credentials::Proton(session) => self.sync_proton_mail(&target, session).await?,
        };
        self.inner
            .store
            .record_sync_success(account_id, &detail, &checkpoint)?;
        // With the account's mail just synced, a reply cancels a follow-up
        // reminder and a due one with no reply fires (`snooze.rs`).
        let _ = self.settle_follow_up_reminders(Some(account_id), &mut Vec::new());
        // A configured disk budget evicts the oldest hydrated bodies and
        // attachment blobs after each sync, so the local mirror never grows
        // past the budget; the run stays on the background runtime, off the
        // GUI thread.
        if let Some(budget) = self.inner.store.account_disk_budget_bytes(account_id)? {
            self.inner.store.evict_account_blobs(account_id, budget)?;
        }
        let _ = self.process_outbox(Some(account_id));
        // New mail is indexed newest first by the background indexer.
        self.inner.index_wake.notify_one();
        // An IMAP account's automatic reply lives on its ManageSieve
        // server, a connection of its own: asked now and then, after the
        // mail is in.
        if target.protocol == ProtocolKind::Imap {
            match &credentials {
                Credentials::Secret(secret) => self.refresh_sieve_auto_reply(&target, secret).await,
                #[cfg(feature = "proton")]
                Credentials::Proton(_) => {}
            }
        }

        Ok(())
    }

    /// The account's whole local mirror, which full-snapshot syncs diff
    /// against.
    fn local_mirror(&self, account_id: i64) -> Result<Vec<MailboxSnapshot>> {
        self.inner
            .store
            .account_mailbox_snapshots(account_id)
            .with_context(|| {
                format!("failed to read the current local mirror for account {account_id}")
            })
    }

    /// Writes a full snapshot over the local mirror and reports the mail
    /// that arrived with it.
    fn write_snapshot(
        &self,
        target: &SyncTarget,
        existing_mailboxes: &[MailboxSnapshot],
        snapshot: &zmail_core::AccountSyncSnapshot,
    ) -> Result<()> {
        self.inner.store.begin_sync_attempt(
            target.id,
            SyncPhase::Syncing,
            format!(
                "Writing {} mailbox metadata into the local mirror",
                target.protocol
            ),
        )?;
        // Refused when the account's server changed while this sync read
        // the old one (#469); the retry reads the new one.
        self.inner.store.replace_account_snapshot_from(
            target.id,
            &target.endpoint,
            &target.username,
            snapshot,
        )?;
        self.notify_new_mail(target, existing_mailboxes, snapshot);
        Ok(())
    }

    /// Reports the threads that gained messages in this sync through the
    /// installed notifier, if any.
    fn notify_new_mail(
        &self,
        target: &SyncTarget,
        existing_mailboxes: &[MailboxSnapshot],
        snapshot: &zmail_core::AccountSyncSnapshot,
    ) {
        let Some(notifier) = self
            .inner
            .notifier
            .lock()
            .expect("notifier mutex should not be poisoned")
            .clone()
        else {
            return;
        };
        let arrivals = collect_arrivals(existing_mailboxes, snapshot);
        notify_with(notifier.as_ref(), target, arrivals);
    }

    /// Reports new mail found some other way than diffing a snapshot.
    #[cfg(feature = "proton")]
    fn notify_arrivals(&self, target: &SyncTarget, arrivals: Vec<NewMailArrival>) {
        let Some(notifier) = self
            .inner
            .notifier
            .lock()
            .expect("notifier mutex should not be poisoned")
            .clone()
        else {
            return;
        };
        notify_with(notifier.as_ref(), target, arrivals);
    }

    /// Claims the next due outbox job, and marks it as being sent by this
    /// process until the returned guard is dropped.
    fn claim_due_outbox_job(
        &self,
        account_id: Option<i64>,
    ) -> Result<Option<(PendingOutboxJob, SendingJob<'_>)>> {
        let mut sending = self
            .inner
            .outbox_sending
            .lock()
            .expect("outbox sending mutex should not be poisoned");
        let Some(job) = self.inner.store.claim_due_outbox_job(account_id)? else {
            return Ok(None);
        };
        sending.insert(job.job_id, job.target.account_id);
        let guard = SendingJob {
            inner: &self.inner,
            job_id: job.job_id,
        };
        Ok(Some((job, guard)))
    }

    /// Waits until no outbox job of `account_id` (of every account for
    /// `None`) is being sent by a pass in this process, and returns how
    /// many it waited for.
    async fn wait_for_outbox_sends(&self, account_id: Option<i64>) -> usize {
        let mut waited = HashSet::new();
        loop {
            // Registered before looking, so a job settling in between
            // still wakes this wait.
            let mut settled = std::pin::pin!(self.inner.outbox_settled.notified());
            settled.as_mut().enable();
            let sending = self
                .inner
                .outbox_sending
                .lock()
                .expect("outbox sending mutex should not be poisoned")
                .iter()
                .filter(|(_, account)| account_id.is_none_or(|id| id == **account))
                .map(|(job_id, _)| *job_id)
                .collect::<Vec<_>>();
            if sending.is_empty() {
                return waited.len();
            }
            waited.extend(sending);
            settled.await;
        }
    }

    async fn process_due_outbox_jobs(&self, account_id: Option<i64>) -> Result<usize> {
        if let Some(sender) = &self.inner.outbox_sender {
            return sender.send_due(&self.inner.store, account_id);
        }
        let mut processed = 0;

        loop {
            let Some((job, _sending)) = self.claim_due_outbox_job(account_id)? else {
                break;
            };
            processed += 1;

            let delivered = self
                .renewing_claim(job.job_id, self.deliver_outbox_job(&job))
                .await;
            self.record_attempt(&job, delivered)?;
        }

        Ok(processed)
    }

    /// Records how a delivery attempt of `job` went.
    fn record_attempt(&self, job: &PendingOutboxJob, delivered: Result<()>) -> Result<()> {
        let Err(error) = delivered else {
            return self.inner.store.record_outbox_sent(job.job_id);
        };
        // The server may have sent it: every later attempt asks first
        // (see [`interrupted`]). Marked before the job leaves `Sending`,
        // so a stop in between still leaves it to be looked up.
        if !job.send_unconfirmed && error.downcast_ref::<UnconfirmedSend>().is_some() {
            self.inner.store.mark_outbox_send_unconfirmed(job.job_id)?;
        }
        // A JMAP server that refused the submission sent nothing. Its copy
        // in Sent is destroyed with the refusal; one that could not be is
        // left to the next sync's write-back. A refusal that sending again
        // cannot change fails at once, with the server's reason.
        if let Some(refused) = submission_refused(&error) {
            if let Some(copy) = &refused.unsent_copy {
                self.inner
                    .store
                    .queue_unsent_copy_destroy(job.target.account_id, copy)?;
            }
            if refused.is_permanent() {
                return self
                    .inner
                    .store
                    .record_outbox_failure(job.job_id, refused.to_string());
            }
        }
        // So does an envelope Zmail will not send, which the transports
        // check before anything reaches a server: one that names each
        // address it refuses, or no recipient at all. Neither changes
        // between attempts.
        if let Some(invalid) = invalid_addresses(&error) {
            return self
                .inner
                .store
                .record_outbox_failure(job.job_id, invalid.to_string());
        }
        if let Some(none) = no_recipients(&error) {
            return self
                .inner
                .store
                .record_outbox_failure(job.job_id, none.to_string());
        }
        // A refused sign-in fails at once: retrying the same credentials
        // cannot work, and the stored message tells the shell to offer
        // Re-authenticate. So does a recipient key that no longer matches
        // the contact card: only the user can decide to trust it.
        if let Some(reauth) = reauth_required(&error) {
            self.inner
                .store
                .record_outbox_failure(job.job_id, reauth.to_string())
        } else if let Some(changed) = pinned_key_changed(&error) {
            self.inner
                .store
                .record_outbox_failure(job.job_id, changed.to_string())
        } else if let Some(missing) = encryption_key_missing(&error) {
            // So does a recipient remembered as encrypt-required with no
            // key to encrypt to: the user fixes the contact or forgets the
            // saved keys.
            self.inner
                .store
                .record_outbox_failure(job.job_id, missing.to_string())
        } else if let Some(unverified) = Self::unverified_contact_card(&error) {
            // So does a Proton contact card that could not be verified:
            // the user has to check the contact first.
            self.inner
                .store
                .record_outbox_failure(job.job_id, unverified)
        } else if is_interrupted_send(&error.to_string()) {
            // The server cannot tell whether an earlier attempt sent it:
            // at most once, as for an interrupted SMTP send.
            self.inner
                .store
                .record_outbox_failure(job.job_id, INTERRUPTED_SEND_MESSAGE)
        } else if job.attempt_count >= MAX_OUTBOX_ATTEMPTS {
            self.inner
                .store
                .record_outbox_failure(job.job_id, error.to_string())
        } else {
            let retry_after = OUTBOX_RETRY_BASE_DELAY.saturating_mul(job.attempt_count as u32);
            self.inner
                .store
                .record_outbox_retry(job.job_id, error.to_string(), retry_after)
        }
    }

    /// Runs `work` on outbox job `job_id`, renewing this process's claim
    /// on the job every [`OUTBOX_HEARTBEAT_INTERVAL`] until it ends, so
    /// however long a send takes, the process that syncs knows it is still
    /// going (see [`interrupted`]).
    async fn renewing_claim<T>(&self, job_id: i64, work: impl Future<Output = T>) -> T {
        let mut work = std::pin::pin!(work);
        let mut heartbeat = tokio::time::interval_at(
            tokio::time::Instant::now() + OUTBOX_HEARTBEAT_INTERVAL,
            OUTBOX_HEARTBEAT_INTERVAL,
        );
        loop {
            tokio::select! {
                output = &mut work => return output,
                _ = heartbeat.tick() => {
                    // A missed renewal only risks an early check, which
                    // the next one makes up for.
                    let _ = self.inner.store.renew_outbox_claim(job_id);
                }
            }
        }
    }

    /// Reads the headers of the message a draft answers when they had not
    /// been read when the draft was made (mail stored before Zmail kept
    /// them, in a conversation not opened since), by fetching that
    /// conversation as opening it would, and works the In-Reply-To and
    /// References out again. Failing that, the message goes with what the
    /// draft had: threading never holds a send back.
    async fn complete_threading(&self, job: &PendingOutboxJob) -> PendingOutboxJob {
        let mut job = job.clone();
        let draft_id = job.target.draft_id;
        if let Ok(Some(thread_id)) = self.inner.store.pending_threading_parent(draft_id) {
            let _ = self
                .hydrate_thread_body_job(job.target.account_id, thread_id)
                .await;
        }
        if let Ok(threading) = self.inner.store.complete_draft_threading(draft_id) {
            job.message.in_reply_to = threading.in_reply_to;
            job.message.references = threading.references;
        }
        job.threading_pending = false;
        job
    }

    async fn deliver_outbox_job(&self, job: &PendingOutboxJob) -> Result<()> {
        let completed;
        let job = if job.threading_pending {
            completed = self.complete_threading(job).await;
            &completed
        } else {
            job
        };
        if job.send_unconfirmed {
            // An earlier attempt may have sent the message: ask the server
            // first, as for an interrupted send, and never send it blind.
            // The earlier attempt's claim time is gone, so the lookup has
            // no time window.
            match self
                .find_outgoing(job, None)
                .await
                .context(UnconfirmedSend)
                .context("failed to check whether an earlier attempt sent the message")?
            {
                InterruptedSend::Sent => return Ok(()),
                InterruptedSend::Resume(resume) => return self.resume_send(job, resume).await,
                InterruptedSend::Unknown => bail!(INTERRUPTED_SEND_MESSAGE),
                InterruptedSend::NotSent => {}
            }
        }
        let target = self.outbox_account(job)?;
        if job.target.outgoing.kind == SubmissionKind::Proton {
            return self.deliver_proton(&target, &job.message).await;
        }
        let secret = self.outbox_secret(job, &target).await?;

        match job.target.outgoing.kind {
            SubmissionKind::Smtp => {
                let host = job
                    .target
                    .outgoing
                    .host
                    .clone()
                    .with_context(|| "SMTP delivery requires a submission host")?;
                let port = job
                    .target
                    .outgoing
                    .port
                    .with_context(|| "SMTP delivery requires a submission port")?;
                let security = job
                    .target
                    .outgoing
                    .security
                    .with_context(|| "SMTP delivery requires a submission security mode")?;
                let username = job.target.outgoing.username.clone();
                let config = SubmissionConfig {
                    host,
                    port,
                    username: username.clone(),
                    secret: username.map(|_| secret),
                    auth: target.auth,
                    security,
                    hello_name: job.target.outgoing.hello_name.clone(),
                };
                zmail_smtp::submit_outgoing_message(&config, &job.message).await
            }
            SubmissionKind::Jmap => {
                // After an earlier attempt, the copies it left in Sent say
                // whether it went, so a retry neither sends twice nor
                // leaves a second copy (#406). Their keywords settle every
                // JMAP retry, so JMAP failures are never marked
                // `UnconfirmedSend` for the lookup above.
                let earlier = self.inner.store.earlier_send_attempts_since(job.job_id)?;
                match earlier {
                    None => {
                        zmail_jmap::submit_outgoing_message(
                            &job.target.endpoint,
                            &job.target.username,
                            &secret,
                            target.auth,
                            &job.target.identity_email,
                            &job.message,
                        )
                        .await
                    }
                    Some(since) => {
                        zmail_jmap::resubmit_outgoing_message(
                            &job.target.endpoint,
                            &job.target.username,
                            &secret,
                            target.auth,
                            &job.target.identity_email,
                            &job.message,
                            parse_timestamp(&since).map(|since| since.seconds()),
                        )
                        .await
                    }
                }
            }
            SubmissionKind::Proton => unreachable!("Proton submission is delivered above"),
        }
    }

    /// The account outbox job `job` sends from. The full sync target
    /// carries the auth kind and OAuth2 client config, so OAuth2 accounts
    /// deliver with a freshly refreshed access token (`connect_secret`)
    /// instead of the empty password slot.
    fn outbox_account(&self, job: &PendingOutboxJob) -> Result<SyncTarget> {
        self.inner
            .store
            .sync_target(job.target.account_id)?
            .with_context(|| {
                format!(
                    "account {} for outbox job {} no longer exists",
                    job.target.account_id, job.job_id
                )
            })
    }

    /// The password or access token outbox job `job` sends with.
    async fn outbox_secret(
        &self,
        job: &PendingOutboxJob,
        target: &SyncTarget,
    ) -> Result<Zeroizing<String>> {
        self.connect_secret(target).await.with_context(|| {
            format!(
                "missing or inaccessible credentials for account {}",
                job.target.account_id
            )
        })
    }
}

/// Collects the threads that gained messages in a snapshot relative to the
/// existing local mirror, newest first.
///
/// Mailboxes absent from the mirror (the first sync of an account) count as
/// an initial import rather than new mail, so they never notify; reconnecting
/// a large account therefore cannot flood the user with one notification per
/// thread. Nor do Junk, Trash, Sent and Drafts ([`announces_new_mail`]).
fn collect_arrivals(
    existing_mailboxes: &[MailboxSnapshot],
    snapshot: &zmail_core::AccountSyncSnapshot,
) -> Vec<NewMailArrival> {
    let mut arrivals = Vec::new();
    for mailbox in &snapshot.mailboxes {
        let Some(existing_mailbox) = existing_mailboxes
            .iter()
            .find(|existing| existing.name == mailbox.name)
        else {
            continue;
        };
        if !announces_new_mail(mailbox.role.as_deref().or(existing_mailbox.role.as_deref())) {
            continue;
        }
        for thread in &mailbox.threads {
            let gained = match existing_mailbox
                .threads
                .iter()
                .find(|existing| existing.remote_thread_id == thread.remote_thread_id)
            {
                None => !thread.messages.is_empty(),
                Some(existing) => thread.messages.len() > existing.messages.len(),
            };
            if gained {
                // The notification names whoever sent the newest message,
                // not every participant in the thread.
                let newest = thread
                    .messages
                    .iter()
                    .max_by(|left, right| left.received_at.cmp(&right.received_at));
                let sender = newest
                    .map(|message| zmail_core::participants::sender_display_name(&message.sender))
                    .unwrap_or_else(|| thread.participants.clone());
                arrivals.push((
                    newest.map(|message| message.received_at.as_str()),
                    NewMailArrival {
                        subject: thread.subject.clone(),
                        sender,
                        mailbox: mailbox.name.clone(),
                        remote_thread_id: thread.remote_thread_id.clone(),
                    },
                ));
            }
        }
    }
    newest_first(arrivals)
}

/// Whether new mail in a mailbox with `role` is announced: not in Junk
/// (spam would reach the lock screen), Trash, or Sent and Drafts (the
/// user's own mail).
fn announces_new_mail(role: Option<&str>) -> bool {
    !matches!(
        role.and_then(zmail_core::MailboxRole::parse),
        Some(
            zmail_core::MailboxRole::Junk
                | zmail_core::MailboxRole::Trash
                | zmail_core::MailboxRole::Sent
                | zmail_core::MailboxRole::Drafts
        )
    )
}

/// Orders arrivals by their newest message's receipt time, newest first
/// (the notification opens the first).
fn newest_first(mut arrivals: Vec<(Option<&str>, NewMailArrival)>) -> Vec<NewMailArrival> {
    arrivals.sort_by(|left, right| right.0.cmp(&left.0));
    arrivals.into_iter().map(|(_, arrival)| arrival).collect()
}

fn notify_with(notifier: &dyn Notifier, target: &SyncTarget, arrivals: Vec<NewMailArrival>) {
    if arrivals.is_empty() {
        return;
    }
    notifier.notify_new_mail(&NewMailBatch {
        account_id: target.id,
        account: target.display_name.clone(),
        arrivals,
    });
}

/// Renames the mailboxes of a mirror read before the sync as the store
/// renamed them, so new mail is still found by diffing against it.
fn rename_mirror(mirror: &mut [MailboxSnapshot], renamed: &[zmail_core::MailboxRename]) {
    let renames = renamed
        .iter()
        .map(|rename| (rename.from.as_str(), rename))
        .collect::<HashMap<_, _>>();
    for mailbox in mirror {
        if let Some(rename) = renames.get(mailbox.name.as_str()) {
            mailbox.name = rename.to.clone();
            mailbox.parent = rename.parent.clone();
        }
    }
}

/// The threads of a [`zmail_core::MailDelta`] that gained new mail: the
/// `arrived` messages, in mailboxes the mirror already had, newest first.
/// As with [`collect_arrivals`], a mailbox new to the mirror is an import,
/// not new mail, and Junk, Trash, Sent and Drafts are not announced.
#[cfg(any(feature = "proton", test))]
fn collect_delta_arrivals(
    known_mailboxes: &HashSet<String>,
    delta: &zmail_core::MailDelta,
    arrived: &HashSet<&str>,
) -> Vec<NewMailArrival> {
    let mut arrivals = Vec::new();
    for mailbox in &delta.mailboxes {
        if !known_mailboxes.contains(&mailbox.name) || !announces_new_mail(mailbox.role.as_deref())
        {
            continue;
        }
        for thread in &mailbox.threads {
            let newest = thread
                .messages
                .iter()
                .filter(|message| arrived.contains(message.remote_id.as_str()))
                .max_by(|left, right| left.received_at.cmp(&right.received_at));
            if let Some(newest) = newest {
                arrivals.push((
                    Some(newest.received_at.as_str()),
                    NewMailArrival {
                        subject: thread.subject.clone(),
                        sender: zmail_core::participants::sender_display_name(&newest.sender),
                        mailbox: mailbox.name.clone(),
                        remote_thread_id: thread.remote_thread_id.clone(),
                    },
                ));
            }
        }
    }
    newest_first(arrivals)
}

/// Current wall-clock time in seconds since the Unix epoch.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default()
}

/// A refresh the provider refused with `invalid_grant` becomes a
/// [`ReauthRequired`] error: the saved sign-in expired or was revoked, so
/// retrying it cannot work and the user has to sign in again. Other
/// failures (an offline token endpoint, say) are left to retry.
fn refused_grant(error: anyhow::Error) -> anyhow::Error {
    match zmail_auth::TokenError::find(&error).filter(|token| token.is_invalid_grant()) {
        Some(token) => anyhow::Error::new(ReauthRequired::new(
            ReauthReason::GrantExpired,
            token.summary(),
        )),
        None => error,
    }
}

/// The message a failure is stored with: a [`ReauthRequired`] failure's
/// own message, which the shell recognises, otherwise the outermost
/// context.
fn failure_message(error: &anyhow::Error) -> String {
    match reauth_required(error) {
        Some(reauth) => reauth.to_string(),
        None => error.to_string(),
    }
}

/// The [`ReauthRequired`] failure somewhere in `error`'s chain, if any:
/// the user has to sign in again before the operation can work.
fn reauth_required(error: &anyhow::Error) -> Option<&ReauthRequired> {
    error.chain().find_map(|cause| cause.downcast_ref())
}

/// The [`zmail_jmap::SubmissionRefused`] failure somewhere in `error`'s
/// chain, if any: the JMAP server said it did not send the message.
fn submission_refused(error: &anyhow::Error) -> Option<&zmail_jmap::SubmissionRefused> {
    error.chain().find_map(|cause| cause.downcast_ref())
}

/// The [`InvalidAddresses`](zmail_core::participants::InvalidAddresses)
/// failure somewhere in `error`'s chain, if any: a transport would not
/// put these addresses in the envelope.
fn invalid_addresses(error: &anyhow::Error) -> Option<&zmail_core::participants::InvalidAddresses> {
    error.chain().find_map(|cause| cause.downcast_ref())
}

/// The [`NoRecipients`](zmail_core::participants::NoRecipients) failure
/// somewhere in `error`'s chain, if any: the message has no one to go to.
fn no_recipients(error: &anyhow::Error) -> Option<&zmail_core::participants::NoRecipients> {
    error.chain().find_map(|cause| cause.downcast_ref())
}

/// The [`PinnedKeyChanged`] failure somewhere in `error`'s chain, if any:
/// the user has to trust a recipient's new key before the message can go.
fn pinned_key_changed(error: &anyhow::Error) -> Option<&PinnedKeyChanged> {
    error.chain().find_map(|cause| cause.downcast_ref())
}

/// The [`EncryptionKeyMissing`] failure somewhere in `error`'s chain, if
/// any: a recipient Zmail remembers as encrypt-required has no key to
/// encrypt to.
fn encryption_key_missing(error: &anyhow::Error) -> Option<&EncryptionKeyMissing> {
    error.chain().find_map(|cause| cause.downcast_ref())
}

/// Persists a granted OAuth2 token set for an account.
///
/// The access token, rotated refresh token, and provider client secret go
/// into the secret store's slots; the client configuration (token endpoint,
/// client id) and the token expiry go into the local store, so background
/// sync can refresh the grant without user interaction. Shared by the CLI
/// and the UI account setup flows.
pub fn persist_oauth2_grant(
    store: &LocalStore,
    secrets: &dyn SecretStore,
    account_id: i64,
    client: &zmail_auth::OAuth2Client,
    tokens: &zmail_auth::TokenSet,
) -> Result<()> {
    secrets
        .set_account_secret_in_slot(account_id, SecretSlot::AccessToken, &tokens.access_token)
        .with_context(|| format!("failed to store the access token for account {account_id}"))?;
    if let Some(refresh_token) = tokens
        .refresh_token
        .as_ref()
        .filter(|token| !token.is_empty())
    {
        secrets
            .set_account_secret_in_slot(account_id, SecretSlot::RefreshToken, refresh_token)
            .with_context(|| {
                format!("failed to store the refresh token for account {account_id}")
            })?;
    }
    if let Some(client_secret) = client
        .client_secret
        .as_ref()
        .filter(|secret| !secret.is_empty())
    {
        secrets
            .set_account_secret_in_slot(account_id, SecretSlot::ClientSecret, client_secret)
            .with_context(|| {
                format!("failed to store the client secret for account {account_id}")
            })?;
    }
    store
        .save_account_oauth2_client(account_id, &client.token_endpoint, &client.client_id)
        .with_context(|| format!("failed to save the OAuth2 client for account {account_id}"))?;
    let expires_at = tokens
        .expires_in
        .map(|lifetime| unix_now() + lifetime as i64);
    store
        .set_account_oauth2_expiry(account_id, expires_at)
        .with_context(|| format!("failed to record the token expiry for account {account_id}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        sync::{Arc, atomic::Ordering},
        thread,
        time::{Duration, Instant},
    };

    use super::{
        BackgroundRuntime, SyncService, collect_arrivals, collect_delta_arrivals, rename_mirror,
    };
    use anyhow::{Result, anyhow};
    use zmail_core::{
        AccountSyncSnapshot, AuthKind, CachePolicySummary, MailboxSnapshot, MessageSnapshot,
        NewAccount, NewIdentity, OutboxJobState, ProtocolKind, SyncPhase, ThreadSnapshot,
    };
    use zmail_security::{InMemorySecretStore, SecretSlot, SecretStore};
    use zmail_store::LocalStore;

    /// Inserts a minimal account with the given auth kind and returns its id.
    pub(super) fn insert_account(store: &LocalStore, auth: AuthKind) -> i64 {
        store
            .insert_account(&NewAccount {
                display_name: "Test Account".to_owned(),
                protocol: ProtocolKind::Imap,
                auth,
                endpoint: "imaps://mail.example.com:993".to_owned(),
                username: "user@example.com".to_owned(),
                cache_policy: CachePolicySummary::performance_first(),
                outgoing: None,
                identities: vec![NewIdentity {
                    display_name: "Test Account".to_owned(),
                    email_address: "user@example.com".to_owned(),
                    signature: String::new(),
                    is_primary: true,
                }],
            })
            .expect("the account should be inserted")
    }

    #[derive(Debug)]
    struct SlowSecretStore {
        delay: Duration,
    }

    impl SecretStore for SlowSecretStore {
        fn set_account_secret(&self, _account_id: i64, _secret: &str) -> Result<()> {
            Ok(())
        }

        fn get_account_secret(&self, _account_id: i64) -> Result<zeroize::Zeroizing<String>> {
            thread::sleep(self.delay);
            Err(anyhow!("synthetic slow secret lookup"))
        }

        fn delete_account_secret(&self, _account_id: i64) -> Result<()> {
            Ok(())
        }

        fn set_account_secret_in_slot(
            &self,
            _account_id: i64,
            _slot: SecretSlot,
            _secret: &str,
        ) -> Result<()> {
            Ok(())
        }

        fn get_account_secret_from_slot(
            &self,
            _account_id: i64,
            _slot: SecretSlot,
        ) -> Result<zeroize::Zeroizing<String>> {
            Err(anyhow!("synthetic slot lookup"))
        }

        fn delete_account_secret_in_slot(&self, _account_id: i64, _slot: SecretSlot) -> Result<()> {
            Ok(())
        }
    }

    /// Waits up to five seconds for `condition`.
    fn eventually(condition: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if condition() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        condition()
    }

    #[test]
    fn only_the_sync_lock_holder_syncs_and_the_other_takes_over_when_it_quits() {
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
        secrets
            .set_account_secret(account_id, "demo-secret")
            .expect("secret should be set");

        // Two frontends on one store, each on its own runtime as two
        // processes would be. The store handles are separate, so the lock
        // sees two holders.
        let first_runtime = BackgroundRuntime::start(2).expect("runtime should start");
        let first = SyncService::with_sync_lock(
            first_runtime.handle().clone(),
            store.clone(),
            secrets.clone(),
        )
        .expect("the first service starts");
        assert!(first.runs_sync(), "the first frontend takes the lock");

        let second_runtime = BackgroundRuntime::start(2).expect("runtime should start");
        let second = SyncService::with_sync_lock(
            second_runtime.handle().clone(),
            store.clone(),
            secrets.clone(),
        )
        .expect("the second service starts");
        assert!(
            !second.runs_sync(),
            "the second frontend leaves sync to the first"
        );

        // What a frontend starts at launch, and a manual sync, do nothing
        // in the second one…
        assert_eq!(second.bootstrap_existing_accounts().expect("bootstrap"), 0);
        assert_eq!(second.start_mail_watcher().expect("watchers"), 0);
        second.start_background_indexing();
        assert!(!second.sync_account(account_id).expect("sync request"));
        second.request_sync(account_id);
        assert!(!second.is_syncing(account_id));
        assert!(second.sync_account_and_wait(account_id).is_err());
        assert!(second.process_outbox_and_wait(None).is_err());
        second
            .process_outbox(None)
            .expect("an outbox pass is left to the holder");
        assert!(
            second
                .inner
                .watched_accounts
                .lock()
                .expect("watched accounts")
                .is_empty(),
            "no watcher runs in the second frontend"
        );
        assert!(!second.inner.indexer_started.load(Ordering::SeqCst));
        assert!(
            !second
                .inner
                .outbox_supervisor_started
                .load(Ordering::SeqCst)
        );

        // …until the first quits: its runtime ends, dropping the service
        // and with it the lock, and the second takes over with the work it
        // was asked to start.
        drop(first);
        drop(first_runtime);
        assert!(
            eventually(|| second.runs_sync()),
            "the second frontend takes the sync over"
        );
        // The takeover says it syncs before it starts the deferred work (so
        // a request made meanwhile runs rather than being deferred again),
        // and starts that work on the supervisor's thread, so wait for it.
        assert!(
            eventually(|| second
                .inner
                .outbox_supervisor_started
                .load(Ordering::SeqCst)),
            "the outbox poll started"
        );
        assert!(
            eventually(|| second
                .inner
                .watched_accounts
                .lock()
                .expect("watched accounts")
                .contains(&account_id)),
            "the deferred watcher started"
        );
        assert!(
            eventually(|| second.inner.indexer_started.load(Ordering::SeqCst)),
            "the deferred indexing started"
        );
        // A third frontend now finds the lock taken.
        let third =
            SyncService::with_sync_lock(second_runtime.handle().clone(), store.clone(), secrets)
                .expect("the third service starts");
        assert!(!third.runs_sync());
    }

    #[test]
    fn the_sync_lock_holder_syncs_accounts_another_process_adds() {
        let runtime = BackgroundRuntime::start(2).expect("runtime should start");
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
        let service =
            SyncService::with_sync_lock(runtime.handle().clone(), store.clone(), secrets.clone())
                .expect("the service starts");
        assert!(service.runs_sync());
        service.start_mail_watcher().expect("watchers");

        // Another process (say the GUI, without the lock) adds an account.
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        secrets
            .set_account_secret(account_id, "demo-secret")
            .expect("secret should be set");
        assert!(
            eventually(|| service
                .inner
                .watched_accounts
                .lock()
                .expect("watched accounts")
                .contains(&account_id)),
            "the holder starts watching the new account"
        );
        // It also synced it: the attempt is recorded (and fails, with no
        // server behind the demo account).
        assert!(eventually(|| {
            store
                .list_accounts()
                .expect("accounts")
                .iter()
                .any(|account| {
                    account.id == account_id && account.sync_status.phase != SyncPhase::Idle
                })
        }));
    }

    #[test]
    fn a_command_syncs_only_with_the_sync_lock_and_holds_it_until_dropped() {
        let runtime = BackgroundRuntime::start(2).expect("runtime should start");
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();

        // The command runs on a runtime of its own, as in its own process.
        let command_runtime = BackgroundRuntime::start(1).expect("runtime should start");
        let command = SyncService::for_command(
            command_runtime.handle().clone(),
            store.clone(),
            secrets.clone(),
        )
        .expect("the service starts");
        assert!(command.runs_sync(), "the lock was free");
        // A frontend started meanwhile leaves sync to the command…
        let frontend =
            SyncService::with_sync_lock(runtime.handle().clone(), store.clone(), secrets.clone())
                .expect("the frontend's service starts");
        assert!(!frontend.runs_sync());
        // …and a second command finds the lock taken, and never takes it.
        let second =
            SyncService::for_command(runtime.handle().clone(), store.clone(), secrets.clone())
                .expect("the second service starts");
        assert!(!second.runs_sync());
        assert!(second.sync_account_and_wait(account_id).is_err());
        assert!(second.process_outbox_and_wait(None).is_err());
        // The command ends: its runtime goes, and the service with it.
        drop(command);
        drop(command_runtime);
        assert!(
            eventually(|| frontend.runs_sync()),
            "the frontend takes sync over once the command is gone"
        );
        std::thread::sleep(super::SYNC_LOCK_INTERVAL * 4);
        assert!(!second.runs_sync(), "a command never takes sync over");
    }

    #[test]
    fn sync_watchers_starts_watchers_for_new_accounts_only() {
        let runtime = BackgroundRuntime::start(2).expect("runtime should start");
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
        let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets.clone());

        // No accounts yet: nothing to watch, and the call is idempotent.
        assert_eq!(
            service.sync_watchers().expect("watchers should sync"),
            0,
            "an empty store starts no watchers"
        );

        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        secrets
            .set_account_secret(account_id, "demo-secret")
            .expect("secret should be set");

        // The new account gets a watcher; a second call must not duplicate it.
        assert_eq!(
            service.sync_watchers().expect("watchers should sync"),
            1,
            "the new account starts exactly one watcher"
        );
        assert_eq!(
            service.sync_watchers().expect("watchers should sync"),
            0,
            "an already-watched account starts no second watcher"
        );
    }

    #[test]
    fn starts_and_verifies_the_background_runtime() {
        let runtime = BackgroundRuntime::start(2).expect("runtime should start");
        let summary = runtime.summary();

        assert_eq!(summary.worker_threads, 2);
        assert!(summary.bridge_verified);
        let _handle = runtime.handle().clone();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_service_records_missing_credentials_as_a_failure() {
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        let service = SyncService::new(
            tokio::runtime::Handle::current().clone(),
            store.clone(),
            InMemorySecretStore::shared(),
        );

        assert!(
            service
                .sync_account(account_id)
                .expect("sync should be scheduled")
        );
        tokio::time::sleep(Duration::from_secs(3)).await;

        let account = store
            .list_accounts()
            .expect("accounts should load")
            .into_iter()
            .find(|account| account.id == account_id)
            .expect("account should still exist");
        assert_eq!(account.sync_status.phase, SyncPhase::Failed);
        assert!(account.sync_status.failure_count >= 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_account_returns_without_waiting_for_background_work() {
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        let service = SyncService::new(
            tokio::runtime::Handle::current().clone(),
            store.clone(),
            Arc::new(SlowSecretStore {
                delay: Duration::from_secs(2),
            }),
        );

        let started_at = Instant::now();
        let scheduled = service
            .sync_account(account_id)
            .expect("sync should be scheduled");

        assert!(scheduled);
        assert!(
            started_at.elapsed() < Duration::from_millis(250),
            "scheduling sync should stay non-blocking for the caller"
        );
    }

    /// Fails every credential lookup instantly and counts the lookups, one
    /// per sync attempt.
    #[derive(Debug, Default)]
    pub(super) struct CountingSecretStore {
        pub(super) lookups: std::sync::atomic::AtomicUsize,
    }

    impl SecretStore for CountingSecretStore {
        fn set_account_secret(&self, _account_id: i64, _secret: &str) -> Result<()> {
            Ok(())
        }

        fn get_account_secret(&self, _account_id: i64) -> Result<zeroize::Zeroizing<String>> {
            self.lookups
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(anyhow!("synthetic missing secret"))
        }

        fn delete_account_secret(&self, _account_id: i64) -> Result<()> {
            Ok(())
        }

        fn set_account_secret_in_slot(
            &self,
            _account_id: i64,
            _slot: SecretSlot,
            _secret: &str,
        ) -> Result<()> {
            Ok(())
        }

        fn get_account_secret_from_slot(
            &self,
            _account_id: i64,
            _slot: SecretSlot,
        ) -> Result<zeroize::Zeroizing<String>> {
            Err(anyhow!("synthetic slot lookup"))
        }

        fn delete_account_secret_in_slot(&self, _account_id: i64, _slot: SecretSlot) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_requests_during_a_running_sync_coalesce_into_one_rerun() {
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let account_id = insert_account(&store, AuthKind::Password);
        let secrets = Arc::new(CountingSecretStore::default());
        let service = SyncService::new(
            tokio::runtime::Handle::current().clone(),
            store.clone(),
            secrets.clone(),
        );

        // Each sync makes two attempts two seconds apart, one credential
        // lookup each. The later requests arrive while the first sync runs.
        service.request_sync(account_id);
        service.request_sync(account_id);
        service.request_sync(account_id);

        let lookups = || secrets.lookups.load(std::sync::atomic::Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(20);
        while lookups() < 4 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Give a wrongly scheduled third run time to show up.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            lookups(),
            4,
            "two requests mid-sync coalesce into one rerun"
        );
        assert!(
            service
                .sync_account(account_id)
                .expect("sync should be scheduled"),
            "the account is released once the rerun finishes"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn process_outbox_returns_without_waiting_for_delivery_attempts() {
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        let service = SyncService::new(
            tokio::runtime::Handle::current().clone(),
            store.clone(),
            Arc::new(SlowSecretStore {
                delay: Duration::from_secs(2),
            }),
        );

        let identity_id = store
            .list_identities(account_id)
            .expect("identities should load")
            .into_iter()
            .next()
            .expect("demo account should include an identity")
            .id;
        let draft_id = store
            .create_draft(&zmail_core::NewDraft {
                account_id,
                identity_id,
                to: vec!["dest@example.com".to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Phase 5".to_owned(),
                body: "background send".to_owned(),
                threading: Default::default(),
            })
            .expect("draft should be created");
        store.queue_draft(draft_id).expect("draft should queue");

        let started_at = Instant::now();
        service
            .process_outbox(Some(account_id))
            .expect("outbox processing should be scheduled");

        assert!(
            started_at.elapsed() < Duration::from_millis(250),
            "scheduling outbox processing should stay non-blocking for the caller"
        );
    }

    #[test]
    fn process_outbox_and_wait_waits_for_a_job_another_pass_is_sending() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("the runtime starts");
        let (store, account_id, draft_id) = store_with_draft();
        // Each delivery attempt stalls on the secret for a second before
        // failing.
        let service = SyncService::new(
            runtime.handle().clone(),
            store.clone(),
            Arc::new(SlowSecretStore {
                delay: Duration::from_secs(1),
            }),
        );
        // Send's own pass (or the outbox poll) claims the job.
        let job_id = service
            .queue_draft_and_send(draft_id)
            .expect("the draft queues");
        let state = |store: &LocalStore| {
            store
                .list_outbox_jobs(None)
                .expect("jobs load")
                .into_iter()
                .find(|job| job.id == job_id)
                .expect("the job exists")
                .state
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while state(&store) != OutboxJobState::Sending {
            assert!(Instant::now() < deadline, "no pass claimed the job");
            thread::sleep(Duration::from_millis(10));
        }

        // Nothing is left to claim, but the pass waits for that attempt.
        let tried = service
            .process_outbox_and_wait(Some(account_id))
            .expect("the pass runs");
        assert_eq!(tried, 1, "the job another pass was sending counts");
        assert_eq!(state(&store), OutboxJobState::Retrying);
        assert_eq!(attempts(&store, job_id), 1, "the job was tried once");
    }

    /// A demo account with one draft, and the draft's id.
    fn store_with_draft() -> (Arc<LocalStore>, i64, i64) {
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        let identity_id = store.list_identities(account_id).expect("identities load")[0].id;
        let draft_id = store
            .create_draft(&zmail_core::NewDraft {
                account_id,
                identity_id,
                to: vec!["dest@example.com".to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Undo send".to_owned(),
                body: "Held back".to_owned(),
                threading: Default::default(),
            })
            .expect("draft should be created");
        (store, account_id, draft_id)
    }

    /// How many delivery attempts the outbox job has had.
    fn attempts(store: &LocalStore, job_id: i64) -> usize {
        store
            .list_outbox_jobs(None)
            .expect("jobs load")
            .into_iter()
            .find(|job| job.id == job_id)
            .expect("the job exists")
            .attempt_count
    }

    #[test]
    fn a_held_message_is_never_sent_before_its_time() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the runtime starts");
        let (store, account_id, draft_id) = store_with_draft();
        let secrets: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::default());
        let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets.clone());
        let job_id = service
            .queue_draft_and_send_after(draft_id, Duration::from_secs(60))
            .expect("the draft queues");

        // An outbox pass, as Send and every finished sync run.
        assert_eq!(
            service
                .process_outbox_and_wait(None)
                .expect("the pass runs"),
            0
        );
        // A wake from sleep or a network change: the watchers reconnect and
        // resync, which runs another pass.
        service.signal_wake();
        assert_eq!(
            service
                .process_outbox_and_wait(Some(account_id))
                .expect("the pass runs"),
            0
        );
        // An app restart: a new service's outbox poll passes at once, and
        // the startup syncs (which fail here, with no credentials) too.
        let restarted = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
        restarted
            .bootstrap_existing_accounts()
            .expect("the syncs start");
        thread::sleep(Duration::from_millis(300));
        assert_eq!(
            restarted
                .process_outbox_and_wait(None)
                .expect("the pass runs"),
            0
        );
        assert_eq!(attempts(&store, job_id), 0, "nothing was attempted");
        assert_eq!(
            store
                .draft_detail(draft_id)
                .expect("the draft loads")
                .expect("the draft exists")
                .state,
            zmail_core::DraftState::Queued
        );

        // Once due, the next pass takes it (and, with no credentials here,
        // records a failed attempt).
        store.retry_outbox_job(job_id).expect("the job becomes due");
        service
            .process_outbox_and_wait(None)
            .expect("the pass runs");
        assert_eq!(attempts(&store, job_id), 1);
    }

    #[test]
    fn a_held_message_goes_out_when_its_window_ends() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the runtime starts");
        let (store, _, draft_id) = store_with_draft();
        let service = SyncService::new(
            runtime.handle().clone(),
            store.clone(),
            Arc::new(InMemorySecretStore::default()),
        );
        let job_id = service
            .queue_draft_and_send_after(draft_id, Duration::from_secs(1))
            .expect("the draft queues");
        assert_eq!(attempts(&store, job_id), 0);
        // The scheduled pass runs about a second after the window, well
        // before the five-second outbox poll would.
        let deadline = Instant::now() + Duration::from_secs(4);
        while attempts(&store, job_id) == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(attempts(&store, job_id), 1);
    }

    #[test]
    fn undo_takes_a_held_message_back() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the runtime starts");
        let (store, _, draft_id) = store_with_draft();
        let service = SyncService::new(
            runtime.handle().clone(),
            store.clone(),
            Arc::new(InMemorySecretStore::default()),
        );
        let job_id = service
            .queue_draft_and_send_after(draft_id, Duration::from_secs(1))
            .expect("the draft queues");
        assert!(
            store
                .cancel_queued_outbox_job(job_id)
                .expect("the cancel runs")
        );
        // The pass scheduled for the end of the window finds nothing.
        thread::sleep(Duration::from_millis(2500));
        assert!(store.list_outbox_jobs(None).expect("jobs load").is_empty());
        assert_eq!(
            store
                .draft_detail(draft_id)
                .expect("the draft loads")
                .expect("the draft exists")
                .state,
            zmail_core::DraftState::Editing
        );
    }

    #[test]
    fn collect_arrivals_reports_new_and_grown_threads() {
        let existing = vec![mailbox(
            "Inbox",
            vec![
                thread("thread-a", 1, "Existing subject"),
                thread("thread-b", 2, "Grown subject"),
            ],
        )];
        let mut newest = thread("thread-c", 1, "New subject");
        newest.messages[0].received_at = "2026-10-07T11:00:00Z".to_owned();
        let snapshot = AccountSyncSnapshot {
            checkpoint: "test".to_owned(),
            detail: "test".to_owned(),
            identities: None,
            mailboxes: vec![mailbox(
                "Inbox",
                vec![
                    thread("thread-a", 1, "Existing subject"),
                    thread("thread-b", 5, "Grown subject"),
                    newest,
                ],
            )],
        };

        let arrivals = collect_arrivals(&existing, &snapshot);
        assert_eq!(arrivals.len(), 2, "only new and grown threads arrive");
        assert_eq!(arrivals[0].subject, "New subject", "newest first");
        assert_eq!(arrivals[1].subject, "Grown subject");
        assert_eq!(
            arrivals[0].sender, "Sam Sender",
            "the notification names the newest message's sender"
        );
        assert_eq!(
            (
                arrivals[0].mailbox.as_str(),
                arrivals[0].remote_thread_id.as_str()
            ),
            ("Inbox", "thread-c"),
            "an arrival names its thread for the notification to open"
        );
    }

    /// A JMAP mailbox the sync renames (#512) does not hide its new mail:
    /// the mirror read before the sync is renamed with the store.
    #[test]
    fn a_renamed_mailbox_still_reports_its_new_mail() {
        let mut existing = vec![
            mailbox("Invoices", vec![thread("thread-a", 1, "Old invoice")]),
            mailbox("Notes", Vec::new()),
        ];
        rename_mirror(
            &mut existing,
            &[zmail_core::MailboxRename {
                from: "Invoices".to_owned(),
                to: "Clients/Invoices".to_owned(),
                parent: Some("Clients".to_owned()),
            }],
        );
        assert_eq!(existing[0].name, "Clients/Invoices");
        assert_eq!(existing[0].parent.as_deref(), Some("Clients"));
        assert_eq!(existing[1].name, "Notes");

        let snapshot = AccountSyncSnapshot {
            checkpoint: "test".to_owned(),
            detail: "test".to_owned(),
            identities: None,
            mailboxes: vec![mailbox(
                "Clients/Invoices",
                vec![
                    thread("thread-a", 1, "Old invoice"),
                    thread("thread-b", 1, "New invoice"),
                ],
            )],
        };
        let arrivals = collect_arrivals(&existing, &snapshot);
        assert_eq!(
            arrivals
                .iter()
                .map(|arrival| arrival.subject.as_str())
                .collect::<Vec<_>>(),
            ["New invoice"]
        );
    }

    #[test]
    fn collect_arrivals_leaves_out_junk_trash_sent_and_drafts() {
        let roles = [
            ("Spam", Some("junk")),
            ("Deleted", Some("Trash")),
            ("Sent Items", Some("sent")),
            ("Drafts", Some("drafts")),
            ("Inbox", Some("inbox")),
            ("Lists", None),
        ];
        let with_role = |threads: usize| {
            roles
                .iter()
                .map(|(name, role)| {
                    let mut mailbox = mailbox(
                        name,
                        (0..threads)
                            .map(|index| thread(&format!("{name}-{index}"), 1, name))
                            .collect(),
                    );
                    mailbox.role = role.map(str::to_owned);
                    mailbox
                })
                .collect::<Vec<_>>()
        };
        let snapshot = AccountSyncSnapshot {
            checkpoint: "test".to_owned(),
            detail: "test".to_owned(),
            identities: None,
            mailboxes: with_role(1),
        };
        let arrivals = collect_arrivals(&with_role(0), &snapshot);
        let mut announced: Vec<&str> = arrivals
            .iter()
            .map(|arrival| arrival.mailbox.as_str())
            .collect();
        announced.sort_unstable();
        assert_eq!(announced, ["Inbox", "Lists"]);

        // A role known only from the mirror counts too.
        let mut existing = vec![mailbox("Junk E-mail", Vec::new())];
        existing[0].role = Some("junk".to_owned());
        let snapshot = AccountSyncSnapshot {
            checkpoint: "test".to_owned(),
            detail: "test".to_owned(),
            identities: None,
            mailboxes: vec![MailboxSnapshot {
                role: None,
                ..mailbox("Junk E-mail", vec![thread("j", 1, "Win")])
            }],
        };
        assert!(collect_arrivals(&existing, &snapshot).is_empty());

        // And for a delta sync.
        let mut junk = mailbox("Spam", vec![thread("s", 1, "Win")]);
        junk.role = Some("junk".to_owned());
        let delta = zmail_core::MailDelta {
            mailboxes: vec![junk],
            message_ids: Vec::new(),
            ..Default::default()
        };
        let known = HashSet::from(["Spam".to_owned()]);
        let arrived = HashSet::from(["s-0"]);
        assert!(collect_delta_arrivals(&known, &delta, &arrived).is_empty());
    }

    #[test]
    fn collect_arrivals_ignores_first_time_mailboxes() {
        let snapshot = AccountSyncSnapshot {
            checkpoint: "test".to_owned(),
            detail: "test".to_owned(),
            identities: None,
            mailboxes: vec![mailbox(
                "Inbox",
                vec![thread("thread-a", 3, "Initial import")],
            )],
        };

        let arrivals = collect_arrivals(&[], &snapshot);
        assert!(
            arrivals.is_empty(),
            "the first sync of a mailbox is an import, not new mail"
        );
    }

    #[test]
    fn delta_arrivals_name_only_arrived_mail_in_known_mailboxes() {
        let mut gained = thread("c1", 2, "Lunch");
        gained.messages[0].remote_id = "old".to_owned();
        gained.messages[1].remote_id = "new".to_owned();
        let delta = zmail_core::MailDelta {
            mailboxes: vec![
                mailbox("INBOX", vec![gained.clone(), thread("c2", 1, "Moved")]),
                mailbox("Labels/New", vec![gained]),
            ],
            message_ids: Vec::new(),
            ..Default::default()
        };
        let known = HashSet::from(["INBOX".to_owned()]);
        let arrived = HashSet::from(["new"]);
        let arrivals = collect_delta_arrivals(&known, &delta, &arrived);
        assert_eq!(arrivals.len(), 1, "{arrivals:?}");
        assert_eq!(arrivals[0].subject, "Lunch");
        assert_eq!(arrivals[0].mailbox, "INBOX");
        assert_eq!(arrivals[0].remote_thread_id, "c1");
        assert!(collect_delta_arrivals(&known, &delta, &HashSet::new()).is_empty());
    }

    fn thread(remote_id: &str, message_count: usize, subject: &str) -> ThreadSnapshot {
        ThreadSnapshot {
            remote_thread_id: remote_id.to_owned(),
            subject: subject.to_owned(),
            participants: "sender@example.test".to_owned(),
            preview: "preview".to_owned(),
            is_flagged: false,
            has_attachments: false,
            unread_count: 1,
            latest_message_at: "2026-10-07T10:00:00Z".to_owned(),
            messages: (0..message_count)
                .map(|index| MessageSnapshot {
                    remote_id: format!("{remote_id}-{index}"),
                    identity_email: "user@example.test".to_owned(),
                    sender: "Sam Sender <sender@example.test>".to_owned(),
                    reply_to: None,
                    recipients: "user@example.test".to_owned(),
                    subject: subject.to_owned(),
                    body_preview: "preview".to_owned(),
                    body_text: None,
                    sanitized_html: None,
                    raw_html: None,
                    has_remote_content: false,
                    is_read: false,
                    is_flagged: false,
                    received_at: "2026-10-07T10:00:00Z".to_owned(),
                    attachments: Vec::new(),
                    headers: Default::default(),
                })
                .collect(),
        }
    }

    fn mailbox(name: &str, threads: Vec<ThreadSnapshot>) -> MailboxSnapshot {
        MailboxSnapshot {
            name: name.to_owned(),
            role: Some("inbox".to_owned()),
            threads,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod oauth2_refresh_tests {
    use std::sync::Arc;

    use super::{SyncService, unix_now};
    use zmail_core::AuthKind;
    use zmail_security::{InMemorySecretStore, SecretSlot, SecretStore};
    use zmail_store::LocalStore;

    use super::tests::insert_account;

    #[test]
    fn an_invalid_grant_asks_to_sign_in_again() {
        use zmail_core::reauth::ReauthReason;

        let refused = anyhow::Error::new(zmail_auth::TokenError {
            status: 400,
            error: Some("invalid_grant".to_owned()),
            description: Some("Token has been expired or revoked.".to_owned()),
        })
        .context("the token request failed");
        let error = super::refused_grant(refused)
            .context("failed to refresh the OAuth2 access token for account 1");
        let message = super::failure_message(&error);
        assert_eq!(
            ReauthReason::of_message(&message),
            Some(ReauthReason::GrantExpired),
            "{message}"
        );
        assert!(message.contains("invalid_grant: Token has been expired or revoked."));

        // Anything else keeps its own message and is retried as before.
        for other in [
            anyhow::Error::new(zmail_auth::TokenError {
                status: 401,
                error: Some("invalid_client".to_owned()),
                description: None,
            }),
            anyhow::anyhow!("dns error: no record found"),
        ] {
            let error = super::refused_grant(other);
            assert!(super::reauth_required(&error).is_none(), "{error:#}");
            assert_eq!(
                ReauthReason::of_message(&super::failure_message(&error)),
                None
            );
        }
    }

    #[test]
    fn persist_oauth2_grant_stores_the_full_grant() {
        let store = LocalStore::open_ephemeral().expect("store should open");
        let secrets = InMemorySecretStore::shared();
        let account_id = insert_account(&store, AuthKind::OAuth2);
        let client = zmail_auth::OAuth2Client {
            client_id: "client-1".to_owned(),
            client_secret: Some("client-secret-1".to_owned().into()),
            authorization_endpoint: "https://provider.test/authorize".to_owned(),
            token_endpoint: "https://provider.test/token".to_owned(),
            scopes: Vec::new(),
            redirect_port: 8357,
            extra_authorize_params: Vec::new(),
        };
        let tokens = zmail_auth::TokenSet {
            access_token: "access-1".to_owned().into(),
            refresh_token: Some("refresh-1".to_owned().into()),
            expires_in: Some(3600),
        };

        super::persist_oauth2_grant(&store, secrets.as_ref(), account_id, &client, &tokens)
            .expect("the grant should persist");

        assert_eq!(
            secrets
                .get_account_secret_from_slot(account_id, SecretSlot::AccessToken)
                .expect("the access token should load")
                .as_str(),
            "access-1"
        );
        assert_eq!(
            secrets
                .get_account_secret_from_slot(account_id, SecretSlot::RefreshToken)
                .expect("the refresh token should load")
                .as_str(),
            "refresh-1"
        );
        assert_eq!(
            secrets
                .get_account_secret_from_slot(account_id, SecretSlot::ClientSecret)
                .expect("the client secret should load")
                .as_str(),
            "client-secret-1"
        );
        let target = store
            .sync_target(account_id)
            .expect("the target should load")
            .expect("the target should exist");
        let config = target
            .oauth2
            .as_ref()
            .expect("the client config should load on the target");
        assert_eq!(config.token_endpoint, "https://provider.test/token");
        assert_eq!(config.client_id, "client-1");
        let expires_at = config
            .access_token_expires_at
            .expect("the expiry should be recorded");
        assert!(
            expires_at > unix_now(),
            "the recorded expiry must lie in the future"
        );
        assert!(
            expires_at <= unix_now() + 3600,
            "the recorded expiry must match the granted lifetime"
        );
    }

    fn service() -> (Arc<LocalStore>, Arc<InMemorySecretStore>, SyncService) {
        // The tests below never reach the network; a plain Tokio test
        // runtime is enough because the refresh runs on a dedicated thread.
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let secrets = InMemorySecretStore::shared();
        (
            store.clone(),
            secrets.clone(),
            SyncService::new(tokio::runtime::Handle::current().clone(), store, secrets),
        )
    }

    #[tokio::test]
    async fn connect_secret_returns_the_password_for_password_accounts() {
        let (store, secrets, service) = service();
        let account_id = insert_account(&store, AuthKind::Password);
        secrets
            .set_account_secret(account_id, "app-password")
            .expect("the password should store");

        let target = store
            .sync_target(account_id)
            .expect("the target should load")
            .expect("the target should exist");
        let secret = service
            .connect_secret(&target)
            .await
            .expect("the password should resolve");
        // Handed to the adapter in a buffer that wipes it when dropped.
        wiped_on_drop(&secret);
        assert_eq!(secret.as_str(), "app-password");
    }

    /// Compiles only for a type that wipes itself when dropped.
    fn wiped_on_drop<T: zeroize::ZeroizeOnDrop>(_: &T) {}

    #[tokio::test]
    async fn connect_secret_returns_a_live_access_token_without_refreshing() {
        let (store, secrets, service) = service();
        let account_id = insert_account(&store, AuthKind::OAuth2);
        store
            .save_account_oauth2_client(account_id, "https://oauth2.example.test/token", "client-1")
            .expect("the client should save");
        // A far-future expiry: the token must be returned as stored, with no
        // refresh attempt (there is no refresh token anyway).
        store
            .set_account_oauth2_expiry(account_id, Some(unix_now() + 3600))
            .expect("the expiry should save");
        secrets
            .set_account_secret_in_slot(account_id, SecretSlot::AccessToken, "live-token")
            .expect("the access token should store");

        let target = store
            .sync_target(account_id)
            .expect("the target should load")
            .expect("the target should exist");
        assert_eq!(
            service
                .connect_secret(&target)
                .await
                .expect("the token should resolve")
                .as_str(),
            "live-token"
        );
    }

    #[tokio::test]
    async fn connect_secret_honors_legacy_pasted_tokens() {
        let (store, secrets, service) = service();
        let account_id = insert_account(&store, AuthKind::OAuth2);
        // No access token in the slot: the token-paste flow stored the
        // access token in the legacy single-secret slot.
        secrets
            .set_account_secret(account_id, "pasted-token")
            .expect("the pasted token should store");

        let target = store
            .sync_target(account_id)
            .expect("the target should load")
            .expect("the target should exist");
        assert_eq!(
            service
                .connect_secret(&target)
                .await
                .expect("the pasted token should resolve")
                .as_str(),
            "pasted-token"
        );
    }

    #[tokio::test]
    async fn connect_secret_refreshes_expired_tokens_and_persists_the_new_grant() {
        let (store, secrets, service) = service();
        let account_id = insert_account(&store, AuthKind::OAuth2);
        store
            .save_account_oauth2_client(account_id, "https://oauth2.example.test/token", "client-1")
            .expect("the client should save");
        store
            .set_account_oauth2_expiry(account_id, Some(unix_now() - 1))
            .expect("the expired timestamp should save");
        secrets
            .set_account_secret_in_slot(account_id, SecretSlot::AccessToken, "stale-token")
            .expect("the stale token should store");
        secrets
            .set_account_secret_in_slot(account_id, SecretSlot::RefreshToken, "refresh-1")
            .expect("the refresh token should store");

        let target = store
            .sync_target(account_id)
            .expect("the target should load")
            .expect("the target should exist");
        let error = service
            .connect_secret(&target)
            .await
            .expect_err("the refresh must run against the unreachable endpoint");
        assert!(
            format!("{error:#}").contains("failed to refresh the OAuth2 access token"),
            "the error should mention the refresh: {error:#}"
        );
        // The failed refresh must not clobber the stored grant.
        assert_eq!(
            secrets
                .get_account_secret_from_slot(account_id, SecretSlot::AccessToken)
                .expect("the stale token should still be stored")
                .as_str(),
            "stale-token"
        );
    }

    #[tokio::test]
    async fn connect_secret_without_any_token_reports_missing_credentials() {
        let (store, _secrets, service) = service();
        let account_id = insert_account(&store, AuthKind::OAuth2);

        let target = store
            .sync_target(account_id)
            .expect("the target should load")
            .expect("the target should exist");
        let error = service
            .connect_secret(&target)
            .await
            .expect_err("no token is stored");
        assert!(
            format!("{error:#}").contains("missing OAuth2 access token"),
            "the error should mention the missing token: {error:#}"
        );
    }
}

#[cfg(test)]
mod outbox_reauth_tests {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::Arc,
        thread,
    };

    use zmail_core::{
        AuthKind, CachePolicySummary, NewAccount, NewIdentity, OutboxJobState, OutboxJobSummary,
        OutgoingConfig, ProtocolKind, SubmissionKind, SubmissionSecurity, reauth::ReauthReason,
    };
    use zmail_security::{InMemorySecretStore, SecretSlot, SecretStore};
    use zmail_store::LocalStore;

    use super::{SyncService, unix_now};

    /// A one-connection SMTP server that refuses every sign-in the way
    /// Microsoft 365 refuses a token without `SMTP.Send`. It returns the
    /// commands it was sent.
    fn refusing_smtp_server() -> (u16, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("the mock binds");
        let port = listener.local_addr().expect("the mock has a port").port();
        let server = thread::spawn(move || {
            let mut commands = Vec::new();
            let Ok((stream, _)) = listener.accept() else {
                return commands;
            };
            let mut writer = stream.try_clone().expect("the stream clones");
            let mut reader = BufReader::new(stream);
            let _ = writer.write_all(b"220 mock.example.test ESMTP\r\n");
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|read| read > 0) {
                let command = line.trim_end().to_owned();
                line.clear();
                let upper = command.to_ascii_uppercase();
                let reply: &[u8] = if upper.starts_with("EHLO") {
                    b"250-mock.example.test\r\n250 AUTH PLAIN XOAUTH2\r\n"
                } else if upper.starts_with("AUTH") {
                    b"535 5.7.3 Authentication unsuccessful\r\n"
                } else {
                    b"221 bye\r\n"
                };
                commands.push(command);
                if writer.write_all(reply).is_err() || upper.starts_with("QUIT") {
                    break;
                }
            }
            commands
        });
        (port, server)
    }

    /// Sends one message from an account signed in with `auth` through
    /// [`refusing_smtp_server`]; returns the outbox job afterwards and the
    /// commands the server saw.
    fn refused_send(auth: AuthKind) -> (OutboxJobSummary, Vec<String>) {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the runtime starts");
        let (port, server) = refusing_smtp_server();
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let account_id = store
            .insert_account(&NewAccount {
                display_name: "Test Account".to_owned(),
                protocol: ProtocolKind::Imap,
                auth,
                endpoint: "imaps://mail.example.test:993".to_owned(),
                username: "user@example.test".to_owned(),
                cache_policy: CachePolicySummary::performance_first(),
                outgoing: Some(OutgoingConfig {
                    kind: SubmissionKind::Smtp,
                    host: Some("127.0.0.1".to_owned()),
                    port: Some(port),
                    username: Some("user@example.test".to_owned()),
                    security: Some(SubmissionSecurity::Plain),
                    hello_name: "localhost".to_owned(),
                }),
                identities: vec![NewIdentity {
                    display_name: "Test Account".to_owned(),
                    email_address: "user@example.test".to_owned(),
                    signature: String::new(),
                    is_primary: true,
                }],
            })
            .expect("the account should be inserted");
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
        match auth {
            AuthKind::OAuth2 => {
                // A live access token granted without SMTP.Send.
                store
                    .save_account_oauth2_client(
                        account_id,
                        "https://login.example.test/token",
                        "client-1",
                    )
                    .expect("the client saves");
                store
                    .set_account_oauth2_expiry(account_id, Some(unix_now() + 3600))
                    .expect("the expiry saves");
                secrets
                    .set_account_secret_in_slot(account_id, SecretSlot::AccessToken, "imap-only")
                    .expect("the token stores");
            }
            _ => secrets
                .set_account_secret(account_id, "old-password")
                .expect("the password stores"),
        }
        let identity_id = store.list_identities(account_id).expect("identities load")[0].id;
        let draft_id = store
            .create_draft(&zmail_core::NewDraft {
                account_id,
                identity_id,
                to: vec!["dest@example.test".to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Refused".to_owned(),
                body: "Never sent".to_owned(),
                threading: Default::default(),
            })
            .expect("draft should be created");
        store.queue_draft(draft_id).expect("draft should queue");

        let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
        // The service's own outbox poll may take the job first; the pass
        // waits for that attempt either way.
        let job = |store: &LocalStore| {
            store
                .list_outbox_jobs(Some(account_id))
                .expect("jobs load")
                .into_iter()
                .next()
                .expect("the job is kept")
        };
        assert_eq!(
            service
                .process_outbox_and_wait(Some(account_id))
                .expect("the pass runs"),
            1
        );
        assert!(
            !matches!(
                job(&store).state,
                OutboxJobState::Queued | OutboxJobState::Sending
            ),
            "the job was never tried"
        );
        let commands = server.join().expect("the mock finishes");
        let failed = job(&store);

        // Signing in again requeues it.
        assert_eq!(
            service
                .retry_refused_sends(account_id)
                .expect("the retry runs"),
            1
        );
        assert_ne!(job(&store).state, OutboxJobState::Failed);
        (failed, commands)
    }

    /// The job failed for good after one attempt, asking to sign in again.
    fn assert_asks_to_sign_in_again(job: &OutboxJobSummary) {
        // No retries on a schedule: the same credentials cannot work.
        assert_eq!(job.state, OutboxJobState::Failed);
        assert_eq!(job.attempt_count, 1);
        let message = job
            .last_error_message
            .as_deref()
            .expect("the failure is recorded");
        assert_eq!(
            ReauthReason::of_message(message),
            Some(ReauthReason::SendRefused),
            "the stored message asks to sign in again: {message}"
        );
        assert!(
            message.contains("535 5.7.3 Authentication unsuccessful"),
            "the server's words are kept: {message}"
        );
    }

    #[test]
    fn a_refused_password_fails_the_send_at_once_and_asks_to_sign_in_again() {
        let (job, commands) = refused_send(AuthKind::Password);
        assert_asks_to_sign_in_again(&job);
        assert!(
            commands
                .iter()
                .any(|command| command.starts_with("AUTH PLAIN")),
            "password accounts sign in with AUTH PLAIN: {commands:?}"
        );
    }

    #[test]
    fn oauth2_accounts_send_with_xoauth2_and_a_refused_token_asks_to_sign_in_again() {
        let (job, commands) = refused_send(AuthKind::OAuth2);
        assert_asks_to_sign_in_again(&job);
        assert!(
            commands
                .iter()
                .any(|command| command.starts_with("AUTH XOAUTH2 ")),
            "OAuth2 accounts sign in with AUTH XOAUTH2: {commands:?}"
        );
        assert!(
            !commands
                .iter()
                .any(|command| command.starts_with("AUTH PLAIN")),
            "the access token is never sent as a password: {commands:?}"
        );
    }
}

#[cfg(test)]
mod outbox_key_change_tests {
    use std::sync::Arc;

    use zmail_core::{
        AuthKind, OutboxJobState,
        key_change::{EncryptionKeyMissing, PinnedKeyChanged, RecipientPins},
    };
    use zmail_security::{InMemorySecretStore, SecretStore};
    use zmail_store::LocalStore;

    use super::{SyncService, tests::insert_account};

    const PINNED: &str = "0123456789ABCDEF0123456789ABCDEF01234567";
    const SERVED: &str = "89ABCDEF0123456789ABCDEF0123456789ABCDEF";

    #[test]
    fn a_key_change_is_found_through_the_send_error_context() {
        let error = anyhow::Error::new(PinnedKeyChanged::new(
            "bob@example.org",
            [PINNED.to_owned()],
            [SERVED.to_owned()],
        ))
        .context("failed to set PGP settings")
        .context("failed to send the message through Proton");
        let change = super::pinned_key_changed(&error).expect("found");
        assert_eq!(change.recipient, "bob@example.org");
        assert!(super::pinned_key_changed(&anyhow::anyhow!("other")).is_none());
    }

    #[test]
    fn trusting_a_new_key_covers_the_failed_job_recipient_and_key_only() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the runtime starts");
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let account_id = insert_account(&store, AuthKind::Password);
        let identity_id = store.list_identities(account_id).expect("identities")[0].id;
        let queue = |subject: &str| {
            let draft_id = store
                .create_draft(&zmail_core::NewDraft {
                    account_id,
                    identity_id,
                    to: vec!["bob@example.org".to_owned()],
                    cc: Vec::new(),
                    bcc: Vec::new(),
                    subject: subject.to_owned(),
                    body: "Hello".to_owned(),
                    threading: Default::default(),
                })
                .expect("draft");
            store.queue_draft(draft_id).expect("queued")
        };
        let changed = queue("Key changed");
        let change =
            PinnedKeyChanged::new("bob@example.org", [PINNED.to_owned()], [SERVED.to_owned()]);
        store
            .record_outbox_failure(changed, change.to_string())
            .expect("failed");
        let other = queue("Other failure");
        store
            .record_outbox_failure(other, "Connection refused")
            .expect("failed");
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
        let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);

        // Only a job stopped by a key change, and only for the key shown.
        assert!(service.trust_new_key_and_retry(other, SERVED).is_err());
        assert!(service.trust_new_key_and_retry(changed, PINNED).is_err());
        assert!(
            store
                .trusted_recipient_keys(account_id)
                .expect("trusts")
                .is_empty()
        );

        service
            .trust_new_key_and_retry(changed, &SERVED.to_ascii_lowercase())
            .expect("trusted");
        let trusts = store.trusted_recipient_keys(account_id).expect("trusts");
        assert_eq!(trusts.len(), 1);
        assert!(trusts[0].covers("bob@example.org", SERVED));
        assert!(!trusts[0].covers("bob@example.org", PINNED));
        let state = |job_id: i64| {
            store
                .list_outbox_jobs(Some(account_id))
                .expect("jobs")
                .into_iter()
                .find(|job| job.id == job_id)
                .expect("job")
                .state
        };
        assert_ne!(state(changed), OutboxJobState::Failed, "requeued");
        assert_eq!(state(other), OutboxJobState::Failed);
    }

    #[test]
    fn a_missing_key_fails_the_message_at_once_with_its_own_words() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the runtime starts");
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let account_id = insert_account(&store, AuthKind::Password);
        let identity_id = store.list_identities(account_id).expect("identities")[0].id;
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
        let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
        let draft_id = store
            .create_draft(&zmail_core::NewDraft {
                account_id,
                identity_id,
                to: vec!["bob@example.org".to_owned()],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Encrypted".to_owned(),
                body: "Hello".to_owned(),
                threading: Default::default(),
            })
            .expect("draft");
        store.queue_draft(draft_id).expect("queued");
        let job = store
            .claim_due_outbox_job(Some(account_id))
            .expect("claimed")
            .expect("due");
        let missing = EncryptionKeyMissing::new("bob@example.org");
        let error = anyhow::Error::new(missing.clone())
            .context("failed to set PGP settings")
            .context("failed to get recipients")
            .context("failed to send the message through Proton");
        service.record_attempt(&job, Err(error)).expect("recorded");
        let failed = store
            .list_outbox_jobs(Some(account_id))
            .expect("jobs")
            .into_iter()
            .find(|summary| summary.id == job.job_id)
            .expect("job");
        assert_eq!(failed.state, OutboxJobState::Failed, "not retried");
        assert_eq!(
            failed.last_error_message.as_deref(),
            Some(missing.to_string().as_str())
        );
    }

    #[test]
    fn forgetting_saved_keys_covers_the_failed_jobs_recipient_only() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the runtime starts");
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let account_id = insert_account(&store, AuthKind::Password);
        let identity_id = store.list_identities(account_id).expect("identities")[0].id;
        let queue = |subject: &str, to: &str| {
            let draft_id = store
                .create_draft(&zmail_core::NewDraft {
                    account_id,
                    identity_id,
                    to: vec![to.to_owned()],
                    cc: Vec::new(),
                    bcc: Vec::new(),
                    subject: subject.to_owned(),
                    body: "Hello".to_owned(),
                    threading: Default::default(),
                })
                .expect("draft");
            store.queue_draft(draft_id).expect("queued")
        };
        for recipient in ["bob@example.org", "carol@example.org", "dan@example.org"] {
            store
                .remember_recipient_pins(
                    account_id,
                    &RecipientPins::new(recipient, [PINNED.to_owned()], true),
                )
                .expect("remembered");
            store
                .trust_recipient_key(account_id, recipient, SERVED)
                .expect("trusted");
        }
        let changed = queue("Key changed", "bob@example.org");
        store
            .record_outbox_failure(
                changed,
                PinnedKeyChanged::new("Bob@Example.org", [PINNED.to_owned()], [SERVED.to_owned()])
                    .to_string(),
            )
            .expect("failed");
        let missing = queue("No key", "carol@example.org");
        store
            .record_outbox_failure(
                missing,
                EncryptionKeyMissing::new("carol@example.org").to_string(),
            )
            .expect("failed");
        let other = queue("Other failure", "dan@example.org");
        store
            .record_outbox_failure(other, "Connection refused")
            .expect("failed");
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
        let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
        let remembered = || -> Vec<String> {
            store
                .remembered_recipient_pins(account_id)
                .expect("pins")
                .into_iter()
                .map(|pins| pins.recipient)
                .collect()
        };

        // Only a job stopped over that recipient's keys, and only for the
        // recipient it names.
        assert!(
            service
                .forget_saved_keys_and_retry(other, "dan@example.org")
                .is_err()
        );
        assert!(
            service
                .forget_saved_keys_and_retry(changed, "carol@example.org")
                .is_err()
        );
        assert_eq!(remembered().len(), 3);

        service
            .forget_saved_keys_and_retry(changed, "bob@example.org")
            .expect("forgotten");
        assert_eq!(remembered(), ["carol@example.org", "dan@example.org"]);
        assert!(
            store
                .trusted_recipient_keys(account_id)
                .expect("trusts")
                .iter()
                .all(|trust| trust.recipient != "bob@example.org")
        );
        service
            .forget_saved_keys_and_retry(missing, "Carol@Example.org")
            .expect("forgotten");
        assert_eq!(remembered(), ["dan@example.org"]);
        let state = |job_id: i64| {
            store
                .list_outbox_jobs(Some(account_id))
                .expect("jobs")
                .into_iter()
                .find(|job| job.id == job_id)
                .expect("job")
                .state
        };
        assert_ne!(state(changed), OutboxJobState::Failed, "requeued");
        assert_ne!(state(missing), OutboxJobState::Failed, "requeued");
        assert_eq!(state(other), OutboxJobState::Failed);
    }
}

#[cfg(test)]
mod outbox_refusal_tests {
    use std::sync::Arc;

    use zmail_core::{AuthKind, OutboxJobState, OutboxJobSummary, PendingOpKind};
    use zmail_jmap::SubmissionRefused;
    use zmail_security::{InMemorySecretStore, SecretStore};
    use zmail_store::LocalStore;

    use super::{SyncService, tests::insert_account};

    fn refused(error_type: &str, unsent_copy: Option<&str>) -> SubmissionRefused {
        SubmissionRefused {
            error_type: error_type.to_owned(),
            description: Some(format!("{error_type} here")),
            unsent_copy: unsent_copy.map(str::to_owned),
        }
    }

    #[test]
    fn a_refused_jmap_submission_fails_at_once_and_its_leftover_copy_is_removed_later() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the runtime starts");
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let account_id = insert_account(&store, AuthKind::Password);
        let identity_id = store.list_identities(account_id).expect("identities")[0].id;
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
        let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
        let claim = |subject: &str| {
            let draft_id = store
                .create_draft(&zmail_core::NewDraft {
                    account_id,
                    identity_id,
                    to: vec!["bob@example.org".to_owned()],
                    cc: Vec::new(),
                    bcc: Vec::new(),
                    subject: subject.to_owned(),
                    body: "Hello".to_owned(),
                    threading: Default::default(),
                })
                .expect("draft");
            store.queue_draft(draft_id).expect("queued");
            store
                .claim_due_outbox_job(Some(account_id))
                .expect("claimed")
                .expect("due")
        };
        let summary = |job_id: i64| -> OutboxJobSummary {
            store
                .list_outbox_jobs(Some(account_id))
                .expect("jobs")
                .into_iter()
                .find(|job| job.id == job_id)
                .expect("job")
        };

        // Refused for good, on the first attempt, through the context an
        // interrupted send's resume adds: failed with the server's words,
        // and the copy it could not destroy queued for the write-back.
        let job = claim("Refused");
        let error = anyhow::Error::new(refused("forbiddenFrom", Some("e9")))
            .context("failed to submit the copy an interrupted send imported");
        service.record_attempt(&job, Err(error)).expect("recorded");
        let failed = summary(job.job_id);
        assert_eq!(failed.state, OutboxJobState::Failed);
        assert_eq!(
            failed.last_error_message.as_deref(),
            Some("the JMAP server refused the submission: forbiddenFrom here")
        );
        let ops = store.list_pending_ops(account_id).expect("ops");
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].kind, PendingOpKind::Destroy);
        assert_eq!(ops[0].remote_id, "e9");

        // Refused for now: retried as other failures are, and the copy,
        // destroyed already, needs nothing more.
        let job = claim("Rate limited");
        service
            .record_attempt(&job, Err(refused("rateLimit", None).into()))
            .expect("recorded");
        let retrying = summary(job.job_id);
        assert_eq!(retrying.state, OutboxJobState::Retrying);
        assert_eq!(
            retrying.last_error_message.as_deref(),
            Some("the JMAP server refused the submission: rateLimit here")
        );
        assert_eq!(store.list_pending_ops(account_id).expect("ops").len(), 1);
    }
}

#[cfg(test)]
mod outbox_envelope_tests {
    use std::sync::Arc;

    use zmail_core::{
        AuthKind, CachePolicySummary, NewAccount, NewIdentity, OutboxJobState, OutboxJobSummary,
        OutgoingConfig, OutgoingMessage, ProtocolKind, SubmissionKind, SubmissionSecurity,
    };
    use zmail_security::{InMemorySecretStore, SecretStore};
    use zmail_store::LocalStore;

    use super::SyncService;

    /// An outbox job after its first attempt, with what it ran on.
    struct Attempted {
        job: OutboxJobSummary,
        store: Arc<LocalStore>,
        service: SyncService,
        account_id: i64,
        // Last, so the service goes before its runtime.
        _runtime: tokio::runtime::Runtime,
    }

    /// Sends a message, as a job of an account of `protocol`, after
    /// `spoil` has changed its envelope the way an identity edited after
    /// queueing, or a job an older Zmail queued, could: the store checks
    /// the envelope when a draft is queued, so only the transports' own
    /// checks catch it.
    fn attempt(protocol: ProtocolKind, spoil: impl FnOnce(&mut OutgoingMessage)) -> Attempted {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the runtime starts");
        let store = Arc::new(LocalStore::open_ephemeral().expect("store should open"));
        let (endpoint, outgoing) = match protocol {
            // Nothing listens there: the checks come before any connection.
            ProtocolKind::Imap => (
                "imaps://mail.example.test:993",
                Some(OutgoingConfig {
                    kind: SubmissionKind::Smtp,
                    host: Some("127.0.0.1".to_owned()),
                    port: Some(9),
                    username: Some("user@example.test".to_owned()),
                    security: Some(SubmissionSecurity::Plain),
                    hello_name: "localhost".to_owned(),
                }),
            ),
            _ => ("https://jmap.example.test/.well-known/jmap", None),
        };
        let account_id = store
            .insert_account(&NewAccount {
                display_name: "Test Account".to_owned(),
                protocol,
                auth: AuthKind::Password,
                endpoint: endpoint.to_owned(),
                username: "user@example.test".to_owned(),
                cache_policy: CachePolicySummary::performance_first(),
                outgoing,
                identities: vec![NewIdentity {
                    display_name: "Test Account".to_owned(),
                    email_address: "user@example.test".to_owned(),
                    signature: String::new(),
                    is_primary: true,
                }],
            })
            .expect("the account should be inserted");
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
        secrets
            .set_account_secret(account_id, "password")
            .expect("the password stores");
        let identity_id = store.list_identities(account_id).expect("identities")[0].id;
        let draft_id = store
            .create_draft(&zmail_core::NewDraft {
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
        // Claimed before the service starts, so its own outbox poll
        // cannot take the job first.
        let mut job = store
            .claim_due_outbox_job(Some(account_id))
            .expect("claimed")
            .expect("due");
        spoil(&mut job.message);
        let service = SyncService::new(runtime.handle().clone(), store.clone(), secrets);
        let delivered = runtime.block_on(service.deliver_outbox_job(&job));
        service.record_attempt(&job, delivered).expect("recorded");
        let job = store
            .list_outbox_jobs(Some(account_id))
            .expect("jobs")
            .into_iter()
            .find(|summary| summary.id == job.job_id)
            .expect("job");
        Attempted {
            job,
            store,
            service,
            account_id,
            _runtime: runtime,
        }
    }

    /// `job` failed on its first attempt with `message`, and no later
    /// outbox pass tries it again.
    fn failed_for_good(attempted: Attempted, message: &str) {
        let Attempted {
            job,
            store,
            service,
            account_id,
            ..
        } = &attempted;
        let account_id = *account_id;
        assert_eq!(job.state, OutboxJobState::Failed, "{job:?}");
        assert_eq!(job.attempt_count, 1, "{job:?}");
        assert_eq!(job.next_attempt_at, None, "{job:?}");
        assert_eq!(job.last_error_message.as_deref(), Some(message));
        assert_eq!(
            service
                .process_outbox_and_wait(Some(account_id))
                .expect("the pass runs"),
            0,
            "nothing is retried"
        );
        let after = store
            .list_outbox_jobs(Some(account_id))
            .expect("jobs")
            .into_iter()
            .find(|summary| summary.id == job.id)
            .expect("job");
        assert_eq!(after.state, OutboxJobState::Failed);
        assert_eq!(after.attempt_count, 1);
    }

    #[test]
    fn an_smtp_send_to_an_invalid_address_fails_at_once_naming_it() {
        failed_for_good(
            attempt(ProtocolKind::Imap, |message| {
                message.to = vec!["Bob <bob@example.org\r\nRCPT TO:<eve@example.org>>".to_owned()];
            }),
            "Not an address Zmail can send to: Bob <bob@example.org\\r\\nRCPT TO:<eve@example.org>>",
        );
    }

    #[test]
    fn a_jmap_send_from_an_invalid_address_fails_at_once_naming_it() {
        failed_for_good(
            attempt(ProtocolKind::Jmap, |message| {
                message.from_email = "user@@example.test".to_owned();
            }),
            "Not an address Zmail can send from: user@@example.test",
        );
    }

    #[test]
    fn a_send_with_no_recipient_fails_at_once() {
        for protocol in [ProtocolKind::Imap, ProtocolKind::Jmap] {
            failed_for_good(
                attempt(protocol, |message| {
                    message.to.clear();
                    message.cc.clear();
                    message.bcc.clear();
                }),
                "There is no recipient to send this message to",
            );
        }
    }
}
