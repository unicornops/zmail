//! Storing, watching and removing accounts: what happens once the form
//! is filled in, the same for both frontends.
//!
//! - [`store_account`] stores a validated form, puts its secret in the
//!   keychain (never anywhere else) and starts the first sync, or the
//!   OAuth2 browser flow that ends in it.
//! - [`read_sync_progress`] reads the first sync's progress from the store.
//! - [`backfill`] reads how much of a Proton account's older mail is
//!   still to fetch, and what the last stretch of it cost, for the
//!   account's details.
//! - [`remove_account`] removes an account's local data and every keychain
//!   secret it has.
//! - [`sync_failure`] reads what kind of failure an account's last sync
//!   error is (signing in, an unreachable server, anything else), for
//!   what Fix… offers.
//! - [`download_failure`] reads what kind of failure a message body
//!   download's error is (the account's keys, signing in, an unreachable
//!   server, anything else), for what the reader's banner says (#718).
//!
//! The first sync starts through `SyncService::sync_account`. Built with
//! `SyncService::with_sync_lock`, a frontend that doesn't hold the store's
//! sync lock leaves it to the process that does, which picks up accounts
//! another process adds.

use std::sync::Arc;

use anyhow::Result;
use zmail_core::{
    AccountSummary, AuthKind, ProtocolKind, SyncPhase,
    text::{count_noun, thousands},
};
use zmail_security::{SecretSlot, SecretStore};
use zmail_store::{AccountRemovalImpact, LocalStore};
use zmail_sync::SyncService;

use crate::form::{AccountFormValues, AccountSetupSecret, build_account_from_form};

/// What a frontend needs to add accounts.
#[derive(Clone)]
pub struct SetupServices {
    /// The open store.
    pub store: Arc<LocalStore>,
    /// The keychain: where account secrets go, and only there.
    pub secrets: Arc<dyn SecretStore>,
    /// Sync, for the first sync of a new account.
    pub sync_service: SyncService,
    /// What autodiscovery talks to; tests swap in fakes.
    pub network: zmail_autodiscover::Network,
}

/// Stores a validated form and returns the new account id and the status
/// message for the user. Then starts the first sync, or the OAuth2 browser
/// flow that ends in it, when there is a sync service (a frontend reading
/// a fixture store has none). Both frontends store an OAuth2 account with
/// [`store_authorized_account`] instead, once it has signed in and been
/// tested; the browser flow here is for callers that store first.
pub fn store_account(
    store: &Arc<LocalStore>,
    secrets: &Arc<dyn SecretStore>,
    sync_service: Option<&SyncService>,
    form: &AccountFormValues,
) -> Result<(i64, String)> {
    let (account, secret) = build_account_from_form(form)?;
    let account_id = store.insert_account(&account)?;
    forget_stale_secrets(store, secrets.as_ref(), account_id)?;
    let message = match secret {
        AccountSetupSecret::Password(secret) => {
            secrets.set_account_secret(account_id, &secret)?;
            if let Some(sync_service) = sync_service {
                let _ = sync_service.sync_account(account_id);
            }
            format!("{} added.", account.display_name)
        }
        AccountSetupSecret::OAuth2(client) => {
            // The browser flow blocks for up to its redirect timeout, so it
            // runs off the UI thread; the account's sync status marks the
            // wait, and the grant (tokens, client config, expiry) is
            // persisted before the first sync starts. Syncing here would
            // only record a missing-credentials failure.
            let _ = store.begin_sync_attempt(
                account_id,
                SyncPhase::Connecting,
                "Waiting for browser authorization",
            );
            spawn_oauth2_authorization(store, secrets, sync_service.cloned(), account_id, client);
            format!(
                "{} added. Finish signing in in your browser; the account syncs once you approve access.",
                account.display_name
            )
        }
    };
    // Start the new account's background watcher immediately instead of
    // waiting for the next app launch.
    if let Some(sync_service) = sync_service {
        let _ = sync_service.sync_watchers();
    }
    Ok((account_id, message))
}

/// Stores a validated OAuth2 form whose browser sign-in already finished
/// (the terminal UI and the desktop app sign in before saving, so they can
/// test the connection first): the account, then its grant, then the first sync.
/// An account whose grant can't be kept is removed again.
pub fn store_authorized_account(
    store: &LocalStore,
    secrets: &dyn SecretStore,
    sync_service: Option<&SyncService>,
    form: &AccountFormValues,
    tokens: &zmail_auth::TokenSet,
) -> Result<(i64, String)> {
    let (account, secret) = build_account_from_form(form)?;
    let AccountSetupSecret::OAuth2(client) = secret else {
        anyhow::bail!("this account signs in with a password");
    };
    let account_id = store.insert_account(&account)?;
    forget_stale_secrets(store, secrets, account_id)?;
    if let Err(error) =
        zmail_sync::persist_oauth2_grant(store, secrets, account_id, &client, tokens)
    {
        let _ = remove_account(store, secrets, sync_service, account_id);
        return Err(error.context("Zmail could not keep the sign-in in the keychain"));
    }
    if let Some(sync_service) = sync_service {
        let _ = sync_service.sync_account(account_id);
        let _ = sync_service.sync_watchers();
    }
    Ok((account_id, format!("{} added.", account.display_name)))
}

