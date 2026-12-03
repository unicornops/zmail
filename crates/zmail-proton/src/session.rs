//! Proton sessions kept alive for each account.
//!
//! Bridge keeps one API client per user for as long as the user is
//! connected, and writes every rotated refresh token to its vault
//! (`internal/user`). Zmail does the same: [`ProtonSessions`] holds one
//! [`Client`] per account on one shared [`Manager`], resumes it from the
//! keychain the first time the account syncs, and writes each new refresh
//! token back to the keychain before the request that caused the refresh
//! carries on. A refresh token is single-use, so losing a rotated one would
//! sign the account out. A token that could not be written is kept in
//! memory and reported ([`ProtonSession::save_refresh_token`]), so the
//! account's sync status says so instead of the next start signing the
//! account out without a word.
//!
//! Removing an account signs its session out on Proton's side
//! ([`ProtonSessions::sign_out`]), best effort: the refresh token is
//! worthless afterwards, wherever a copy of it may be.
//!
//! Signing in to an account again replaces its session
//! ([`ProtonSessions::replace`]): the old one stops writing to the
//! keychain and is signed out before the new one is stored, so a refresh
//! of the old session during the swap cannot leave its token beside the
//! new UID.
//!
//! Each account's session has a lock of its own, held while it is
//! resumed, replaced or dropped, so one account's slow sign-in or
//! sign-out never holds up another account's sync (#649).
//!
//! What the last unlock of the account's keys found is kept with the
//! session ([`ProtonSession::key_warning`]): a user key or an address key
//! that did not unlock is said in the account's sync report, naming the
//! key and why, until the keys unlock again (#704). The first sync of a
//! session unlocks the keys if nothing has yet
//! ([`ProtonSession::check_keys`]), so the report says so before mail is
//! opened or sent.
//!
//! When an event says an address changed (its keys, say), that address's
//! keys alone are unlocked again with the user keys already unlocked
//! ([`ProtonSession::addresses_changed`], #718), and the key warning
//! follows: a key fixed on Proton's side leaves the account's status, and
//! one that stopped unlocking joins it, without signing in again.