/// Clears whatever this store's keychain entries still hold under a new
/// account's id, in every slot, before the account's own secrets go in.
///
/// Secrets are named by the store and the account id, and a store never
/// hands an id out twice, but a store restored from a backup can: an
/// earlier account's token left under the id would otherwise be read as
/// the new account's and sent to the new account's server. Another
/// store's entries are never touched (#475). An account whose slots
/// can't be cleared is not kept.
pub fn forget_stale_secrets(
    store: &LocalStore,
    secrets: &dyn SecretStore,
    account_id: i64,
) -> Result<()> {
    if let Err(error) = secrets.clear_account_secrets(account_id) {
        let _ = store.delete_account(account_id);
        return Err(error.context(
            "Zmail could not clear earlier sign-in details for this account from the keychain",
        ));
    }
    Ok(())
}

/// Runs the OAuth2 browser flow on a background thread and stores the
/// resulting grant, so the UI never blocks on the redirect wait.
fn spawn_oauth2_authorization(
    store: &Arc<LocalStore>,
    secrets: &Arc<dyn SecretStore>,
    sync_service: Option<SyncService>,
    account_id: i64,
    client: zmail_auth::OAuth2Client,
) {
    let store_for_thread = store.clone();
    let secrets = secrets.clone();
    let spawn = std::thread::Builder::new()
        .name("zmail-oauth2-setup".to_owned())
        .spawn(move || {
            let store = store_for_thread;
            let tokens = match client.authorize_interactively() {
                Ok(tokens) => tokens,
                Err(error) => {
                    let _ = store.record_sync_failure(
                        account_id,
                        "Browser authorization failed",
                        error.to_string(),
                    );
                    return;
                }
            };
            if let Err(error) = zmail_sync::persist_oauth2_grant(
                &store,
                secrets.as_ref(),
                account_id,
                &client,
                &tokens,
            ) {
                let _ = store.record_sync_failure(
                    account_id,
                    "Storing the authorization failed",
                    error.to_string(),
                );
                return;
            }
            if let Some(sync_service) = sync_service {
                let _ = sync_service.sync_account(account_id);
                let _ = sync_service.sync_watchers();
            }
        });
    if let Err(error) = spawn {
        let _ = store.record_sync_failure(
            account_id,
            "Browser authorization failed",
            error.to_string(),
        );
    }
}

// ---------------------------------------------------------------------------
// The first sync
// ---------------------------------------------------------------------------

/// The first sync's progress, read from the store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncProgress {
    /// The sync's phase.
    pub phase: Option<SyncPhase>,
    /// What it is doing (from the sync, so untrusted text).
    pub detail: String,
    /// Why it failed (from the server, so untrusted text).
    pub error: Option<String>,
    /// Folders found so far.
    pub folders: usize,
    /// Conversations found so far.
    pub conversations: usize,
    /// The sync has finished at least once.
    pub done: bool,
}

/// Reads an account's sync progress, or `None` when it is gone.
pub fn read_sync_progress(store: &LocalStore, account_id: i64) -> Option<SyncProgress> {
    let account = store
        .list_accounts()
        .ok()?
        .into_iter()
        .find(|account| account.id == account_id)?;
    let mailboxes = store.list_mailboxes(account_id).unwrap_or_default();
    let status = account.sync_status;
    Some(SyncProgress {
        phase: Some(status.phase),
        detail: status.detail,
        error: (status.phase == SyncPhase::Failed)
            .then(|| status.last_error_message.unwrap_or_default()),
        folders: mailboxes.len(),
        conversations: mailboxes.iter().map(|mailbox| mailbox.total_threads).sum(),
        done: status.phase == SyncPhase::Idle && status.last_success_at.is_some(),
    })
}

/// How far an account's older mail has got. A Proton account fetches its
/// newest mail first and older mail in the background, keeping the count
/// in its sync checkpoint (docs/adr/0004-proton-native.md); IMAP and JMAP
/// accounts list everything in each sync, so they have none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backfill {
    /// Messages listed so far.
    pub fetched: usize,
    /// The account's message count when its first sync started, when
    /// known.
    pub total: Option<usize>,
    /// The whole history is in.
    pub complete: bool,
    /// What the last stretch cost, while older mail is still arriving
    /// (#478).
    pub last_stretch: Option<Stretch>,
}

/// What one stretch of a Proton account's older mail cost: the sync that
/// fetched and wrote it. Times are in milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stretch {
    /// Messages listed.
    pub messages: usize,
    /// The whole sync.
    pub total_ms: u64,
    /// Writing the messages into the mirror.
    pub write_ms: u64,
    /// The event poll the sync starts with.
    pub events_ms: u64,
    /// Reading the addresses and labels.
    pub lookups_ms: u64,
    /// Reading the pages of message metadata.
    pub pages_ms: u64,
    /// Requests for those pages.
    pub page_requests: u32,
    /// All the sync's requests.
    pub requests: u32,
    /// Answers that were rate limiting (429) or Proton unavailable (503).
    pub rate_limited: u32,
    /// Time spent waiting to retry.
    pub waited_ms: u64,
    /// The download rate, with the time since the stretch before, when
    /// one ended shortly before.
    pub per_minute: Option<u64>,
}

impl Stretch {
    /// "1,016 messages in 4.3 s, writing 0.2 s; about 10,160 a minute".
    pub fn label(&self) -> String {
        let mut label = format!(
            "{} in {}, writing {}",
            count_noun_thousands(self.messages, "message", "messages"),
            seconds(self.total_ms),
            seconds(self.write_ms)
        );
        if let Some(rate) = self.per_minute {
            label.push_str(&format!("; about {} a minute", thousands_u64(rate)));
        }
        label
    }