use std::{
    collections::{BTreeSet, HashMap},
    fmt,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use tokio::sync::Mutex;
use zeroize::Zeroizing;
use zmail_proton_api::{
    Address, AddressUnlock, Auth, Client, ClientConfig, Error, KeyUnlockError, Manager,
    SaltedKeyPass, UnlockedAccount,
};
use zmail_security::{SecretSlot, SecretStore};

/// A connected Proton account: its API client and salted key password.
pub struct ProtonSession {
    client: Client,
    key_pass: SaltedKeyPass,
    signed_out: Arc<AtomicBool>,
    /// Where rotated refresh tokens are written.
    tokens: Arc<RefreshTokenSlot>,
    /// Recipients whose contact card did not verify at the last send.
    contact_warnings: ContactWarnings,
    /// The unlocked user and address keys, unlocked on first use and kept
    /// in memory only for the session's lifetime (zeroized on drop). An
    /// address that changes has its keys unlocked again
    /// ([`Self::addresses_changed`]). The lock is held while they unlock,
    /// so they are never unlocked twice at once.
    keys: Mutex<Option<Arc<UnlockedAccount>>>,
    /// What the last attempt to unlock `keys` found.
    key_status: KeyStatus,
}

impl ProtonSession {
    /// The session's API client.
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// The salted key password that unlocks the account's keys.
    pub fn key_pass(&self) -> &SaltedKeyPass {
        &self.key_pass
    }

    /// The account's unlocked keys, unlocking them the first time.
    ///
    /// Unlocking is local CPU work (bcrypt was done at sign-in; this is
    /// the OpenPGP unlock and key checks), so it runs off the async
    /// workers. What the unlock finds is kept for the account's sync
    /// report ([`Self::key_warning`]): a failed unlock is tried again the
    /// next time the keys are needed, and the report follows.
    pub async fn unlocked_keys(&self) -> Result<Arc<UnlockedAccount>> {
        let mut keys = self.keys.lock().await;
        if let Some(account) = keys.as_ref() {
            return Ok(account.clone());
        }
        let user = self.client.get_user().await?;
        let addresses = self.client.get_addresses().await?;
        let emails = address_emails(&addresses);
        let key_pass = self.key_pass.clone();
        let unlocked = tokio::task::spawn_blocking(move || {
            zmail_proton_api::unlock(&user, &addresses, &key_pass)
        })
        .await
        .context("the key unlock task stopped")?;
        // Only the unlock itself is a key failure: a request that failed
        // above says nothing about the keys.
        self.key_status.record(match &unlocked {
            Ok(account) => address_keys_warning(&account.address_failures, &emails),
            Err(error) => Some(user_keys_warning(error)),
        });
        let account = Arc::new(unlocked?);
        *keys = Some(account.clone());
        Ok(account)
    }

    /// Unlocks again the keys of the addresses an event changed (#718),
    /// by address ID; `addresses` are the account's addresses as Proton
    /// has them now. Only those addresses' keys are unlocked, with the
    /// user keys already unlocked; the rest stay as they are. An address
    /// no longer in `addresses` was deleted, and its keys go.
    ///
    /// The key warning follows ([`Self::key_warning`]): an address whose
    /// keys unlock now leaves it, and one whose keys stopped unlocking
    /// joins it, so the account's status says so at the sync that read the
    /// event. Keys not unlocked yet this session are left to their first
    /// use; keys whose last unlock failed (no user key or no address
    /// unlocked) are unlocked again in full, as there are no user keys to
    /// unlock the address with.
    ///
    /// The unlock is local CPU work and runs off the async workers.
    pub async fn addresses_changed(&self, changed: &BTreeSet<String>, addresses: &[Address]) {
        if changed.is_empty() {
            return;
        }
        let mut keys = self.keys.lock().await;
        let Some(account) = keys.clone() else {
            drop(keys);
            if self.key_status.tried() {
                // Recorded in the key status when it is a key failure; a
                // request that fails leaves the keys to their next use.
                let _ = self.unlocked_keys().await;
            }
            return;
        };
        let to_unlock: Vec<Address> = addresses
            .iter()
            .filter(|address| changed.contains(&address.id))
            .cloned()
            .collect();
        let user = account.user.clone();
        let key_pass = self.key_pass.clone();
        let Ok(unlocked) = tokio::task::spawn_blocking(move || {
            to_unlock
                .iter()
                .map(|address| {
                    let unlock = zmail_proton_api::unlock_address(address, &user, &key_pass);
                    (address.id.clone(), unlock)
                })
                .collect::<Vec<_>>()
        })
        .await
        else {
            // The task stopped: the keys stay as they were.
            return;
        };

        let mut address_keys = account.addresses.clone();
        let mut address_failures = account.address_failures.clone();
        for id in changed {
            address_keys.remove(id);
            address_failures.remove(id);
        }
        for (id, unlock) in unlocked {
            match unlock {
                AddressUnlock::Unlocked(keyring) => {
                    address_keys.insert(id, Arc::new(keyring));
                }
                AddressUnlock::Failed(failure) => {
                    address_failures.insert(id, failure);
                }
                AddressUnlock::NoKeys => {}
            }
        }
        if address_keys.is_empty() {
            // As a full unlock would: no address unlocks, so nothing can be
            // read or sent, and the next use of the keys tries them all.
            let first = addresses
                .iter()
                .find_map(|address| address_failures.get(&address.id).cloned());
            self.key_status.record(Some(user_keys_warning(
                &zmail_proton_api::no_address_unlocked(first),
            )));
            *keys = None;
            return;
        }
        self.key_status.record(address_keys_warning(
            &address_failures,
            &address_emails(addresses),
        ));
        *keys = Some(Arc::new(UnlockedAccount {
            user: account.user.clone(),
            addresses: address_keys,
            address_failures,
        }));
    }

    /// Unlocks the keys if no unlock has been tried this session, so the
    /// account's sync report can say whether they unlock before mail is
    /// opened or sent. A key that does not unlock is in
    /// [`Self::key_warning`]; a request that fails leaves the keys to the
    /// next sync or the next use.
    pub async fn check_keys(&self) {
        if !self.key_status.tried() {
            // Recorded in the key status when it is a key failure; any
            // other error is tried again by the next sync.
            let _ = self.unlocked_keys().await;
        }
    }

    /// What to tell the user about keys that did not unlock the last time
    /// they were unlocked, for the account's sync report, naming each key
    /// and why (#704). Never secret material: a key is named by its
    /// fingerprint or Proton key ID. `None` when they unlocked, or have
    /// not been tried.
    pub fn key_warning(&self) -> Option<String> {
        self.key_status.report()
    }

    /// Whether [`Self::key_warning`] has changed since the sync report
    /// last read it: an unlock while opening or sending mail found a key
    /// failure, or the keys unlocked again. The account's status is then
    /// out of date until its next sync.
    pub fn key_warning_changed(&self) -> bool {
        self.key_status.changed()
    }

    /// Whether Proton rejected the session's refresh token, so the user
    /// has to sign in again.
    pub fn is_signed_out(&self) -> bool {
        self.signed_out.load(Ordering::SeqCst)
    }

    /// The contact-card warnings of this session's sends.
    pub(crate) fn contact_warnings(&self) -> &ContactWarnings {
        &self.contact_warnings
    }

    /// What to tell the user about contacts whose card did not verify
    /// when mail was sent to them, for the account's sync report: the
    /// mail went out, and the contacts should be checked in the Proton
    /// Mail web app. `None` when there is nothing to say.
    pub fn contact_warning(&self) -> Option<String> {
        self.contact_warnings.message()
    }

    /// Makes sure the session's newest refresh token is in the keychain.
    ///
    /// A refresh writes the new token at once. When that write failed (a
    /// locked or unavailable keychain), this tries again and, failing
    /// that, returns an error for the account's sync status: the session
    /// works while Zmail runs, but the keychain holds a token Proton no
    /// longer accepts, so the next start would have to sign in again.
    pub fn save_refresh_token(&self) -> Result<()> {
        self.tokens.save_unsaved().map_err(|error| {
            anyhow::anyhow!(
                "Zmail could not save the Proton session in the keychain ({error:#}). Mail still \
                 syncs while Zmail is open, but you will have to sign in again after restarting \
                 it unless the keychain starts working"
            )
        })
    }
}

/// The recipients whose Proton contact has a signed card that did not
/// verify the last time mail was sent to them, and was ignored because it
/// holds no send settings for them.
///
/// The mail went out; the user is told, once per contact, in the
/// account's sync report, to check the contact in the Proton Mail web app.
/// A later send to the same address that finds nothing wrong takes it off
/// the list. Kept in memory for the session only.
#[derive(Debug, Default)]
pub(crate) struct ContactWarnings(StdMutex<BTreeSet<String>>);

impl ContactWarnings {
    /// The most addresses the report names; the rest are counted.
    const NAMED: usize = 3;

    fn set(&self) -> std::sync::MutexGuard<'_, BTreeSet<String>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Records the outcome of looking up `recipient`'s contact at a send.
    pub(crate) fn record(&self, recipient: &str, card_unverified: bool) {
        let recipient = recipient.trim().to_lowercase();
        if card_unverified {
            self.set().insert(recipient);
        } else {
            self.set().remove(&recipient);
        }
    }

    /// What to tell the user, if any contact needs checking.
    pub(crate) fn message(&self) -> Option<String> {
        let set = self.set();
        let mut names: Vec<&str> = set.iter().take(Self::NAMED).map(String::as_str).collect();
        let (contacts, cards, them) = match set.len() {
            0 => return None,
            1 => ("contact", "its contact card", "it"),
            _ => ("contacts", "their contact cards", "them"),
        };
        let more;
        if set.len() > Self::NAMED {
            more = format!("{} more", set.len() - Self::NAMED);
            names.push(&more);
        }
        let list = match names.as_slice() {
            [one] => (*one).to_owned(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
            [] => return None,
        };
        Some(format!(
            "Check the {contacts} for {list} in the Proton Mail web app: Zmail could not verify \
             {cards} when sending and ignored {them}"
        ))
    }
}

/// What the last attempt to unlock a session's keys found (#704).
#[derive(Debug, Default)]
struct KeyStatus(StdMutex<KeyState>);

#[derive(Debug, Default)]
struct KeyState {
    /// An unlock has been tried this session.
    tried: bool,
    /// What to tell the user, when a key did not unlock.
    warning: Option<String>,
    /// `warning` changed since the sync report last read it.
    changed: bool,
}

impl KeyStatus {
    fn state(&self) -> std::sync::MutexGuard<'_, KeyState> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Records what an unlock found: `None` when every key unlocked.
    fn record(&self, warning: Option<String>) {
        let mut state = self.state();
        state.tried = true;
        if state.warning != warning {
            state.warning = warning;
            state.changed = true;
        }
    }

    fn tried(&self) -> bool {
        self.state().tried
    }

    /// The warning, for the sync report, which is then up to date.
    fn report(&self) -> Option<String> {
        let mut state = self.state();
        state.changed = false;
        state.warning.clone()
    }

    fn changed(&self) -> bool {
        self.state().changed
    }
}

/// Each address's email, by address ID, for the key warning.
fn address_emails(addresses: &[Address]) -> HashMap<String, String> {
    addresses
        .iter()
        .map(|address| (address.id.clone(), address.email.clone()))
        .collect()
}

/// The most addresses a key warning names; the rest are counted.
const NAMED_ADDRESSES: usize = 2;

/// What to say when the user keys did not unlock, or no address key did:
/// nothing can be read or sent.
fn user_keys_warning(error: &Error) -> String {
    format!("Zmail could not unlock this account's keys, so it cannot read or send mail: {error}")
}

/// What to say about the addresses whose keys did not unlock (by address
/// ID, with each address's email by ID), naming each key and why. `None`
/// when every address unlocked.
fn address_keys_warning(
    failures: &HashMap<String, KeyUnlockError>,
    emails: &HashMap<String, String>,
) -> Option<String> {
    let mut named: Vec<(&str, &KeyUnlockError)> = failures
        .iter()
        .map(|(id, failure)| {
            let email = emails.get(id).map_or("an address", String::as_str);
            (email, failure)
        })
        .collect();
    named.sort_by(|a, b| a.0.cmp(b.0));
    let (subject, them) = match named.as_slice() {
        [] => return None,
        [(email, _)] => ((*email).to_owned(), ("its", "it")),
        _ => (format!("{} addresses", named.len()), ("their", "them")),
    };
    let reasons: Vec<String> = match named.as_slice() {
        [(_, failure)] => vec![failure.to_string()],
        _ => named
            .iter()
            .take(NAMED_ADDRESSES)
            .map(|(email, failure)| format!("{email}: {failure}"))
            .chain(
                (named.len() > NAMED_ADDRESSES)
                    .then(|| format!("and {} more", named.len() - NAMED_ADDRESSES)),
            )
            .collect(),
    };
    Some(format!(
        "Zmail could not unlock the keys of {subject}, so {} mail cannot be read and Zmail \
         cannot send from {}: {}",
        them.0,
        them.1,
        reasons.join("; ")
    ))
}

/// The keychain slot a session's rotated refresh tokens go to.
struct RefreshTokenSlot {
    secrets: Arc<dyn SecretStore>,
    account_id: i64,
    /// The newest token, while the keychain does not hold it.
    unsaved: StdMutex<Option<Zeroizing<String>>>,
    /// Set when the session is signed out for good (the account was
    /// removed): nothing more is written.
    closed: AtomicBool,
}

impl RefreshTokenSlot {
    fn new(secrets: Arc<dyn SecretStore>, account_id: i64) -> Self {
        Self {
            secrets,
            account_id,
            unsaved: StdMutex::new(None),
            closed: AtomicBool::new(false),
        }
    }

    fn unsaved(&self) -> std::sync::MutexGuard<'_, Option<Zeroizing<String>>> {
        self.unsaved
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Writes a rotated token, remembering it if the write fails.
    ///
    /// The slot is checked for being closed while its lock is held, and
    /// the lock is held through the write, so once [`Self::close`] and
    /// [`Self::settle`] have returned nothing more is written.
    fn save(&self, refresh_token: &str) {
        let mut unsaved = self.unsaved();
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        *unsaved = write_refresh_token(self.secrets.as_ref(), self.account_id, refresh_token)
            .is_err()
            .then(|| Zeroizing::new(refresh_token.to_owned()));
    }

    /// Writes the remembered token, if a write failed earlier.
    fn save_unsaved(&self) -> Result<()> {
        let mut unsaved = self.unsaved();
        if self.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        if let Some(refresh_token) = unsaved.as_ref() {
            write_refresh_token(self.secrets.as_ref(), self.account_id, refresh_token)?;
            *unsaved = None;
        }
        Ok(())
    }

    /// Stops all writes from now on. A write already under way may still
    /// finish: [`Self::settle`] waits for it.
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    /// Waits for a write that started before [`Self::close`] to finish.
    fn settle(&self) {
        drop(self.unsaved());
    }
}

/// A stored session's UID and refresh token, read from the keychain
/// before an account's entries are deleted so the session can still be
/// signed out ([`ProtonSessions::sign_out`]).
pub struct StoredSession {
    uid: String,
    refresh_token: Zeroizing<String>,
}

impl StoredSession {
    /// A session from its UID and refresh token. The UID names the
    /// session (it is in `Debug` output) and is not secret.
    pub fn new(uid: String, refresh_token: Zeroizing<String>) -> Self {
        Self { uid, refresh_token }
    }
}

impl fmt::Debug for StoredSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredSession")
            .field("uid", &self.uid)
            .finish_non_exhaustive()
    }
}

/// How long signing a removed account's session out may take before it is
/// given up: it is best effort and must never hold anything up.
const SIGN_OUT_TIMEOUT: Duration = Duration::from_secs(20);

impl fmt::Debug for ProtonSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProtonSession")
            .field("uid", &self.client.uid())
            .field("signed_out", &self.is_signed_out())
            .finish_non_exhaustive()
    }
}

/// The Proton sessions of every account, on one shared [`Manager`].
pub struct ProtonSessions {
    manager: Manager,
    secrets: Arc<dyn SecretStore>,
    /// Each account's open session, behind a lock of its own. The map's
    /// lock is only held to find or add an account's entry, never across
    /// a request. Entries stay once added (an account id is never handed
    /// out twice by one store, and an entry is a few bytes), so two
    /// callers always share one account's lock.
    sessions: StdMutex<HashMap<i64, Arc<AccountSession>>>,
}

/// One account's open session, if any, and the lock that keeps two
/// resumes of it from spending the same single-use refresh token.
type AccountSession = Mutex<Option<Arc<ProtonSession>>>;

impl fmt::Debug for ProtonSessions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProtonSessions")
            .field("manager", &self.manager)
            .finish_non_exhaustive()
    }
}

impl ProtonSessions {
    /// Creates the registry with one API manager for `config`.
    pub fn new(config: ClientConfig, secrets: Arc<dyn SecretStore>) -> Result<Self> {
        Ok(Self {
            manager: Manager::new(config).context("failed to set up the Proton API client")?,
            secrets,
            sessions: StdMutex::new(HashMap::new()),
        })
    }