    /// "13 in 4.1 s: events 0.3 s, addresses and labels 0.5 s, 8 pages
    /// 3.3 s; none rate limited", or "...; 2 rate limited, 21.0 s waiting".
    pub fn requests_label(&self) -> String {
        let limited = match self.rate_limited {
            0 => "none rate limited".to_owned(),
            count => format!("{count} rate limited"),
        };
        let waited = if self.waited_ms > 0 {
            format!(", {} waiting to retry", seconds(self.waited_ms))
        } else {
            String::new()
        };
        format!(
            "{} in {}: events {}, addresses and labels {}, {} {}; {limited}{waited}",
            self.requests,
            seconds(self.events_ms + self.lookups_ms + self.pages_ms),
            seconds(self.events_ms),
            seconds(self.lookups_ms),
            count_noun(self.page_requests as usize, "page", "pages"),
            seconds(self.pages_ms),
        )
    }
}

/// Milliseconds as seconds to a tenth: `4.3 s`.
fn seconds(ms: u64) -> String {
    let tenths = ms.saturating_add(50) / 100;
    format!("{}.{} s", thousands_u64(tenths / 10), tenths % 10)
}

fn thousands_u64(value: u64) -> String {
    usize::try_from(value).map_or_else(|_| value.to_string(), thousands)
}

impl Backfill {
    /// Messages still to fetch, when the total is known.
    pub fn remaining(&self) -> Option<usize> {
        if self.complete {
            return Some(0);
        }
        self.total.map(|total| total.saturating_sub(self.fetched))
    }

    /// "All older mail fetched", "1,234 of 85,000 messages still to
    /// fetch", or, when the total is unknown or overtaken by new mail,
    /// "2,048 fetched so far, more to come".
    pub fn label(&self) -> String {
        match (self.complete, self.total, self.remaining()) {
            (true, _, _) => "All older mail fetched".to_owned(),
            (false, Some(total), Some(remaining)) if remaining > 0 => format!(
                "{} of {} still to fetch",
                thousands(remaining),
                count_noun_thousands(total, "message", "messages")
            ),
            _ => format!("{} fetched so far, more to come", thousands(self.fetched)),
        }
    }
}

/// `count_noun` with a grouped count: `85,000 messages`.
fn count_noun_thousands(count: usize, singular: &str, plural: &str) -> String {
    format!(
        "{} {}",
        thousands(count),
        if count == 1 { singular } else { plural }
    )
}

/// Reads how far `account`'s older mail has got from its stored sync
/// checkpoint, or `None` for an account without a backfill (IMAP, JMAP,
/// a build without Proton) or one that hasn't synced yet.
pub fn backfill(account: &AccountSummary) -> Option<Backfill> {
    match account.protocol {
        #[cfg(feature = "proton")]
        zmail_core::ProtocolKind::Proton => {
            let checkpoint =
                zmail_proton::ProtonCheckpoint::parse(account.sync_status.checkpoint.as_deref()?)?;
            let complete = !checkpoint.backfill_pending();
            Some(Backfill {
                fetched: checkpoint.listed,
                total: checkpoint.total,
                complete,
                last_stretch: checkpoint.last_stretch.filter(|_| !complete).map(|cost| {
                    let all = cost.requests();
                    Stretch {
                        messages: cost.messages,
                        total_ms: cost.total_ms,
                        write_ms: cost.write_ms,
                        events_ms: cost.events.ms,
                        lookups_ms: cost.lookups.ms,
                        pages_ms: cost.pages.ms,
                        page_requests: cost.pages.requests,
                        requests: all.requests,
                        rate_limited: all.rate_limited,
                        waited_ms: all.waited_ms,
                        per_minute: cost.messages_per_minute(),
                    }
                }),
            })
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Why an account can't sync
// ---------------------------------------------------------------------------

/// What kind of failure an account's last sync error is, read from the
/// stored message: what Fix… offers depends on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncFailure {
    /// The server refused the sign-in, or the saved one has ended: only
    /// signing in again fixes it.
    SignIn,
    /// The server could not be reached (offline, a timeout, a name that
    /// doesn't resolve): trying again later may be all it needs.
    Unreachable,
    /// Anything else.
    Other,
}

/// What the stored sync error `message` says went wrong. The message is
/// the top of the error chain only (`SyncService` records `{error}`), so
/// this goes by the sentences Zmail's own adapters lead with.
pub fn sync_failure(message: &str) -> SyncFailure {
    if zmail_core::reauth::ReauthReason::of_message(message).is_some()
        || crate::check::refused_text(message)
    {
        return SyncFailure::SignIn;
    }
    let text = message.to_ascii_lowercase();
    // A Proton session that has ended, or was never kept.
    if text.contains("proton session")
        && (text.contains("sign in again") || text.contains("no stored"))
    {
        return SyncFailure::SignIn;
    }
    // The JMAP adapter words a refused session and an unreachable server
    // the same way ("failed to connect to the JMAP endpoint"), so it is
    // not counted here.
    let unreachable = [
        "timed out while connecting",
        "timed out while establishing",
        "failed to lookup address",
        "dns error",
        "connection refused",
        "network is unreachable",
        "no route to host",
        "connection reset",
        "failed to connect to the smtp server",
    ]
    .iter()
    .any(|needle| text.contains(needle))
        || (text.starts_with("failed to connect to ") && !text.contains("jmap endpoint"));
    if unreachable {
        SyncFailure::Unreachable
    } else {
        SyncFailure::Other
    }
}

/// What kind of failure a conversation's message body download hit, for
/// what the reader's banner says (#718): each points the user at what can
/// fix it. The error's own words are logged and, for a key failure, in the
/// account's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadFailure {
    /// The account's keys did not unlock (Proton): the account's status
    /// names the key and why.
    Keys,
    /// The server could not be reached, or the connection dropped.
    Unreachable,
    /// The server refused the sign-in, or the saved one has ended.
    SignIn,
    /// Anything else.
    Other,
}

/// What kind of failure a body download's `error` is: by its type where
/// the error says (a Proton key, network or session error; a
/// [`ReauthRequired`](zmail_core::reauth::ReauthRequired); a connection
/// the operating system refused, reset or timed out), otherwise by what
/// each error in its chain says, as [`sync_failure`] reads a stored
/// error.
pub fn download_failure(error: &anyhow::Error) -> DownloadFailure {
    #[cfg(feature = "proton")]
    if let Some(kind) = zmail_proton::failure_kind(error) {
        return match kind {
            zmail_proton::FailureKind::Keys => DownloadFailure::Keys,
            zmail_proton::FailureKind::Unreachable => DownloadFailure::Unreachable,
            zmail_proton::FailureKind::SignIn => DownloadFailure::SignIn,
        };
    }
    if error
        .chain()
        .any(|cause| cause.is::<zmail_core::reauth::ReauthRequired>())
    {
        return DownloadFailure::SignIn;
    }
    let unreachable = |kind: std::io::ErrorKind| {
        use std::io::ErrorKind::*;
        matches!(
            kind,
            ConnectionRefused
                | ConnectionReset
                | ConnectionAborted
                | NotConnected
                | BrokenPipe
                | TimedOut
                | HostUnreachable
                | NetworkUnreachable
                | NetworkDown
        )
    };
    if error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| unreachable(io.kind()))
    }) {
        return DownloadFailure::Unreachable;
    }
    error
        .chain()
        .find_map(|cause| match sync_failure(&cause.to_string()) {
            SyncFailure::SignIn => Some(DownloadFailure::SignIn),
            SyncFailure::Unreachable => Some(DownloadFailure::Unreachable),
            SyncFailure::Other => None,
        })
        .unwrap_or(DownloadFailure::Other)
}

/// The incoming server's host name, from a stored account's endpoint (an
/// IMAP or JMAP URL), for "Can't reach imap.example.com".
pub fn server_host(endpoint: &str) -> Option<String> {
    // A bare `host:port` parses as a URL whose scheme is the host.
    let host = |text: &str| {
        url::Url::parse(text)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
    };
    host(endpoint).or_else(|| host(&format!("imaps://{endpoint}")))
}

/// The plain sentence for a server that couldn't be reached.
pub fn unreachable_sentence(host: Option<&str>) -> String {
    let server = host.unwrap_or("the mail server");
    format!(
        "Can't reach {server}. Check that this computer is online. Zmail keeps trying on its own, or you can try again now."
    )
}

// ---------------------------------------------------------------------------
// Removing and signing in again
// ---------------------------------------------------------------------------

/// What removing `name` deletes, for the confirmation.
pub fn removal_description(name: &str) -> String {
    format!(
        "This deletes {name}'s local data from this computer: its downloaded mail, attachments and search index, and its password and sign-in tokens in the system keychain. Mail on the server is not touched, and adding the account again downloads it again."
    )
}

/// The unsent mail and drafts that go with the account, which exist only
/// on this computer.
pub fn removal_lines(impact: &AccountRemovalImpact) -> Vec<String> {
    let mut lines = Vec::new();
    if impact.unsent_messages > 0 {
        lines.push(format!(
            "{} in the Outbox will be deleted without being sent.",
            count_noun(impact.unsent_messages, "unsent message", "unsent messages")
        ));
    }
    if impact.drafts > 0 {
        lines.push(format!(
            "{} will be deleted.",
            count_noun(impact.drafts, "draft", "drafts")
        ));
    }
    lines
}

/// Why an account can't be removed right now, if it can't.
pub fn removal_blocker(impact: &AccountRemovalImpact) -> Option<String> {
    if impact.sending_messages > 0 {
        return Some(
            "A message from this account is being sent. Try again once it has gone.".to_owned(),
        );
    }
    None
}

/// Why removing an account failed.
#[derive(Debug)]
pub enum RemoveError {
    /// The local data couldn't be deleted; nothing was removed.
    LocalData(anyhow::Error),
    /// The local data is gone, but some keychain entries remain.
    Keychain(anyhow::Error),
}