    /// The account's entry, added the first time it is asked for.
    fn account(&self, account_id: i64) -> Arc<AccountSession> {
        self.sessions
            .lock()
            .expect("the Proton sessions map should not be poisoned")
            .entry(account_id)
            .or_default()
            .clone()
    }

    /// The shared API manager.
    pub fn manager(&self) -> &Manager {
        &self.manager
    }

    /// Returns the account's session, resuming it from the keychain the
    /// first time (or after it was signed out elsewhere and signed in
    /// again).
    ///
    /// The account's lock is held while resuming, so two syncs of one
    /// account never spend the same single-use refresh token. Other
    /// accounts' sessions do not wait for it.
    pub async fn session(&self, account_id: i64) -> Result<Arc<ProtonSession>> {
        let account = self.account(account_id);
        let mut open = account.lock().await;
        if let Some(session) = open.as_ref() {
            if !session.is_signed_out() {
                return Ok(session.clone());
            }
            *open = None;
        }
        let session = Arc::new(self.resume(account_id).await?);
        *open = Some(session.clone());
        Ok(session)
    }

    /// Drops the account's session, for example when the account is
    /// removed. The keychain entries are the caller's to delete.
    pub async fn forget(&self, account_id: i64) {
        let open = self.account(account_id).lock().await.take();
        if let Some(session) = open {
            // Nothing of a forgotten session is written to the keychain:
            // the account's entries are gone, and its id may be used again.
            session.tokens.close();
        }
    }

    /// Signs a removed account's session out on Proton's side (`DELETE
    /// /auth/v4`) and drops it, so its refresh token stops working
    /// wherever a copy may be. Best effort: offline, or with a session
    /// Proton already ended, the session is only dropped.
    ///
    /// The session Zmail has open is used when there is one. Otherwise
    /// `stored`, read from the keychain before the account's entries were
    /// deleted, is resumed just to sign it out. Nothing is written to the
    /// keychain. Returns whether Proton confirmed the sign-out.
    pub async fn sign_out(&self, account_id: i64, stored: Option<StoredSession>) -> bool {
        let live = self.account(account_id).lock().await.take();
        self.end(live, move || stored).await
    }

    /// Replaces the account's session with a new sign-in (Sign In Again)
    /// while the old one may still be in use: `store` keeps the new
    /// session in the account's keychain slots.
    ///
    /// All of it happens under the account's lock, so no session of the
    /// account is resumed until `store` has finished. First the open
    /// session is dropped and stops writing refreshed tokens to the
    /// keychain: a refresh answered from now on is written nowhere. Then it
    /// is signed out on Proton's side, as [`Self::sign_out`] does (best
    /// effort, at most `SIGN_OUT_TIMEOUT`): the open session, or else the
    /// stored one. A refreshed token that was already being written when
    /// the writes stopped is waited for. Only then does `store` run, so the
    /// keychain ends up with the new UID and refresh token and nothing of
    /// the old session. Only this account's sessions wait for as long as
    /// the sign-out takes; other accounts' sessions resume and sync as
    /// usual.
    pub async fn replace<T>(
        &self,
        account_id: i64,
        store: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let account = self.account(account_id);
        let mut open = account.lock().await;
        let live = open.take();
        let secrets = self.secrets.clone();
        // Read only once the open session can write no more, so it is the
        // newest token the old session had.
        self.end(live, move || stored_session(secrets.as_ref(), account_id))
            .await;
        let stored = store.await;
        drop(open);
        stored
    }

    /// Ends a session being dropped: no more keychain writes, then a sign
    /// out on Proton's side, with the open session `live` when there is
    /// one, else with the session `stored` gives. Returns whether Proton
    /// confirmed the sign-out.
    async fn end(
        &self,
        live: Option<Arc<ProtonSession>>,
        stored: impl FnOnce() -> Option<StoredSession>,
    ) -> bool {
        let tokens = live.as_ref().map(|session| session.tokens.clone());
        if let Some(tokens) = &tokens {
            tokens.close();
        }
        let sign_out = async {
            if let Some(session) = live {
                let signed_out =
                    !session.is_signed_out() && session.client.auth_delete().await.is_ok();
                session.client.close();
                // A refresh being written when the slot closed is done
                // before anything else is read or written.
                session.tokens.settle();
                if signed_out {
                    return true;
                }
                // The open session may have been replaced by one resumed
                // from the keychain since; try the stored one too.
            }
            let Some(stored) = stored() else {
                return false;
            };
            let Ok((client, _)) = self
                .manager
                .new_client_with_refresh(&stored.uid, &stored.refresh_token)
                .await
            else {
                return false;
            };
            let signed_out = client.auth_delete().await.is_ok();
            client.close();
            signed_out
        };
        let signed_out = tokio::time::timeout(SIGN_OUT_TIMEOUT, sign_out)
            .await
            .unwrap_or(false);
        // Also when the sign-out ran out of time before it got that far.
        if let Some(tokens) = &tokens {
            tokens.settle();
        }
        signed_out
    }

    async fn resume(&self, account_id: i64) -> Result<ProtonSession> {
        let read = |slot: SecretSlot| {
            self.secrets
                .get_account_secret_from_slot(account_id, slot)
                .with_context(|| format!("no stored Proton session for account {account_id}"))
        };
        // Each is read into a buffer that wipes it when dropped (#474): the
        // spent refresh token at the end of this function, the key
        // password once copied into the `SaltedKeyPass`, which wipes its
        // own copy when the session ends.
        let uid = read(SecretSlot::ProtonUid)?;
        let refresh_token = read(SecretSlot::ProtonRefreshToken)?;
        let key_pass = SaltedKeyPass::from_secret(&read(SecretSlot::ProtonKeyPass)?);

        let (client, auth) = self
            .manager
            .new_client_with_refresh(&uid, &refresh_token)
            .await
            .map_err(|error| sign_in_error(account_id, error))?;
        store_refresh_token(self.secrets.as_ref(), account_id, &auth)?;

        let tokens = Arc::new(RefreshTokenSlot::new(self.secrets.clone(), account_id));
        let slot = tokens.clone();
        // A failed write leaves the old token in the keychain, which
        // Proton no longer accepts. The slot keeps the new one, and the
        // sync reports it (`ProtonSession::save_refresh_token`).
        client.add_auth_handler(move |auth| slot.save(&auth.refresh_token));
        let signed_out = Arc::new(AtomicBool::new(false));
        let flag = signed_out.clone();
        client.add_deauth_handler(move || flag.store(true, Ordering::SeqCst));

        Ok(ProtonSession {
            client,
            key_pass,
            signed_out,
            tokens,
            contact_warnings: ContactWarnings::default(),
            keys: Mutex::new(None),
            key_status: KeyStatus::default(),
        })
    }
}