/// Removes an account from this computer: its local data, then every
/// keychain secret it has, a Proton account's session too. The mail on
/// the server is untouched.
///
/// A Proton account's session is also signed out on Proton's side, so
/// its refresh token stops working wherever a copy may be (a keychain
/// entry that could not be deleted, a backup). That runs in the
/// background through `sync_service` and is best effort: removing an
/// account never waits for the network and works offline, and without a
/// sync service the session is only forgotten here.
pub fn remove_account(
    store: &LocalStore,
    secrets: &dyn SecretStore,
    sync_service: Option<&SyncService>,
    account_id: i64,
) -> Result<(), RemoveError> {
    // Read before the keychain entries go: signing out needs them when
    // Zmail has no open session for the account.
    let proton_session = sync_service
        .filter(|_| {
            store
                .sync_target(account_id)
                .ok()
                .flatten()
                .is_some_and(|target| target.protocol == ProtocolKind::Proton)
        })
        .map(|sync_service| {
            let read = |slot| secrets.get_account_secret_from_slot(account_id, slot).ok();
            (
                sync_service,
                // The UID names the session and is not secret; the
                // refresh token stays in its wiping buffer.
                read(SecretSlot::ProtonUid).map(|uid| uid.as_str().to_owned()),
                read(SecretSlot::ProtonRefreshToken),
            )
        });
    store
        .delete_account(account_id)
        .map_err(RemoveError::LocalData)?;
    // Every slot there is (`SecretSlot::ALL`), in this store only.
    let forgot = secrets.clear_account_secrets(account_id);
    if let Some((sync_service, uid, refresh_token)) = proton_session {
        sync_service.sign_out_proton_session(account_id, uid, refresh_token);
    }
    forgot.map_err(RemoveError::Keychain)
}

/// The OAuth2 client to sign an account in again with: the stored client
/// configuration with its secret from the keychain, and its provider.
/// Only the provider presets (Gmail, Microsoft 365) can start again; a
/// custom OAuth service is removed and added again.
pub fn reauthorization_client(
    store: &LocalStore,
    secrets: &dyn SecretStore,
    account_id: i64,
) -> Result<(zmail_auth::OAuth2Preset, zmail_auth::OAuth2Client), &'static str> {
    let config = store
        .sync_target(account_id)
        .ok()
        .flatten()
        .and_then(|target| target.oauth2);
    let Some((preset, config)) = config.and_then(|config| {
        zmail_auth::OAuth2Preset::for_token_endpoint(&config.token_endpoint)
            .map(|preset| (preset, config))
    }) else {
        return Err(
            "This account signs in through a custom OAuth service, so Zmail cannot start its sign-in again. Remove the account and add it again.",
        );
    };
    // Moved, still in its wiping buffer, into the client for the sign-in.
    let client_secret = secrets
        .get_account_secret_from_slot(account_id, SecretSlot::ClientSecret)
        .ok();
    let client = preset.client(
        config.client_id,
        client_secret,
        zmail_auth::DEFAULT_REDIRECT_PORT,
    );
    Ok((preset, client))
}

/// Keeps a new OAuth2 grant for an account signed in again, then syncs it,
/// with the messages refused for the old sign-in sent again. On failure
/// the account's sync status says so.
pub fn finish_reauthorization(
    store: &LocalStore,
    secrets: &dyn SecretStore,
    sync_service: &SyncService,
    account_id: i64,
    client: &zmail_auth::OAuth2Client,
    tokens: Result<zmail_auth::TokenSet>,
) {
    let result = tokens.and_then(|tokens| {
        zmail_sync::persist_oauth2_grant(store, secrets, account_id, client, &tokens)
    });
    match result {
        Ok(()) => {
            let _ = sync_service.sync_account(account_id);
            let _ = sync_service.sync_watchers();
            // Messages refused for the old sign-in go now.
            let _ = sync_service.retry_refused_sends(account_id);
        }
        Err(error) => {
            let _ = store.record_sync_failure(
                account_id,
                "Browser authorization failed",
                error.to_string(),
            );
        }
    }
}

/// Saves a new password for a password account and syncs it again, with
/// any messages its server refused retried.
pub fn save_password(
    secrets: &dyn SecretStore,
    sync_service: &SyncService,
    account_id: i64,
    password: &str,
) -> Result<()> {
    secrets.set_account_secret(account_id, password)?;
    let _ = sync_service.sync_account(account_id);
    let _ = sync_service.sync_watchers();
    let _ = sync_service.retry_refused_sends(account_id);
    Ok(())
}

/// How an account signs in, as Settings words it.
pub fn auth_label(auth: AuthKind) -> &'static str {
    match auth {
        AuthKind::Password => "Password",
        AuthKind::OAuth2 => "OAuth2",
        AuthKind::ProtonSession => "Proton sign-in",
    }
}

/// The cache budgets offered, in MiB; `None` is no limit.
pub const CACHE_BUDGETS: [Option<u64>; 7] = [
    None,
    Some(250),
    Some(500),
    Some(1024),
    Some(2 * 1024),
    Some(5 * 1024),
    Some(10 * 1024),
];

/// The budgets a picker lists: [`CACHE_BUDGETS`], plus the saved one when
/// it is not among them.
pub fn budget_options(saved_mb: Option<u64>) -> Vec<Option<u64>> {
    let mut options = CACHE_BUDGETS.to_vec();
    if !options.contains(&saved_mb) {
        options.push(saved_mb);
        options.sort_by_key(|budget| budget.unwrap_or(0));
    }
    options
}

/// How a cache budget reads in the picker.
pub fn budget_label(budget_mb: Option<u64>) -> String {
    match budget_mb {
        None => "No limit".to_owned(),
        Some(mb) if mb >= 1024 && mb % 1024 == 0 => format!("{} GB", mb / 1024),
        Some(mb) => format!("{mb} MB"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zmail_core::{AuthKind, CachePolicySummary, NewAccount, NewIdentity, ProtocolKind};
    use zmail_security::{InMemorySecretStore, SecretSlot, SecretStore};
    use zmail_store::{AccountRemovalImpact, LocalStore};

    use super::{
        Backfill, CACHE_BUDGETS, Stretch, backfill, budget_label, budget_options,
        read_sync_progress, removal_blocker, removal_description, removal_lines, remove_account,
    };

    fn account() -> NewAccount {
        NewAccount {
            display_name: "jane@example.test".to_owned(),
            protocol: ProtocolKind::Imap,
            auth: AuthKind::Password,
            endpoint: "imaps://imap.example.test:993".to_owned(),
            username: "jane@example.test".to_owned(),
            cache_policy: CachePolicySummary::performance_first(),
            outgoing: None,
            identities: vec![NewIdentity {
                display_name: "Jane".to_owned(),
                email_address: "jane@example.test".to_owned(),
                signature: String::new(),
                is_primary: true,
            }],
        }
    }

    #[test]
    fn sync_failures_are_told_apart_by_what_the_adapters_say() {
        use super::{SyncFailure, server_host, sync_failure, unreachable_sentence};
        let expired = zmail_core::reauth::ReauthRequired::new(
            zmail_core::reauth::ReauthReason::GrantExpired,
            "invalid_grant",
        );
        for message in [
            expired.to_string(),
            "IMAP authentication failed".to_owned(),
            "the Proton session for account 3 has ended; sign in again".to_owned(),
            "no stored Proton session for account 3".to_owned(),
        ] {
            assert_eq!(sync_failure(&message), SyncFailure::SignIn, "{message}");
        }
        for message in [
            "timed out while connecting to the IMAP server",
            "timed out while establishing IMAP TLS",
            "failed to connect to imap.example.test:993",
            "failed to connect to the SMTP server using implicit TLS",
        ] {
            assert_eq!(sync_failure(message), SyncFailure::Unreachable, "{message}");
        }
        for message in [
            // A refused JMAP session and an unreachable one read the same.
            "failed to connect to the JMAP endpoint https://jmap.example.test/",
            "failed to list IMAP mailboxes",
            "",
        ] {
            assert_eq!(sync_failure(message), SyncFailure::Other, "{message}");
        }
        assert_eq!(
            server_host("imaps://imap.example.test:993").as_deref(),
            Some("imap.example.test")
        );
        assert_eq!(
            server_host("https://api.fastmail.com/jmap/session").as_deref(),
            Some("api.fastmail.com")
        );
        assert_eq!(
            server_host("imap1.mail.zmail.dev:993").as_deref(),
            Some("imap1.mail.zmail.dev")
        );
        assert!(
            unreachable_sentence(Some("imap.example.test"))
                .starts_with("Can't reach imap.example.test.")
        );
    }

    /// #718: a body download's failure is told apart by the error's type
    /// first, then by what each error in its chain says.
    #[test]
    fn download_failures_are_told_apart() {
        use super::{DownloadFailure, download_failure};
        let wrapped = |error: anyhow::Error| error.context("the hydration worker failed");
        let expired = zmail_core::reauth::ReauthRequired::new(
            zmail_core::reauth::ReauthReason::GrantExpired,
            "invalid_grant",
        );
        assert_eq!(
            download_failure(&wrapped(anyhow::Error::new(expired))),
            DownloadFailure::SignIn
        );
        assert_eq!(
            download_failure(&wrapped(anyhow::anyhow!("IMAP authentication failed"))),
            DownloadFailure::SignIn
        );
        assert_eq!(
            download_failure(&wrapped(anyhow::anyhow!(
                "the Proton session for account 3 has ended; sign in again"
            ))),
            DownloadFailure::SignIn
        );
        let refused = std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
        assert_eq!(
            download_failure(&wrapped(
                anyhow::Error::new(refused).context("fetching the bodies")
            )),
            DownloadFailure::Unreachable
        );
        assert_eq!(
            download_failure(&wrapped(anyhow::anyhow!(
                "timed out while connecting to the IMAP server"
            ))),
            DownloadFailure::Unreachable
        );
        assert_eq!(
            download_failure(&wrapped(anyhow::anyhow!("thread 7 does not exist"))),
            DownloadFailure::Other
        );
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(
            download_failure(&anyhow::Error::new(denied)),
            DownloadFailure::Other
        );
    }

    #[test]
    fn budgets_read_in_megabytes_and_gigabytes() {
        assert_eq!(budget_label(None), "No limit");
        assert_eq!(budget_label(Some(250)), "250 MB");
        assert_eq!(budget_label(Some(2048)), "2 GB");
        assert_eq!(budget_label(Some(1500)), "1500 MB");
        assert_eq!(budget_options(Some(300)).len(), CACHE_BUDGETS.len() + 1);
        assert_eq!(budget_options(Some(500)).len(), CACHE_BUDGETS.len());
    }

    #[test]
    fn the_confirmation_lists_unsent_mail_and_drafts() {
        let impact = AccountRemovalImpact {
            unsent_messages: 2,
            sending_messages: 0,
            drafts: 1,
        };
        assert_eq!(
            removal_lines(&impact),
            [
                "2 unsent messages in the Outbox will be deleted without being sent.",
                "1 draft will be deleted.",
            ]
        );
        assert_eq!(removal_blocker(&impact), None);
        assert!(
            removal_blocker(&AccountRemovalImpact {
                sending_messages: 1,
                ..impact
            })
            .is_some()
        );
        assert!(removal_lines(&AccountRemovalImpact::default()).is_empty());
        let description = removal_description("Work");
        assert!(description.contains("Mail on the server is not touched"));
        assert!(description.contains("keychain"));
    }

    /// Removing a Proton account hands its session to the sync service
    /// to sign out and never waits for it: with no Proton connection (or
    /// no network) the account and its keychain entries still go.
    #[test]
    fn removing_a_proton_account_does_not_wait_for_the_sign_out() {
        let store = Arc::new(LocalStore::open_ephemeral().expect("a store"));
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
        let account_id = store
            .insert_account(&NewAccount {
                protocol: ProtocolKind::Proton,
                auth: AuthKind::ProtonSession,
                ..account()
            })
            .expect("stored");
        let slots = [
            SecretSlot::ProtonUid,
            SecretSlot::ProtonRefreshToken,
            SecretSlot::ProtonKeyPass,
        ];
        for slot in slots {
            secrets
                .set_account_secret_in_slot(account_id, slot, "session")
                .expect("kept");
        }
        let runtime = zmail_sync::BackgroundRuntime::start(1).expect("a runtime");
        let sync_service =
            zmail_sync::SyncService::new(runtime.handle().clone(), store.clone(), secrets.clone());

        assert!(remove_account(&store, secrets.as_ref(), Some(&sync_service), account_id).is_ok());
        assert!(store.list_accounts().expect("accounts").is_empty());
        for slot in slots {
            assert!(
                secrets
                    .get_account_secret_from_slot(account_id, slot)
                    .is_err(),
                "{slot:?} is forgotten"
            );
        }
    }

    #[test]
    fn removing_an_account_forgets_its_secrets() {
        let store = LocalStore::open_ephemeral().expect("a store");
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
        let account_id = store.insert_account(&account()).expect("stored");
        secrets
            .set_account_secret(account_id, "app-password")
            .expect("kept");
        for slot in [SecretSlot::RefreshToken, SecretSlot::ProtonKeyPass] {
            secrets
                .set_account_secret_in_slot(account_id, slot, "token")
                .expect("kept");
        }
        assert!(read_sync_progress(&store, account_id).is_some());

        assert!(remove_account(&store, secrets.as_ref(), None, account_id).is_ok());
        assert!(store.list_accounts().expect("accounts").is_empty());
        assert!(secrets.get_account_secret(account_id).is_err());
        for slot in [SecretSlot::RefreshToken, SecretSlot::ProtonKeyPass] {
            assert!(
                secrets
                    .get_account_secret_from_slot(account_id, slot)
                    .is_err(),
                "{slot:?} is forgotten"
            );
        }
        assert!(read_sync_progress(&store, account_id).is_none());
    }
    #[test]
    fn a_stored_account_keeps_its_password_in_the_keychain_only() {
        let store = Arc::new(LocalStore::open_ephemeral().expect("a store"));
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
        let form = crate::form::AccountFormValues {
            name: "Jane".to_owned(),
            email: "jane@example.test".to_owned(),
            password: "app-password".to_owned(),
            imap_host: "imap.example.test".to_owned(),
            smtp_host: "smtp.example.test".to_owned(),
            ..crate::form::AccountFormValues::default()
        };
        let (account_id, message) =
            super::store_account(&store, &secrets, None, &form).expect("stored");
        assert_eq!(message, "jane@example.test added.");
        assert_eq!(
            secrets
                .get_account_secret(account_id)
                .expect("kept")
                .as_str(),
            "app-password"
        );
        let account = &store.list_accounts().expect("accounts")[0];
        assert_eq!(account.username, "jane@example.test");
    }

    #[test]
    fn a_new_account_never_inherits_secrets_left_under_its_id() {
        let store = Arc::new(LocalStore::open_ephemeral().expect("a store"));
        let secrets: Arc<dyn SecretStore> = InMemorySecretStore::shared();
        // What an earlier account with the first id left behind: its
        // removal's keychain delete failed, or another store sharing the
        // keychain has an account with that id.
        for slot in SecretSlot::ALL {
            secrets
                .set_account_secret_in_slot(1, slot, "someone else's")
                .expect("kept");
        }
        let form = crate::form::AccountFormValues {
            name: "Jane".to_owned(),
            email: "jane@example.test".to_owned(),
            password: "app-password".to_owned(),
            imap_host: "imap.example.test".to_owned(),
            smtp_host: "smtp.example.test".to_owned(),
            ..crate::form::AccountFormValues::default()
        };
        let (account_id, _) = super::store_account(&store, &secrets, None, &form).expect("stored");
        assert_eq!(account_id, 1, "the id is the one with secrets left over");
        assert_eq!(
            secrets
                .get_account_secret(account_id)
                .expect("kept")
                .as_str(),
            "app-password"
        );
        for slot in SecretSlot::ALL {
            if slot != SecretSlot::Password {
                assert!(
                    secrets
                        .get_account_secret_from_slot(account_id, slot)
                        .is_err(),
                    "{slot:?} is not inherited"
                );
            }
        }
    }

    #[test]
    fn an_authorized_account_keeps_its_grant() {
        let store = LocalStore::open_ephemeral().expect("a store");
        let secrets = InMemorySecretStore::shared();
        let form = crate::form::AccountFormValues {
            email: "jane@gmail.com".to_owned(),
            provider: Some(zmail_autodiscover::Provider::Google),
            use_oauth: true,
            oauth_client_id: "42-abc.apps.googleusercontent.com".to_owned(),
            oauth_client_secret: "GOCSPX-x".to_owned(),
            imap_host: "imap.gmail.com".to_owned(),
            smtp_host: "smtp.gmail.com".to_owned(),
            ..crate::form::AccountFormValues::default()
        };
        let tokens = zmail_auth::TokenSet {
            access_token: "access".to_owned().into(),
            refresh_token: Some("refresh".to_owned().into()),
            expires_in: Some(3600),
        };
        let (account_id, _) =
            super::store_authorized_account(&store, secrets.as_ref(), None, &form, &tokens)
                .expect("stored");
        assert_eq!(
            secrets
                .get_account_secret_from_slot(account_id, SecretSlot::RefreshToken)
                .expect("kept")
                .as_str(),
            "refresh"
        );
        // A password form can't be stored this way.
        let password = crate::form::AccountFormValues {
            use_oauth: false,
            password: "x".to_owned(),
            ..form
        };
        assert!(
            super::store_authorized_account(&store, secrets.as_ref(), None, &password, &tokens)
                .is_err()
        );
    }

    /// An account of `protocol` whose last sync stored `checkpoint`.
    fn summary(protocol: ProtocolKind, checkpoint: Option<&str>) -> zmail_core::AccountSummary {
        zmail_core::AccountSummary {
            id: 1,
            display_name: "Jane".to_owned(),
            protocol,
            endpoint: String::new(),
            username: "jane@example.test".to_owned(),
            identity_count: 1,
            cache_policy: CachePolicySummary::performance_first(),
            sync_status: zmail_core::SyncStatusSummary {
                checkpoint: checkpoint.map(str::to_owned),
                ..zmail_core::SyncStatusSummary::idle("")
            },
            color_override: None,
        }
    }

    #[test]
    fn backfill_labels_say_how_much_older_mail_is_left() {
        let pending = Backfill {
            fetched: 1_536,
            total: Some(85_000),
            complete: false,
            last_stretch: None,
        };
        assert_eq!(pending.remaining(), Some(83_464));
        assert_eq!(pending.label(), "83,464 of 85,000 messages still to fetch");
        let unknown = Backfill {
            total: None,
            ..pending
        };
        assert_eq!(unknown.remaining(), None);
        assert_eq!(unknown.label(), "1,536 fetched so far, more to come");
        let overtaken = Backfill {
            total: Some(1_000),
            ..pending
        };
        assert_eq!(overtaken.label(), "1,536 fetched so far, more to come");
        let complete = Backfill {
            complete: true,
            ..pending
        };
        assert_eq!(complete.remaining(), Some(0));
        assert_eq!(complete.label(), "All older mail fetched");
    }

    #[test]
    fn only_a_synced_proton_account_has_a_backfill() {
        assert_eq!(backfill(&summary(ProtocolKind::Imap, Some("42"))), None);
        assert_eq!(backfill(&summary(ProtocolKind::Proton, None)), None);
    }

    #[cfg(feature = "proton")]
    #[test]
    fn a_proton_backfill_is_read_from_the_checkpoint() {
        let pending = summary(
            ProtocolKind::Proton,
            Some(r#"{"event_id":"ev","backfill_end_id":"m9","listed":512,"total":2000}"#),
        );
        assert_eq!(
            backfill(&pending),
            Some(Backfill {
                fetched: 512,
                total: Some(2_000),
                complete: false,
                last_stretch: None,
            })
        );
        let complete = summary(
            ProtocolKind::Proton,
            Some(r#"{"event_id":"ev","listed":2000,"total":2000}"#),
        );
        assert_eq!(backfill(&complete).map(|fill| fill.complete), Some(true));
        // Zmail 0.17.0 and earlier stored the bare event ID: history complete.
        let legacy = summary(ProtocolKind::Proton, Some("ACXDmTaBub14w=="));
        assert_eq!(backfill(&legacy).map(|fill| fill.complete), Some(true));
    }

    // Issue #478: the details say what the last stretch of older mail cost.
    #[cfg(feature = "proton")]
    #[test]
    fn a_proton_backfill_reads_the_last_stretch_cost() {
        let checkpoint = r#"{"event_id":"ev","backfill_end_id":"m9","listed":5080,"total":85000,
            "stretch":{"messages":1016,"total_ms":16600,
            "events":{"requests":1,"ms":300},
            "lookups":{"requests":4,"rate_limited":1,"ms":12500,"waited_ms":12000},
            "pages":{"requests":8,"ms":3300},
            "write_ms":200,"ended_at_ms":1800000000000,"since_previous_ms":1700}}"#;
        let fill = backfill(&summary(ProtocolKind::Proton, Some(checkpoint))).expect("backfill");
        let stretch = fill.last_stretch.expect("the last stretch");
        assert_eq!(
            stretch.label(),
            "1,016 messages in 16.6 s, writing 0.2 s; about 3,331 a minute"
        );
        assert_eq!(
            stretch.requests_label(),
            "13 in 16.1 s: events 0.3 s, addresses and labels 12.5 s, 8 pages 3.3 s; \
             1 rate limited, 12.0 s waiting to retry"
        );
        let first = Stretch {
            per_minute: None,
            rate_limited: 0,
            waited_ms: 0,
            ..stretch
        };
        assert_eq!(first.label(), "1,016 messages in 16.6 s, writing 0.2 s");
        assert!(first.requests_label().ends_with("; none rate limited"));

        // Once the history is complete there is no stretch to show.
        let done = checkpoint.replace(r#""backfill_end_id":"m9","#, "");
        let fill = backfill(&summary(ProtocolKind::Proton, Some(&done))).expect("backfill");
        assert!(fill.complete);
        assert_eq!(fill.last_stretch, None);
    }
}