/// Stores a new session after sign-in (onboarding): the session UID, its
/// refresh token and the salted key password. The login and mailbox
/// passwords are never stored.
pub fn store_new_session(
    secrets: &dyn SecretStore,
    account_id: i64,
    auth: &Auth,
    key_pass: &SaltedKeyPass,
) -> Result<()> {
    secrets.set_account_secret_in_slot(account_id, SecretSlot::ProtonUid, &auth.uid)?;
    store_refresh_token(secrets, account_id, auth)?;
    secrets.set_account_secret_in_slot(
        account_id,
        SecretSlot::ProtonKeyPass,
        &key_pass.to_secret_string(),
    )?;
    Ok(())
}

/// Removes the account's Proton secrets (sign-out or account removal).
pub fn delete_session(secrets: &dyn SecretStore, account_id: i64) -> Result<()> {
    for slot in [
        SecretSlot::ProtonUid,
        SecretSlot::ProtonRefreshToken,
        SecretSlot::ProtonKeyPass,
    ] {
        secrets.delete_account_secret_in_slot(account_id, slot)?;
    }
    Ok(())
}

/// Whether the account has a stored Proton session to resume.
pub fn has_session(secrets: &dyn SecretStore, account_id: i64) -> bool {
    secrets
        .get_account_secret_from_slot(account_id, SecretSlot::ProtonRefreshToken)
        .is_ok_and(|token| !token.is_empty())
}

/// The account's stored session, if the keychain holds its UID and
/// refresh token.
pub fn stored_session(secrets: &dyn SecretStore, account_id: i64) -> Option<StoredSession> {
    let read = |slot| {
        secrets
            .get_account_secret_from_slot(account_id, slot)
            .ok()
            .filter(|value| !value.is_empty())
    };
    Some(StoredSession::new(
        read(SecretSlot::ProtonUid)?.as_str().to_owned(),
        read(SecretSlot::ProtonRefreshToken)?,
    ))
}

fn store_refresh_token(secrets: &dyn SecretStore, account_id: i64, auth: &Auth) -> Result<()> {
    write_refresh_token(secrets, account_id, &auth.refresh_token)
}

fn write_refresh_token(
    secrets: &dyn SecretStore,
    account_id: i64,
    refresh_token: &str,
) -> Result<()> {
    secrets
        .set_account_secret_in_slot(account_id, SecretSlot::ProtonRefreshToken, refresh_token)
        .with_context(|| format!("failed to store the Proton session for account {account_id}"))
}

fn sign_in_error(account_id: i64, error: Error) -> anyhow::Error {
    match error {
        Error::RefreshTokenInvalid(_) | Error::Deauthenticated(_) => anyhow::Error::new(error)
            .context(format!(
                "the Proton session for account {account_id} has ended; sign in again"
            )),
        // A 400 or 422 on refresh also means the token is no longer valid.
        error if matches!(error.status(), Some(400 | 422)) => anyhow::Error::new(error).context(
            format!("the Proton session for account {account_id} has ended; sign in again"),
        ),
        error => anyhow::Error::new(error).context(format!(
            "failed to resume the Proton session for account {account_id}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use zmail_security::InMemorySecretStore;

    use super::*;

    fn auth(refresh_token: &str) -> Auth {
        Auth {
            uid: "uid-1".to_owned(),
            access_token: "access".to_owned().into(),
            refresh_token: refresh_token.to_owned().into(),
            ..Auth::default()
        }
    }

    #[test]
    fn stores_and_deletes_a_session_without_passwords() {
        let secrets = InMemorySecretStore::default();
        assert!(!has_session(&secrets, 7));
        store_new_session(
            &secrets,
            7,
            &auth("refresh-1"),
            &SaltedKeyPass::from_secret("salted-key-pass"),
        )
        .expect("stored");
        assert!(has_session(&secrets, 7));
        let read = |slot| {
            secrets
                .get_account_secret_from_slot(7, slot)
                .expect("slot")
                .as_str()
                .to_owned()
        };
        assert_eq!(read(SecretSlot::ProtonUid), "uid-1");
        assert_eq!(read(SecretSlot::ProtonRefreshToken), "refresh-1");
        assert_eq!(read(SecretSlot::ProtonKeyPass), "salted-key-pass");
        // No password, access token or OAuth2 slot is written.
        for slot in [
            SecretSlot::Password,
            SecretSlot::AccessToken,
            SecretSlot::RefreshToken,
        ] {
            assert!(secrets.get_account_secret_from_slot(7, slot).is_err());
        }

        store_refresh_token(&secrets, 7, &auth("refresh-2")).expect("rotated");
        assert_eq!(read(SecretSlot::ProtonRefreshToken), "refresh-2");

        delete_session(&secrets, 7).expect("deleted");
        assert!(!has_session(&secrets, 7));
        assert!(
            secrets
                .get_account_secret_from_slot(7, SecretSlot::ProtonKeyPass)
                .is_err()
        );
    }

    /// A keychain that can be made to refuse writes.
    #[derive(Default)]
    struct FlakySecrets {
        inner: InMemorySecretStore,
        refuse_writes: AtomicBool,
    }

    impl SecretStore for FlakySecrets {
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
            if self.refuse_writes.load(Ordering::SeqCst) {
                anyhow::bail!("the keychain is locked");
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

    /// A rotated refresh token the keychain refuses is kept and reported,
    /// then written once the keychain works again.
    #[test]
    fn a_refresh_token_the_keychain_refuses_is_reported_and_retried() {
        let secrets = Arc::new(FlakySecrets::default());
        let read = || {
            secrets
                .get_account_secret_from_slot(7, SecretSlot::ProtonRefreshToken)
                .ok()
                .map(|token| token.as_str().to_owned())
        };
        let slot = RefreshTokenSlot::new(secrets.clone(), 7);
        slot.save("refresh-1");
        assert_eq!(read().as_deref(), Some("refresh-1"));
        slot.save_unsaved().expect("nothing unsaved");

        secrets.refuse_writes.store(true, Ordering::SeqCst);
        slot.save("refresh-2");
        assert_eq!(read().as_deref(), Some("refresh-1"), "the write failed");
        let error = slot.save_unsaved().expect_err("still refused");
        assert!(format!("{error:#}").contains("the keychain is locked"));
        // A newer token replaces the unsaved one.
        slot.save("refresh-3");

        secrets.refuse_writes.store(false, Ordering::SeqCst);
        slot.save_unsaved().expect("written now");
        assert_eq!(read().as_deref(), Some("refresh-3"));
        slot.save_unsaved().expect("nothing unsaved");

        // A later successful write clears an earlier failure.
        secrets.refuse_writes.store(true, Ordering::SeqCst);
        slot.save("refresh-4");
        secrets.refuse_writes.store(false, Ordering::SeqCst);
        slot.save("refresh-5");
        slot.save_unsaved().expect("nothing unsaved");
        assert_eq!(read().as_deref(), Some("refresh-5"));
    }

    /// Once the account is removed, nothing of its session is written to
    /// the keychain again.
    #[test]
    fn a_closed_slot_writes_nothing() {
        let secrets = Arc::new(FlakySecrets::default());
        let slot = RefreshTokenSlot::new(secrets.clone(), 7);
        secrets.refuse_writes.store(true, Ordering::SeqCst);
        slot.save("refresh-1");
        secrets.refuse_writes.store(false, Ordering::SeqCst);
        slot.close();
        slot.save("refresh-2");
        slot.save_unsaved().expect("closed");
        assert!(
            secrets
                .get_account_secret_from_slot(7, SecretSlot::ProtonRefreshToken)
                .is_err()
        );
    }

    #[test]
    fn reads_the_stored_session_only_when_it_is_whole() {
        let secrets = InMemorySecretStore::default();
        assert!(stored_session(&secrets, 7).is_none());
        secrets
            .set_account_secret_in_slot(7, SecretSlot::ProtonUid, "uid-1")
            .expect("stored");
        assert!(stored_session(&secrets, 7).is_none());
        store_refresh_token(&secrets, 7, &auth("refresh-1")).expect("stored");
        let stored = stored_session(&secrets, 7).expect("whole");
        assert_eq!(stored.uid, "uid-1");
        assert_eq!(stored.refresh_token.as_str(), "refresh-1");
        assert!(!format!("{stored:?}").contains("refresh-1"));
    }

    /// With no open session and nothing stored there is nothing to sign
    /// out, and nothing is asked of the network.
    #[tokio::test]
    async fn signing_out_without_a_session_does_nothing() {
        let sessions = ProtonSessions::new(
            ClientConfig::production(
                zmail_proton_api::AppVersion::zmail("0.0.1").expect("version"),
            )
            .expect("config"),
            InMemorySecretStore::shared(),
        )
        .expect("sessions");
        assert!(!sessions.sign_out(3, None).await);
        sessions.forget(3).await;
    }

    #[tokio::test]
    async fn a_missing_session_is_a_clear_error() {
        let sessions = ProtonSessions::new(
            ClientConfig::production(
                zmail_proton_api::AppVersion::zmail("0.0.1").expect("version"),
            )
            .expect("config"),
            InMemorySecretStore::shared(),
        )
        .expect("sessions");
        let error = sessions.session(3).await.expect_err("no session");
        assert!(
            error
                .to_string()
                .contains("no stored Proton session for account 3")
        );
    }

    // Issue #704: what an unlock of the account's keys finds is kept for
    // the account's sync report.

    const USER_KEY: &str =
        include_str!("../../zmail-proton-api/src/testdata/keys/user-key-password.asc");
    const ADDRESS_KEY: &str =
        include_str!("../../zmail-proton-api/src/testdata/keys/address-key.asc");
    const ADDRESS_KEY_TOKEN: &str =
        include_str!("../../zmail-proton-api/src/testdata/keys/address-key-token.asc");
    const ADDRESS_KEY_TOKEN_SIGNATURE: &str =
        include_str!("../../zmail-proton-api/src/testdata/keys/address-key-token-signature.asc");

    fn ok(mut body: serde_json::Value) -> zmail_proton_api::mock::Reply {
        body["Code"] = serde_json::json!(1000);
        zmail_proton_api::mock::Reply::json(200, body)
    }

    /// The user, with one key locked with "password", or with a key that
    /// cannot be read.
    fn user_reply(readable: bool) -> zmail_proton_api::mock::Reply {
        let key = if readable { USER_KEY } else { "not a key" };
        ok(
            serde_json::json!({"User": {"ID": "user-1", "Name": "me", "Keys": [
                {"ID": "user-key", "PrivateKey": key, "Primary": 1, "Active": 1, "Flags": 3},
            ]}}),
        )
    }

    /// An address whose key opens with the user key's token.
    fn good_address(id: &str, email: &str) -> serde_json::Value {
        serde_json::json!({"ID": id, "Email": email, "Status": 1, "Type": 1, "Order": 1,
            "Keys": [{"ID": "address-key", "PrivateKey": ADDRESS_KEY,
                "Token": ADDRESS_KEY_TOKEN, "Signature": ADDRESS_KEY_TOKEN_SIGNATURE,
                "Primary": 1, "Active": 1, "Flags": 3}]})
    }

    /// An address whose only key cannot be read.
    fn broken_address(id: &str, email: &str) -> serde_json::Value {
        serde_json::json!({"ID": id, "Email": email, "Status": 1, "Type": 1, "Order": 2,
            "Keys": [{"ID": format!("{id}-key"), "PrivateKey": "not a key",
                "Primary": 1, "Active": 1, "Flags": 3}]})
    }

    /// A session on `server` whose key password is "password", with the
    /// manager its client belongs to.
    fn session_on(server: &zmail_proton_api::mock::MockServer) -> (Manager, ProtonSession) {
        let manager =
            Manager::new(zmail_proton_api::mock::config(&server.url, None)).expect("manager");
        let session = ProtonSession {
            client: manager.new_client("uid", "access", "refresh"),
            key_pass: SaltedKeyPass::from_secret("password"),
            signed_out: Arc::new(AtomicBool::new(false)),
            tokens: Arc::new(RefreshTokenSlot::new(InMemorySecretStore::shared(), 1)),
            contact_warnings: ContactWarnings::default(),
            keys: Mutex::new(None),
            key_status: KeyStatus::default(),
        };
        (manager, session)
    }

    /// An address whose keys do not unlock is named in the warning, with
    /// the key and why; the account's other addresses unlock.
    #[tokio::test]
    async fn an_address_whose_keys_do_not_unlock_is_in_the_key_warning() {
        let server = zmail_proton_api::mock::MockServer::start(|request, _| {
            match request.path.split('?').next().unwrap_or_default() {
                "/core/v4/users" => user_reply(true),
                "/core/v4/addresses" => ok(serde_json::json!({"Addresses": [
                    good_address("addr-1", "me@proton.test"),
                    broken_address("addr-2", "old@proton.test"),
                ]})),
                other => panic!("unexpected request {other}"),
            }
        })
        .await;
        let (_manager, session) = session_on(&server);
        assert_eq!(session.key_warning(), None, "nothing tried yet");

        session.check_keys().await;
        assert!(session.key_warning_changed());
        let warning = session.key_warning().expect("a warning");
        assert!(!session.key_warning_changed(), "the report read it");
        assert!(
            warning.starts_with(
                "Zmail could not unlock the keys of old@proton.test, so its mail cannot be \
                 read and Zmail cannot send from it: Proton key with ID addr-2-key could not \
                 be unlocked: Zmail could not read it ("
            ),
            "{warning}"
        );
        assert!(!warning.contains("me@proton.test"), "{warning}");

        // The keys are unlocked once: checking again asks nothing more.
        let requests = server.requests().len();
        session.check_keys().await;
        session.unlocked_keys().await.expect("cached");
        assert_eq!(server.requests().len(), requests);
        assert!(!session.key_warning_changed());
    }

    /// A user key that does not unlock is a warning that nothing can be
    /// read or sent; once the keys unlock again it is gone.
    #[tokio::test]
    async fn a_user_key_failure_is_kept_until_the_keys_unlock_again() {
        let fixed = Arc::new(AtomicBool::new(false));
        let server = {
            let fixed = fixed.clone();
            zmail_proton_api::mock::MockServer::start(move |request, _| {
                match request.path.split('?').next().unwrap_or_default() {
                    "/core/v4/users" => user_reply(fixed.load(Ordering::SeqCst)),
                    "/core/v4/addresses" => ok(serde_json::json!({"Addresses": [
                        good_address("addr-1", "me@proton.test"),
                    ]})),
                    other => panic!("unexpected request {other}"),
                }
            })
            .await
        };
        let (_manager, session) = session_on(&server);

        let error = session
            .unlocked_keys()
            .await
            .expect_err("the user key is unreadable");
        assert!(
            error
                .to_string()
                .contains("Proton key with ID user-key could not be unlocked"),
            "{error:#}"
        );
        assert!(session.key_warning_changed());
        let warning = session.key_warning().expect("a warning");
        assert!(
            warning.starts_with(
                "Zmail could not unlock this account's keys, so it cannot read or send mail: \
                 Proton key with ID user-key could not be unlocked: Zmail could not read it ("
            ),
            "{warning}"
        );
        assert!(!warning.contains("password is wrong"), "{warning}");

        // A sync does not try again; the next use of the keys does.
        let requests = server.requests().len();
        session.check_keys().await;
        assert_eq!(server.requests().len(), requests);

        fixed.store(true, Ordering::SeqCst);
        session
            .unlocked_keys()
            .await
            .expect("the keys unlock again");
        assert!(session.key_warning_changed(), "the status is out of date");
        assert_eq!(session.key_warning(), None);
        assert!(!session.key_warning_changed());
    }

    /// A request that fails says nothing about the keys: no warning, and
    /// the next sync tries again.
    #[tokio::test]
    async fn a_failed_request_is_not_a_key_failure() {
        let server = zmail_proton_api::mock::MockServer::start(|_, _| {
            zmail_proton_api::mock::Reply::json(
                422,
                serde_json::json!({"Code": 2001, "Error": "Invalid input"}),
            )
        })
        .await;
        let (_manager, session) = session_on(&server);

        session.check_keys().await;
        assert_eq!(session.key_warning(), None);
        assert!(!session.key_warning_changed());
        let requests = server.requests().len();
        session.check_keys().await;
        assert!(server.requests().len() > requests, "tried again");
    }

    /// Several addresses are counted, the first two named in order, and
    /// the rest counted; none failing is no warning.
    #[test]
    fn a_key_warning_names_two_addresses_and_counts_the_rest() {
        let failure = |key_id: &str| KeyUnlockError {
            key_id: key_id.to_owned(),
            fingerprint: Some(format!("FP{key_id}")),
            primary: true,
            failure: zmail_proton_api::KeyUnlockFailure::Token,
            detail: "bad token".to_owned(),
        };
        let emails: HashMap<String, String> =
            [("a", "c@x.test"), ("b", "a@x.test"), ("c", "b@x.test")]
                .into_iter()
                .map(|(id, email)| (id.to_owned(), email.to_owned()))
                .collect();
        assert_eq!(address_keys_warning(&HashMap::new(), &emails), None);

        let failures: HashMap<String, KeyUnlockError> = ["a", "b", "c"]
            .into_iter()
            .map(|id| (id.to_owned(), failure(&format!("k{id}"))))
            .collect();
        assert_eq!(
            address_keys_warning(&failures, &emails).expect("a warning"),
            "Zmail could not unlock the keys of 3 addresses, so their mail cannot be read and \
             Zmail cannot send from them: a@x.test: Proton key FPkb could not be unlocked: \
             its key token did not decrypt or verify with the user keys (bad token); \
             b@x.test: Proton key FPkc could not be unlocked: its key token did not decrypt \
             or verify with the user keys (bad token); and 1 more"
        );
    }

    // Issue #718: an address that changes on Proton's side has its keys
    // unlocked again, and the key warning follows.

    /// The addresses as Proton's events would read them.
    fn addresses(values: &[serde_json::Value]) -> Vec<Address> {
        serde_json::from_value(serde_json::Value::Array(values.to_vec())).expect("addresses")
    }

    /// The changed address IDs.
    fn ids(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    /// A session whose keys were unlocked from `initial` (the user key
    /// opens), with the server that answered.
    async fn unlocked_session(
        initial: serde_json::Value,
    ) -> (zmail_proton_api::mock::MockServer, Manager, ProtonSession) {
        let server = zmail_proton_api::mock::MockServer::start(move |request, _| {
            match request.path.split('?').next().unwrap_or_default() {
                "/core/v4/users" => user_reply(true),
                "/core/v4/addresses" => ok(serde_json::json!({"Addresses": initial.clone()})),
                other => panic!("unexpected request {other}"),
            }
        })
        .await;
        let (manager, session) = session_on(&server);
        session.check_keys().await;
        (server, manager, session)
    }

    /// An address event that fixes a key takes the address out of the
    /// warning, and its keys are unlocked, without asking Proton anything.
    #[tokio::test]
    async fn an_address_event_that_fixes_a_key_clears_the_warning() {
        let (server, _manager, session) = unlocked_session(serde_json::json!([
            good_address("addr-1", "me@proton.test"),
            broken_address("addr-2", "old@proton.test"),
        ]))
        .await;
        assert!(
            session
                .key_warning()
                .expect("a warning")
                .contains("old@proton.test")
        );
        let requests = server.requests().len();

        session
            .addresses_changed(
                &ids(&["addr-2"]),
                &addresses(&[
                    good_address("addr-1", "me@proton.test"),
                    good_address("addr-2", "old@proton.test"),
                ]),
            )
            .await;
        assert!(session.key_warning_changed(), "the status is out of date");
        assert_eq!(session.key_warning(), None);
        let keys = session.unlocked_keys().await.expect("unlocked");
        assert!(keys.addresses.contains_key("addr-2"));
        assert!(keys.address_failures.is_empty());
        assert_eq!(server.requests().len(), requests, "nothing asked");
    }

    /// An address event that breaks a key adds the address to the
    /// warning, with the key and why; the other address still unlocks.
    #[tokio::test]
    async fn an_address_event_that_breaks_a_key_adds_it_to_the_warning() {
        let (_server, _manager, session) = unlocked_session(serde_json::json!([
            good_address("addr-1", "me@proton.test"),
            good_address("addr-2", "old@proton.test"),
        ]))
        .await;
        assert_eq!(session.key_warning(), None);

        session
            .addresses_changed(
                &ids(&["addr-2"]),
                &addresses(&[
                    good_address("addr-1", "me@proton.test"),
                    broken_address("addr-2", "old@proton.test"),
                ]),
            )
            .await;
        assert!(session.key_warning_changed());
        let warning = session.key_warning().expect("a warning");
        assert!(
            warning.starts_with(
                "Zmail could not unlock the keys of old@proton.test, so its mail cannot be \
                 read and Zmail cannot send from it: Proton key with ID addr-2-key could not \
                 be unlocked: Zmail could not read it ("
            ),
            "{warning}"
        );
        let keys = session.unlocked_keys().await.expect("unlocked");
        assert!(keys.addresses.contains_key("addr-1"));
        assert!(!keys.addresses.contains_key("addr-2"));
    }

    /// Only the addresses the event names are unlocked again: the others
    /// keep the keys they had, and the user keys are not unlocked again.
    #[tokio::test]
    async fn only_the_changed_address_is_unlocked_again() {
        let (server, _manager, session) = unlocked_session(serde_json::json!([
            good_address("addr-1", "me@proton.test"),
            broken_address("addr-2", "old@proton.test"),
            good_address("addr-3", "work@proton.test"),
        ]))
        .await;
        let before = session.unlocked_keys().await.expect("unlocked");
        let warning = session.key_warning();
        let requests = server.requests().len();

        // The event names addr-1 only. addr-2 would unlock now too, but
        // waits for an event of its own.
        session
            .addresses_changed(
                &ids(&["addr-1"]),
                &addresses(&[
                    good_address("addr-1", "me@proton.test"),
                    good_address("addr-2", "old@proton.test"),
                    good_address("addr-3", "work@proton.test"),
                ]),
            )
            .await;
        let after = session.unlocked_keys().await.expect("unlocked");
        assert!(!Arc::ptr_eq(
            &before.addresses["addr-1"],
            &after.addresses["addr-1"]
        ));
        assert!(Arc::ptr_eq(
            &before.addresses["addr-3"],
            &after.addresses["addr-3"]
        ));
        assert!(Arc::ptr_eq(&before.user, &after.user));
        assert!(after.address_failures.contains_key("addr-2"));
        assert!(!session.key_warning_changed());
        assert_eq!(session.key_warning(), warning);
        assert_eq!(server.requests().len(), requests, "nothing asked");

        // A deleted address goes, and with it its warning.
        session
            .addresses_changed(
                &ids(&["addr-2"]),
                &addresses(&[
                    good_address("addr-1", "me@proton.test"),
                    good_address("addr-3", "work@proton.test"),
                ]),
            )
            .await;
        assert_eq!(session.key_warning(), None);
        let after = session.unlocked_keys().await.expect("unlocked");
        assert!(!after.address_failures.contains_key("addr-2"));
        assert!(Arc::ptr_eq(
            &before.addresses["addr-3"],
            &after.addresses["addr-3"]
        ));
    }

    /// When the address that changed was the only one to unlock and now
    /// does not, nothing can be read or sent, as a full unlock would say.
    #[tokio::test]
    async fn an_address_event_that_leaves_no_address_unlocked_is_a_keys_warning() {
        let (_server, _manager, session) = unlocked_session(serde_json::json!([good_address(
            "addr-1",
            "me@proton.test"
        )]))
        .await;
        session
            .addresses_changed(
                &ids(&["addr-1"]),
                &addresses(&[broken_address("addr-1", "me@proton.test")]),
            )
            .await;
        let warning = session.key_warning().expect("a warning");
        assert!(
            warning.starts_with(
                "Zmail could not unlock this account's keys, so it cannot read or send mail: \
                 Proton key with ID addr-1-key could not be unlocked"
            ),
            "{warning}"
        );
    }

    /// Keys whose last unlock failed have no user keys to unlock an
    /// address with: an address event unlocks them again in full. Keys
    /// not tried yet are left to their first use.
    #[tokio::test]
    async fn an_address_event_after_a_failed_unlock_unlocks_the_keys_again() {
        let fixed = Arc::new(AtomicBool::new(false));
        let server = {
            let fixed = fixed.clone();
            zmail_proton_api::mock::MockServer::start(move |request, _| {
                match request.path.split('?').next().unwrap_or_default() {
                    "/core/v4/users" => user_reply(true),
                    "/core/v4/addresses" => {
                        let address = if fixed.load(Ordering::SeqCst) {
                            good_address("addr-1", "me@proton.test")
                        } else {
                            broken_address("addr-1", "me@proton.test")
                        };
                        ok(serde_json::json!({"Addresses": [address]}))
                    }
                    other => panic!("unexpected request {other}"),
                }
            })
            .await
        };
        let (_manager, session) = session_on(&server);
        let changed = addresses(&[good_address("addr-1", "me@proton.test")]);

        // Not tried yet: nothing happens.
        session.addresses_changed(&ids(&["addr-1"]), &changed).await;
        assert!(server.requests().is_empty());

        session.check_keys().await;
        assert!(session.key_warning().is_some());
        fixed.store(true, Ordering::SeqCst);
        session.addresses_changed(&ids(&["addr-1"]), &changed).await;
        assert!(session.key_warning_changed());
        assert_eq!(session.key_warning(), None);
    }
}
