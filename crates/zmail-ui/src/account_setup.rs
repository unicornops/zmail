//! Adding a mail account: first-run onboarding and the Add Account window.
//!
//! [`AccountSetupView`] walks through the steps of [`Stage`]:
//!
//! 1. **Welcome** (first run only).
//! 2. **Provider:** Google, Microsoft 365, Fastmail, iCloud or Other.
//! 3. **Sign in:** name, address and password. OAuth2 and its client
//!    fields sit under Advanced until Zmail has client IDs of its own
//!    (#89); Microsoft 365, which refuses passwords, opens it. Gmail keeps
//!    app passwords as the default and offers a guide to creating a
//!    Google OAuth client of your own instead (`google_guide.rs`).
//! 4. **Finding settings:** a provider preset needs none. For Other,
//!    `zmail_autodiscover` runs one step at a time off the main thread with
//!    progress, and stops to ask before the ISPDB lookup, which sends the
//!    domain to Mozilla.
//! 5. **Result**, or the **manual form** when nothing was found (or the
//!    user wants to edit): separate host and port fields and a security
//!    Select per server. TLS is the default; an unencrypted connection
//!    needs an explicit opt-in. Servers that only a DNS record outside the
//!    mail domain points to are used once the user confirms them (RFC 6186
//!    section 6, `discovery::needs_confirmation`).
//! 6. **Colour**, then the **first sync** with progress.
//!
//! Before an account is stored, its sign-in is tested on both servers
//! (`zmail_setup::check`, [`SignInCheck`]), with progress. An OAuth2
//! account signs in in the browser first ([`BrowserAuthorize`]), as the
//! terminal UI does, and is tested with the access token it gets; a
//! cancelled or failed browser sign-in stores nothing. A failure is shown
//! against the field to fix (the password or the OAuth client, or the
//! server's host), with the provider's help when it has some (an app
//! password for Google and iCloud, OAuth2 for Microsoft 365). The form
//! stays editable, and Save anyway stores the account untested, for
//! setting up offline.
//!
//! The same manual form edits a stored account's server settings
//! (`servers.rs`, #469): filled from the account, saved only once the
//! sign-in test passes, with no Save anyway.
//!
//! The account is stored at the end of step 5. On first launch the main
//! window shows this view instead of its panes; afterwards
//! [`open_add_account`] opens it in an Add Account window of its own, from
//! the sidebar, the menus or Settings → Accounts. The view reads its
//! services from the [`AccountSetupServices`] global, so any window can
//! host it.

use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt as _;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, Global,
    SharedString, Subscription, Task, Window,
};
use zmail_auth::{OAuth2Client, TokenSet};
use zmail_autodiscover::{Discovery, EmailAddress, MailSettings, Provider, Step};
use zmail_core::{AccountColor, NewAccount, ProtocolKind};
use zmail_security::SecretStore;
use zmail_setup::check::{CheckFailure, CheckPart, check_label};
use zmail_setup::discovery::{self, Next, Outcome};
use zmail_setup::oauth::{BrowserSignIn, CancelSignIn, REDIRECT_TIMEOUT};
use zmail_setup::servers::ServerEdit;
use zmail_setup::{AccountFormValues, AccountSetupSecret};
use zmail_store::LocalStore;
use zmail_sync::SyncService;

use crate::actions::{Cancel, ContinueSetup};
use crate::components::{Select, SelectEvent, TextInputEvent};

mod fixture;
mod form;
mod google_guide;
#[cfg(feature = "proton")]
mod proton;
mod render;
mod servers;
mod window;

pub(crate) use form::{AccountField, Check, validate_account_form};
#[cfg(test)]
pub(crate) use window::open_window;
// The seam a view test fakes Proton at.
#[cfg(all(test, feature = "proton"))]
pub(crate) use proton::{BoxFuture, ProtonBackend, ProtonSide, ProtonSteps};
pub(crate) use zmail_setup::SyncProgress;

use form::{AccountForm, IMAP_SECURITY, SMTP_SECURITY, security_label};

/// The key context the view sets.
pub(crate) const KEY_CONTEXT: &str = "AccountSetup";

/// How often the first-sync step re-reads the account's sync status.
const SYNC_POLL_INTERVAL: Duration = Duration::from_millis(500);

// ---------------------------------------------------------------------------
// Services and entry points
// ---------------------------------------------------------------------------

/// What adding an account needs from the app. `zmail_ui::run` (and the
/// main window, for tests) installs it as a global.
#[derive(Clone)]
pub(crate) struct AccountSetupServices {
    pub(crate) store: Arc<LocalStore>,
    pub(crate) secrets: Arc<dyn SecretStore>,
    pub(crate) sync_service: SyncService,
    /// What autodiscovery talks to; tests swap in fakes.
    pub(crate) network: zmail_autodiscover::Network,
}

impl Global for AccountSetupServices {}

/// The sign-in test run before an account (or a new password) is saved:
/// `zmail_setup::check`, unless a test installs a fake as a global. It
/// blocks, so it runs on the background executor.
#[derive(Clone)]
pub(crate) struct SignInCheck(pub(crate) Arc<CheckFn>);

/// Tests one half of an account's sign-in with a secret.
pub(crate) type CheckFn =
    dyn Fn(&NewAccount, &str, CheckPart) -> Result<(), CheckFailure> + Send + Sync;

impl Global for SignInCheck {}

impl SignInCheck {
    /// The installed check, or the real one.
    pub(crate) fn get(cx: &App) -> Self {
        cx.try_global::<Self>()
            .cloned()
            .unwrap_or_else(|| Self(Arc::new(zmail_setup::check::check_part_blocking)))
    }

    /// Tests one half of `account`'s sign-in off the UI thread.
    pub(crate) fn spawn(
        &self,
        account: Arc<NewAccount>,
        secret: Arc<str>,
        part: CheckPart,
        cx: &App,
    ) -> Task<Result<(), CheckFailure>> {
        let check = self.0.clone();
        cx.background_spawn(async move { check(&account, &secret, part) })
    }
}

/// The OAuth2 browser sign-in an OAuth2 account goes through before it is
/// tested and stored: `zmail_setup::oauth::BrowserSignIn` on a thread of
/// its own, unless a test installs a fake as a global.
#[derive(Clone)]
pub(crate) struct BrowserAuthorize(pub(crate) Arc<AuthorizeFn>);

/// Starts a browser sign-in for a client.
pub(crate) type AuthorizeFn = dyn Fn(OAuth2Client) -> PendingSignIn + Send + Sync;

/// A browser sign-in under way.
pub(crate) struct PendingSignIn {
    /// The page the browser opens.
    pub(crate) url: String,
    /// Stops the wait and frees the loopback port.
    pub(crate) cancel: CancelSignIn,
    /// The client and its tokens once the user approves access, or why
    /// not.
    pub(crate) finished:
        futures_util::future::BoxFuture<'static, Result<(OAuth2Client, TokenSet), String>>,
}

impl Global for BrowserAuthorize {}

impl BrowserAuthorize {
    /// The installed sign-in, or the real one.
    pub(crate) fn get(cx: &App) -> Self {
        cx.try_global::<Self>()
            .cloned()
            .unwrap_or_else(|| Self(Arc::new(browser_sign_in)))
    }
}

/// The real browser sign-in: the loopback wait blocks for up to
/// [`REDIRECT_TIMEOUT`], so it runs on a thread of its own rather than
/// holding one of the background executor's.
fn browser_sign_in(client: OAuth2Client) -> PendingSignIn {
    let sign_in = BrowserSignIn::new(client);
    let url = sign_in.url().to_owned();
    let cancel = sign_in.canceller();
    let (sender, receiver) = futures_channel::oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("zmail-oauth2-sign-in".to_owned())
        .spawn(move || {
            let result = sign_in
                .wait(REDIRECT_TIMEOUT)
                .map_err(|error| format!("{error:#}"));
            let _ = sender.send(result);
        });
    let finished = async move {
        if let Err(error) = spawned {
            return Err(format!("Zmail couldn't start the browser sign-in: {error}"));
        }
        receiver
            .await
            .unwrap_or_else(|_| Err("the browser sign-in stopped before it finished".to_owned()))
    }
    .boxed();
    PendingSignIn {
        url,
        cancel,
        finished,
    }
}

/// The browser sign-in the flow is waiting for. Dropping it (Back, a new
/// attempt, closing the window) stops the wait.
pub(crate) struct BrowserWait {
    /// The page the browser was sent to, to open again.
    pub(crate) url: String,
    cancel: CancelSignIn,
    _task: Task<()>,
}

impl Drop for BrowserWait {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// A finished browser sign-in, kept until the account is stored (or the
/// flow moves away) so Save anyway can store it after a failed test.
struct Authorized {
    client: OAuth2Client,
    /// The user name the tokens were tested for.
    username: String,
    tokens: TokenSet,
}

/// `text` with a capital first letter and a full stop, for an error chain
/// shown as a sentence.
fn sentence(text: &str) -> String {
    let text = text.trim_end();
    let mut chars = text.chars();
    let mut sentence: String = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => return String::new(),
    };
    if !sentence.ends_with(['.', '!', '?']) {
        sentence.push('.');
    }
    sentence
}

/// Opens the Add Account window on the server settings of `account_id`
/// (Settings → Accounts' Server Settings…), keeping the account and, for
/// the same server, its mail.
pub(crate) fn open_edit_servers(account_id: i64, cx: &mut App) {
    window::open_edit_servers(account_id, cx);
}

/// Opens the add-account flow in the Add Account window, at the provider
/// step, or brings that window forward when it is already open. Settings →
/// Accounts, the sidebar and the Account menu all come here.
pub(crate) fn open_add_account(cx: &mut App) {
    open_add_account_with_notice(None, cx);
}

/// Signs in to the Proton account `account_id` again, in the Add Account
/// window, keeping the account and its mail. Settings → Accounts'
/// Re-authenticate offers it, whether or not Proton has ended the
/// account's session.
#[cfg(feature = "proton")]
pub(crate) fn open_proton_sign_in_again(account_id: i64, cx: &mut App) {
    window::open_sign_in_again(account_id, cx);
}

/// [`open_add_account`], explaining at the top why it opened when the user
/// did not ask for it (an account that can't sync, say).
pub(crate) fn open_add_account_with_notice(notice: Option<SharedString>, cx: &mut App) {
    window::open(notice, cx);
}

/// Whether the Add Account window is open.
pub(crate) fn add_account_window_is_open(cx: &App) -> bool {
    window::is_open(cx)
}

// ---------------------------------------------------------------------------
// Stages
// ---------------------------------------------------------------------------

/// A step of the flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    /// What Zmail is, and a Get Started button (first run only).
    Welcome,
    /// Pick the provider.
    Provider,
    /// Name, address and password (or OAuth2 under Advanced).
    Credentials,
    /// Gmail with a Google OAuth client of the user's own: the steps to
    /// create one, and its fields.
    GoogleGuide,
    /// Autodiscovery with progress.
    Discovering,
    /// May Zmail ask Mozilla's ISPDB?
    Consent,
    /// What discovery found, and where.
    Result,
    /// Server settings by hand.
    Manual,
    /// The account is stored: pick its colour.
    Colour,
    /// The first sync, with progress.
    Syncing,
    /// Proton Mail: address and password, with the risk note.
    #[cfg(feature = "proton")]
    ProtonSignIn,
    /// Proton Mail: human verification in the browser.
    #[cfg(feature = "proton")]
    ProtonVerification,
    /// Proton Mail: the two-factor code.
    #[cfg(feature = "proton")]
    ProtonTotp,
    /// Proton Mail: the mailbox password.
    #[cfg(feature = "proton")]
    ProtonMailboxPassword,
}

#[cfg(feature = "proton")]
impl Stage {
    /// Whether this is one of the Proton sign-in steps.
    fn is_proton(self) -> bool {
        matches!(
            self,
            Stage::ProtonSignIn
                | Stage::ProtonVerification
                | Stage::ProtonTotp
                | Stage::ProtonMailboxPassword
        )
    }
}

/// A state of the flow for the UI screenshot matrix
/// (`zmail-app launch-ui-fixture`), filled with made-up values and no
/// network. See `account_setup/fixture.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingStep {
    /// The welcome step.
    Welcome,
    /// The provider choice.
    Provider,
    /// Google's sign-in step, with its app password note.
    Credentials,
    /// The guide to a Google OAuth client of your own, part filled in.
    GoogleGuide,
    /// The guide with a client pasted the wrong way round, and the
    /// errors it gets.
    GoogleGuideInvalid,
    /// Autodiscovery part way through.
    Discovering,
    /// The ISPDB consent question.
    Consent,
    /// Settings found in the domain's own autoconfig file.
    Result,
    /// Settings that only DNS records pointing outside the domain gave,
    /// waiting for the user to confirm them.
    ResultOutsideDomain,
    /// The manual form after discovery found nothing.
    Manual,
    /// The manual form with an unencrypted SMTP server chosen.
    ManualCleartext,
    /// Google's sign-in step after the server refused the password, with
    /// the app password help and Save anyway.
    SignInRefused,
    /// Microsoft 365's sign-in step, waiting for the browser sign-in.
    BrowserSignIn,
    /// The colour step for the first seeded account.
    Colour,
    /// The first sync of the first seeded account.
    Syncing,
    /// Server Settings… on the first seeded account, with a new IMAP
    /// server typed, so the form warns that the mail downloads again.
    EditServers,
}

/// What the flow tells its host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AccountSetupEvent {
    /// The account was stored; `message` tells the user what happens next.
    /// The flow carries on with the colour and first-sync steps.
    Added { account_id: i64, message: String },
    /// The user finished (or, before any account was stored, cancelled)
    /// the flow.
    Finished { account_id: Option<i64> },
    /// Storing the account failed.
    Error(String),
}

// ---------------------------------------------------------------------------
// AccountSetupView
// ---------------------------------------------------------------------------

pub(crate) struct AccountSetupView {
    focus_handle: FocusHandle,
    /// Whether this is the main window's first-run onboarding (it starts
    /// at Welcome and can't be cancelled) rather than the Add Account
    /// window.
    first_run: bool,
    pub(crate) stage: Stage,
    /// The stages Back returns to.
    history: Vec<Stage>,
    pub(crate) form: AccountForm,
    /// Why the flow opened when the user did not ask for it.
    pub(crate) notice: Option<SharedString>,
    /// Whether the sign-in step shows its Advanced (OAuth2) fields.
    pub(crate) advanced_open: bool,
    pub(crate) discovery: Option<Discovery>,
    /// The discovery step running now.
    pub(crate) running_step: Option<Step>,
    discovery_task: Option<Task<()>>,
    /// What discovery (or a preset) found, shown on the result step.
    pub(crate) found: Option<MailSettings>,
    /// Whether the user confirmed servers that a DNS record outside the
    /// mail domain points to ("Use these servers").
    pub(crate) servers_confirmed: bool,
    /// The manual form's controls.
    pub(crate) protocol_select: Entity<Select>,
    pub(crate) imap_security_select: Entity<Select>,
    pub(crate) smtp_security_select: Entity<Select>,
    /// The stored account, from the colour step on.
    pub(crate) account_id: Option<i64>,
    pub(crate) color: AccountColor,
    pub(crate) sync: SyncProgress,
    sync_task: Option<Task<()>>,
    /// The sign-in test running now: the half it is on, and what it is
    /// doing ("Signing in to imap.example.com:993").
    pub(crate) checking: Option<(CheckPart, String)>,
    check_task: Option<Task<()>>,
    /// Why the last sign-in test failed. The flow then offers Save anyway.
    pub(crate) check_failure: Option<CheckFailure>,
    /// What the provider needs, when the failure is likely that
    /// (`CheckFailure::provider_help`).
    pub(crate) check_help: Option<&'static str>,
    /// The browser sign-in an OAuth2 account is waiting for. Nothing is
    /// stored while it runs.
    pub(crate) browser: Option<BrowserWait>,
    /// Why the last browser sign-in did not finish. Nothing was stored.
    pub(crate) browser_failure: Option<String>,
    /// The last browser sign-in's grant, until the account is stored.
    authorized: Option<Authorized>,
    /// The server settings steps show the password too: the server refused
    /// it, and that is where the user is.
    pub(crate) password_with_servers: bool,
    /// The stored account whose server settings the manual form edits,
    /// when it does (`servers.rs`).
    pub(crate) editing: Option<ServerEdit>,
    /// Why the edited servers can't be saved yet, shown above the form.
    pub(crate) servers_blocked: Option<String>,
    /// The Proton sign-in in progress.
    #[cfg(feature = "proton")]
    pub(crate) proton: proton::ProtonFlow,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AccountSetupEvent> for AccountSetupView {}

impl Focusable for AccountSetupView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl AccountSetupView {
    /// A new flow: first-run onboarding starts at Welcome, the Add Account
    /// window at the provider step.
    pub(crate) fn new(first_run: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let form = AccountForm::new(cx);
        let protocol_select =
            cx.new(|cx| Select::new(["IMAP and SMTP", "JMAP"], Some(0), cx).label("Protocol"));
        let imap_security_select = cx.new(|cx| {
            Select::new(IMAP_SECURITY.map(security_label), Some(0), cx).label("IMAP security")
        });
        let smtp_security_select = cx.new(|cx| {
            Select::new(SMTP_SECURITY.map(security_label), Some(0), cx).label("SMTP security")
        });
        let mut subscriptions = Self::watch_inputs(&form, window, cx);
        subscriptions.push(
            cx.subscribe(&protocol_select, |this, _, event: &SelectEvent, cx| {
                let SelectEvent::Changed(index) = event;
                this.form.protocol = if *index == 1 {
                    ProtocolKind::Jmap
                } else {
                    ProtocolKind::Imap
                };
                cx.notify();
            }),
        );
        subscriptions.push(cx.subscribe(
            &imap_security_select,
            |this, _, event: &SelectEvent, cx| {
                let SelectEvent::Changed(index) = event;
                if let Some(security) = IMAP_SECURITY.get(*index) {
                    this.form.set_imap_security(*security, cx);
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe(
            &smtp_security_select,
            |this, _, event: &SelectEvent, cx| {
                let SelectEvent::Changed(index) = event;
                if let Some(security) = SMTP_SECURITY.get(*index) {
                    this.form.set_smtp_security(*security, cx);
                    cx.notify();
                }
            },
        ));
        Self {
            focus_handle: cx.focus_handle(),
            first_run,
            stage: if first_run {
                Stage::Welcome
            } else {
                Stage::Provider
            },
            history: Vec::new(),
            form,
            notice: None,
            advanced_open: false,
            discovery: None,
            running_step: None,
            discovery_task: None,
            found: None,
            servers_confirmed: false,
            protocol_select,
            imap_security_select,
            smtp_security_select,
            account_id: None,
            color: AccountColor::Blue,
            sync: SyncProgress::default(),
            sync_task: None,
            checking: None,
            check_task: None,
            check_failure: None,
            check_help: None,
            browser: None,
            browser_failure: None,
            authorized: None,
            password_with_servers: false,
            editing: None,
            servers_blocked: None,
            #[cfg(feature = "proton")]
            proton: proton::ProtonFlow::default(),
            _subscriptions: subscriptions,
        }
    }

    /// Sets the note shown at the top of the flow.
    pub(crate) fn set_notice(&mut self, notice: Option<SharedString>, cx: &mut Context<Self>) {
        self.notice = notice;
        cx.notify();
    }

    /// Subscribes to the text inputs: editing a field clears its error,
    /// and Enter continues to the next step.
    fn watch_inputs(
        form: &AccountForm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        AccountField::TEXT
            .into_iter()
            .map(|field| {
                cx.subscribe_in(
                    form.input(field),
                    window,
                    move |this: &mut Self, _, event: &TextInputEvent, window, cx| match event {
                        TextInputEvent::Changed => {
                            if this.form.errors.remove(&field).is_some() {
                                cx.notify();
                            }
                        }
                        TextInputEvent::Submitted => this.advance(window, cx),
                    },
                )
            })
            .collect()
    }

    // -----------------------------------------------------------------------
    // Moving between stages
    // -----------------------------------------------------------------------

    /// Moves to `stage`, remembering the current one for Back.
    fn go(&mut self, stage: Stage, window: &mut Window, cx: &mut Context<Self>) {
        if stage != self.stage {
            self.history.push(self.stage);
            self.stage = stage;
        }
        self.focus_stage(window, cx);
        cx.notify();
    }

    /// Focuses the first thing to act on in the current stage.
    pub(crate) fn focus_stage(&self, window: &mut Window, cx: &mut App) {
        let field = match self.stage {
            Stage::Credentials => Some(if self.form.text(AccountField::Email, cx).is_empty() {
                AccountField::Name
            } else {
                AccountField::Password
            }),
            Stage::GoogleGuide => Some(if self.form.text(AccountField::Email, cx).is_empty() {
                AccountField::Email
            } else {
                AccountField::OauthClientId
            }),
            Stage::Manual => Some(match self.form.protocol {
                ProtocolKind::Imap => AccountField::ImapHost,
                ProtocolKind::Jmap => AccountField::JmapUrl,
                ProtocolKind::Proton => AccountField::Email,
            }),
            #[cfg(feature = "proton")]
            Stage::ProtonSignIn => Some(if self.form.text(AccountField::Email, cx).is_empty() {
                AccountField::Email
            } else {
                AccountField::Password
            }),
            #[cfg(feature = "proton")]
            Stage::ProtonTotp => Some(AccountField::ProtonTotp),
            #[cfg(feature = "proton")]
            Stage::ProtonMailboxPassword => Some(AccountField::ProtonMailboxPassword),
            _ => None,
        };
        match field {
            Some(field) => self
                .form
                .input(field)
                .update(cx, |input, cx| input.focus(window, cx)),
            None => window.focus(&self.focus_handle, cx),
        }
    }

    /// Back: the previous stage. Leaving discovery stops it; nothing goes
    /// back past a stored account.
    pub(crate) fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.account_id.is_some() {
            return;
        }
        // Back while the browser sign-in waits only stops the wait (and
        // frees the loopback port), so it can be tried again from here.
        if self.browser.is_some() {
            self.browser = None;
            cx.notify();
            return;
        }
        // Leaving stops a sign-in test, and forgets the browser's grant.
        self.stop_check();
        self.authorized = None;
        // Leaving the guide goes back to the app password.
        if self.stage == Stage::GoogleGuide {
            self.form.use_oauth = false;
            self.form.errors.clear();
        }
        // Leaving a Proton step signs the unfinished session out; signing
        // in starts again from the password.
        #[cfg(feature = "proton")]
        if self.stage.is_proton() {
            self.proton_abort(cx);
            while self
                .history
                .last()
                .is_some_and(|stage| stage.is_proton() && *stage != Stage::ProtonSignIn)
            {
                self.history.pop();
            }
            if self.stage != Stage::ProtonSignIn
                && self.history.last() == Some(&Stage::ProtonSignIn)
            {
                self.history.pop();
                self.stage = Stage::ProtonSignIn;
                self.focus_stage(window, cx);
                cx.notify();
                return;
            }
        }
        // Discovery and consent are not places to go back to: Back from
        // the result or the manual form returns to the sign-in step.
        while let Some(stage) = self.history.pop() {
            if !matches!(stage, Stage::Discovering | Stage::Consent) {
                self.stage = stage;
                self.discovery_task = None;
                self.running_step = None;
                self.focus_stage(window, cx);
                cx.notify();
                return;
            }
        }
    }

    /// Whether Back has somewhere to go.
    pub(crate) fn can_go_back(&self) -> bool {
        self.account_id.is_none()
            && self
                .history
                .iter()
                .any(|stage| !matches!(stage, Stage::Discovering | Stage::Consent))
    }

    /// Escape: back a step, or close the Add Account window from its first
    /// step.
    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_go_back() {
            self.back(window, cx);
        } else if !self.first_run && self.account_id.is_none() {
            cx.emit(AccountSetupEvent::Finished { account_id: None });
        }
    }

    fn continue_action(&mut self, _: &ContinueSetup, window: &mut Window, cx: &mut Context<Self>) {
        self.advance(window, cx);
    }

    /// The current stage's main action (Enter, Secondary+Enter, or its
    /// primary button).
    pub(crate) fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.stage {
            Stage::Welcome => self.go(Stage::Provider, window, cx),
            // Picking a provider is the action here.
            Stage::Provider | Stage::Discovering | Stage::Consent => {}
            Stage::Credentials | Stage::GoogleGuide => self.submit_credentials(window, cx),
            Stage::Result | Stage::Manual => self.save(window, cx),
            Stage::Colour => self.confirm_colour(window, cx),
            Stage::Syncing => self.finish(cx),
            #[cfg(feature = "proton")]
            Stage::ProtonSignIn
            | Stage::ProtonVerification
            | Stage::ProtonTotp
            | Stage::ProtonMailboxPassword => self.proton_advance(window, cx),
        }
    }

    /// The provider step: remember the choice and ask for the sign-in.
    pub(crate) fn choose_provider(
        &mut self,
        provider: Option<Provider>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.form.set_provider(provider, cx);
        // Microsoft 365 refuses passwords: start on OAuth2, whose client
        // fields are under Advanced.
        let oauth = provider.is_some_and(Provider::needs_oauth2);
        self.form.use_oauth = oauth;
        self.advanced_open = oauth;
        self.form.errors.clear();
        self.go(Stage::Credentials, window, cx);
    }

    /// Gmail's "Set up your own client": the guide, signing in with
    /// OAuth2 instead of an app password.
    pub(crate) fn open_google_guide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form.use_oauth = true;
        self.form.errors.clear();
        self.go(Stage::GoogleGuide, window, cx);
    }

    /// Shows or hides the Advanced fields.
    pub(crate) fn toggle_advanced(&mut self, cx: &mut Context<Self>) {
        self.advanced_open = !self.advanced_open;
        cx.notify();
    }

    /// Switches between password and OAuth2 sign-in.
    pub(crate) fn set_use_oauth(&mut self, use_oauth: bool, cx: &mut Context<Self>) {
        self.form.use_oauth = use_oauth;
        self.form.errors.clear();
        cx.notify();
    }

    /// The question about servers a DNS record outside the mail domain
    /// points to, while the result step or the manual form after Edit
    /// settings still signs in to any of them (`None` otherwise). Servers
    /// typed over in the form are the user's own.
    pub(crate) fn outside_domain_question(&self, cx: &App) -> Option<String> {
        if !matches!(self.stage, Stage::Result | Stage::Manual) || self.editing.is_some() {
            return None;
        }
        let found = self.found.as_ref()?;
        let domain = self.discovery.as_ref()?.email().domain().to_owned();
        discovery::form_confirmation(found, &self.form.values(cx), &domain)
    }

    /// Whether Add account waits for the user to confirm servers that a
    /// DNS record outside the mail domain points to
    /// ([`Self::outside_domain_question`]) before it does anything.
    pub(crate) fn awaiting_confirmation(&self, cx: &App) -> bool {
        !self.servers_confirmed && self.outside_domain_question(cx).is_some()
    }

    /// "Use these servers", on or off.
    pub(crate) fn toggle_servers_confirmed(&mut self, cx: &mut Context<Self>) {
        self.servers_confirmed = !self.servers_confirmed;
        cx.notify();
    }

    /// Turns the cleartext opt-in on or off.
    pub(crate) fn toggle_cleartext(&mut self, cx: &mut Context<Self>) {
        self.form.allow_cleartext = !self.form.allow_cleartext;
        self.form.errors.remove(&AccountField::AllowCleartext);
        cx.notify();
    }

    /// Shows the errors from a check, focusing the first text field with
    /// one. Returns whether there were any.
    fn show_errors(
        &mut self,
        errors: Vec<(AccountField, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.form.errors = errors.into_iter().collect();
        if let Some(field) = self
            .form
            .errors
            .keys()
            .find(|field| AccountField::TEXT.contains(field))
        {
            self.form
                .input(*field)
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
        !self.form.errors.is_empty()
    }

    /// The sign-in step's Continue: a provider preset fills the servers
    /// and stores the account; Other runs autodiscovery.
    fn submit_credentials(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let values = self.form.values(cx);
        if self.show_errors(
            validate_account_form(&values, Check::Credentials),
            window,
            cx,
        ) {
            return;
        }
        let Ok(email) = EmailAddress::parse(&values.email) else {
            return;
        };
        match values.provider {
            Some(provider) => {
                let settings = provider.settings(&email);
                self.form.apply_settings(&settings, cx);
                self.sync_selects(cx);
                self.found = Some(settings);
                self.save(window, cx);
            }
            None => self.start_discovery(email, window, cx),
        }
    }

    // -----------------------------------------------------------------------
    // Autodiscovery
    // -----------------------------------------------------------------------

    /// Starts discovery for `email`.
    fn start_discovery(
        &mut self,
        email: EmailAddress,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let network = &cx.global::<AccountSetupServices>().network;
        self.discovery = Some(Discovery::new(email, network.dns.is_some()));
        self.found = None;
        self.servers_confirmed = false;
        self.go(Stage::Discovering, window, cx);
        self.run_next_step(window, cx);
    }

    /// Runs discovery's next step in the background, or moves on when it
    /// has a result, needs consent, or has run out of steps.
    fn run_next_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(discovery) = &self.discovery else {
            return;
        };
        let step = match discovery::next(discovery) {
            Next::AskConsent => {
                self.go(Stage::Consent, window, cx);
                return;
            }
            Next::Finished => {
                self.finish_discovery(window, cx);
                return;
            }
            Next::Run(step) => step,
        };
        let email = discovery.email().clone();
        let network = cx.global::<AccountSetupServices>().network.clone();
        self.running_step = Some(step);
        let run = cx
            .background_spawn(async move { zmail_autodiscover::run_step(step, &email, &network) });
        self.discovery_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = run.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.running_step = None;
                if let Some(discovery) = &mut this.discovery {
                    discovery.record(step, result);
                }
                this.run_next_step(window, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The consent step's answer.
    pub(crate) fn answer_consent(
        &mut self,
        granted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(discovery) = &mut self.discovery else {
            return;
        };
        discovery.set_ispdb_consent(granted);
        // Consent is a pause in discovery, not a stage Back returns to.
        self.stage = Stage::Discovering;
        self.run_next_step(window, cx);
        cx.notify();
    }

    /// Discovery is over: show what it found, or the manual form.
    fn finish_discovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(discovery) = self.discovery.clone() else {
            return;
        };
        let mut outcome = Outcome::Manual;
        self.form
            .update(cx, |values| outcome = discovery::finish(&discovery, values));
        self.sync_selects(cx);
        match outcome {
            Outcome::Found(settings) => {
                self.found = Some(settings);
                self.servers_confirmed = false;
                self.go(Stage::Result, window, cx);
            }
            Outcome::Manual => self.go(Stage::Manual, window, cx),
        }
    }

    /// The result step's "Edit settings": the manual form, filled in.
    pub(crate) fn edit_manually(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.go(Stage::Manual, window, cx);
    }

    /// Puts the manual form's Selects in step with the form's values.
    fn sync_selects(&mut self, cx: &mut Context<Self>) {
        let protocol = match self.form.protocol {
            // The manual form never holds a Proton account.
            ProtocolKind::Imap | ProtocolKind::Proton => 0,
            ProtocolKind::Jmap => 1,
        };
        let imap = IMAP_SECURITY
            .iter()
            .position(|security| *security == self.form.imap_security);
        let smtp = SMTP_SECURITY
            .iter()
            .position(|security| *security == self.form.smtp_security);
        self.protocol_select
            .update(cx, |select, cx| select.set_selected(Some(protocol), cx));
        self.imap_security_select
            .update(cx, |select, cx| select.set_selected(imap, cx));
        self.smtp_security_select
            .update(cx, |select, cx| select.set_selected(smtp, cx));
    }

    // -----------------------------------------------------------------------
    // Storing the account
    // -----------------------------------------------------------------------

    /// Whether a sign-in test or a browser sign-in is running: nothing
    /// moves on meanwhile.
    pub(crate) fn busy(&self) -> bool {
        self.checking.is_some() || self.browser.is_some()
    }

    /// Forgets the last failure, before trying again.
    fn clear_failure(&mut self) {
        self.check_failure = None;
        self.check_help = None;
        self.browser_failure = None;
    }

    /// Validates everything, then tests the sign-in (for an OAuth2
    /// account, after signing in in the browser) and stores the account,
    /// then moves to the colour step.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || self.awaiting_confirmation(cx) {
            return;
        }
        if self.editing.is_some() {
            return self.save_servers(window, cx);
        }
        let Some(values) = self.validated(window, cx) else {
            return;
        };
        match zmail_setup::build_account_from_form(&values) {
            Ok((account, AccountSetupSecret::Password(secret))) => {
                self.clear_failure();
                let secret = Arc::from(secret.as_str());
                self.start_check(values, Arc::new(account), secret, window, cx);
            }
            // Every attempt signs in in the browser again: the user may
            // have changed the client or the account since.
            Ok((account, AccountSetupSecret::OAuth2(client))) => {
                self.clear_failure();
                self.start_browser_sign_in(values, Arc::new(account), client, true, window, cx);
            }
            Err(error) => cx.emit(AccountSetupEvent::Error(format!("{error:#}"))),
        }
    }

    /// Save anyway, after a failed sign-in test: stores the account
    /// untested, as someone setting up offline needs. An OAuth2 account
    /// keeps the grant it was tested with, or, when its client or user
    /// name changed since, signs in in the browser again first.
    pub(crate) fn save_anyway(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Editing a stored account's servers saves only what was tested.
        if self.busy() || self.awaiting_confirmation(cx) || self.editing.is_some() {
            return;
        }
        let Some(values) = self.validated(window, cx) else {
            return;
        };
        self.clear_failure();
        if values.use_oauth {
            match zmail_setup::build_account_from_form(&values) {
                Ok((account, AccountSetupSecret::OAuth2(client))) => {
                    let granted = self.authorized.as_ref().is_some_and(|authorized| {
                        authorized.client == client && authorized.username == account.username
                    });
                    if !granted {
                        self.start_browser_sign_in(
                            values,
                            Arc::new(account),
                            client,
                            false,
                            window,
                            cx,
                        );
                        return;
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    cx.emit(AccountSetupEvent::Error(format!("{error:#}")));
                    return;
                }
            }
        }
        self.store(&values, window, cx);
    }

    /// Opens the browser on `client`'s sign-in page and waits for it off
    /// the UI thread. Then tests `account` with the access token
    /// (`test`), or stores it untested (Save anyway).
    fn start_browser_sign_in(
        &mut self,
        values: AccountFormValues,
        account: Arc<NewAccount>,
        client: OAuth2Client,
        test: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.authorized = None;
        let PendingSignIn {
            url,
            cancel,
            finished,
        } = (BrowserAuthorize::get(cx).0)(client);
        cx.open_url(&url);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = finished.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.browser_finished(values, account, result, test, window, cx);
            });
        });
        self.browser = Some(BrowserWait {
            url,
            cancel,
            _task: task,
        });
        cx.notify();
    }

    /// The browser sign-in page, opened again (the browser was closed, or
    /// opened somewhere out of sight).
    pub(crate) fn reopen_browser(&self, cx: &mut Context<Self>) {
        if let Some(browser) = &self.browser {
            cx.open_url(&browser.url);
        }
    }

    /// The browser sign-in's answer: test the account with its access
    /// token (or store it, for Save anyway), or say why it didn't finish.
    /// A failed sign-in stores nothing.
    fn browser_finished(
        &mut self,
        values: AccountFormValues,
        account: Arc<NewAccount>,
        result: Result<(OAuth2Client, TokenSet), String>,
        test: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browser = None;
        match result {
            Ok((client, tokens)) => {
                let secret = Arc::from(tokens.access_token.as_str());
                self.authorized = Some(Authorized {
                    client,
                    username: account.username.clone(),
                    tokens,
                });
                if test {
                    self.start_check(values, account, secret, window, cx);
                } else {
                    self.store(&values, window, cx);
                }
            }
            Err(error) => {
                self.browser_failure = Some(sentence(&error));
                cx.notify();
            }
        }
    }

    /// The form's values when every field checks out; otherwise shows the
    /// errors where they are fixed.
    fn validated(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AccountFormValues> {
        let values = self.form.values(cx);
        let errors = validate_account_form(&values, Check::All);
        if !errors.is_empty() {
            // Server problems are fixed in the manual form; sign-in ones
            // where they were typed.
            let stage = if errors.iter().any(|(field, _)| {
                matches!(
                    field,
                    AccountField::Name
                        | AccountField::Email
                        | AccountField::Password
                        | AccountField::OauthClientId
                        | AccountField::OauthClientSecret
                        | AccountField::OauthAuthorizationEndpoint
                        | AccountField::OauthTokenEndpoint
                        | AccountField::OauthScopes
                )
            }) {
                if self.stage == Stage::GoogleGuide {
                    Stage::GoogleGuide
                } else {
                    self.advanced_open |= values.use_oauth;
                    Stage::Credentials
                }
            } else {
                Stage::Manual
            };
            self.go(stage, window, cx);
            self.show_errors(errors, window, cx);
            return None;
        }
        Some(values)
    }

    /// Tests `account`'s sign-in, the incoming server first, then stores
    /// it as `values` (what was tested, whatever is typed meanwhile), or
    /// shows why it failed.
    fn start_check(
        &mut self,
        values: AccountFormValues,
        account: Arc<NewAccount>,
        secret: Arc<str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let check = SignInCheck::get(cx);
        self.checking = Some((
            CheckPart::Incoming,
            check_label(&account, CheckPart::Incoming),
        ));
        self.check_task = Some(cx.spawn_in(window, async move |this, cx| {
            let mut result = Ok(());
            for part in [CheckPart::Incoming, CheckPart::Outgoing] {
                let Ok(running) = this.update(cx, |this, cx| {
                    this.checking = Some((part, check_label(&account, part)));
                    cx.notify();
                    check.spawn(account.clone(), secret.clone(), part, cx)
                }) else {
                    return;
                };
                result = running.await;
                if result.is_err() {
                    break;
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.check_finished(&values, &account, result, window, cx);
            });
        }));
        cx.notify();
    }

    /// Stops a sign-in test or a browser sign-in that is running.
    fn stop_check(&mut self) {
        self.checking = None;
        self.check_task = None;
        self.browser = None;
    }

    /// The sign-in test's answer: store the account, or show the failure
    /// against the field to fix, where that field is.
    fn check_finished(
        &mut self,
        values: &AccountFormValues,
        account: &NewAccount,
        result: Result<(), CheckFailure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.checking = None;
        self.check_task = None;
        let failure = match result {
            Ok(()) if self.editing.is_some() => {
                self.store_servers(values, cx);
                return;
            }
            Ok(()) => {
                self.store(values, window, cx);
                return;
            }
            Err(failure) => failure,
        };
        let field = match (failure.field(), self.form.protocol) {
            (AccountField::ImapHost, ProtocolKind::Jmap) => AccountField::JmapUrl,
            (field, _) => field,
        };
        let field = if field == AccountField::Password && values.use_oauth && self.editing.is_none()
        {
            // A refused token: the OAuth client is fixed where it was
            // typed, the guide or the sign-in step's Advanced fields.
            if self.stage != Stage::GoogleGuide {
                let guide =
                    self.stage != Stage::Credentials && self.history.contains(&Stage::GoogleGuide);
                self.advanced_open |= !guide;
                self.go(
                    if guide {
                        Stage::GoogleGuide
                    } else {
                        Stage::Credentials
                    },
                    window,
                    cx,
                );
            }
            AccountField::OauthClientId
        } else if field == AccountField::Password
            && self.editing.as_ref().is_some_and(ServerEdit::uses_oauth)
        {
            // An OAuth account's edit has no password: a refused token is
            // for the user name it signed in as (or the JMAP session).
            match self.form.protocol {
                ProtocolKind::Jmap => AccountField::JmapUrl,
                ProtocolKind::Imap | ProtocolKind::Proton => AccountField::ImapUsername,
            }
        } else if field == AccountField::Password {
            // The password is on the sign-in step; the server steps show
            // it as well, so it is fixed without going back.
            self.password_with_servers = true;
            field
        } else {
            if self.stage != Stage::Manual {
                self.go(Stage::Manual, window, cx);
            }
            field
        };
        self.show_errors(vec![(field, failure.summary())], window, cx);
        self.check_help = failure.provider_help(account, values.provider);
        self.check_failure = Some(failure);
        cx.notify();
    }

    /// Stores the account, then moves to the colour step. An OAuth2
    /// account is stored only with the grant from its browser sign-in.
    fn store(&mut self, values: &AccountFormValues, window: &mut Window, cx: &mut Context<Self>) {
        let services = cx.global::<AccountSetupServices>().clone();
        let stored = if values.use_oauth {
            let Some(authorized) = self.authorized.take() else {
                cx.emit(AccountSetupEvent::Error(
                    "Sign in in the browser before the account is added.".to_owned(),
                ));
                return;
            };
            zmail_setup::accounts::store_authorized_account(
                &services.store,
                services.secrets.as_ref(),
                Some(&services.sync_service),
                values,
                &authorized.tokens,
            )
        } else {
            zmail_setup::accounts::store_account(
                &services.store,
                &services.secrets,
                Some(&services.sync_service),
                values,
            )
        };
        match stored {
            Ok((account_id, message)) => {
                self.account_id = Some(account_id);
                self.color = AccountColor::derived(account_id);
                self.history.clear();
                cx.emit(AccountSetupEvent::Added {
                    account_id,
                    message,
                });
                self.go(Stage::Colour, window, cx);
            }
            Err(error) => cx.emit(AccountSetupEvent::Error(error.to_string())),
        }
    }

    /// The colour step: pick a colour.
    pub(crate) fn pick_colour(&mut self, color: AccountColor, cx: &mut Context<Self>) {
        self.color = color;
        cx.notify();
    }

    /// The colour step's Continue: store the colour (only when it differs
    /// from the derived one, so the default stays derived) and start
    /// watching the first sync.
    fn confirm_colour(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account_id) = self.account_id else {
            return;
        };
        let derived = AccountColor::derived(account_id);
        let color = (self.color != derived).then_some(self.color);
        let store = cx.global::<AccountSetupServices>().store.clone();
        if let Err(error) = store.set_account_color(account_id, color) {
            cx.emit(AccountSetupEvent::Error(error.to_string()));
        }
        // The account's colour shows in the sidebar straight away.
        cx.emit(AccountSetupEvent::Added {
            account_id,
            message: String::new(),
        });
        self.go(Stage::Syncing, window, cx);
        self.watch_sync(window, cx);
    }

    /// Re-reads the account's sync status until the first sync finishes.
    fn watch_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_sync(cx);
        self.sync_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(SYNC_POLL_INTERVAL).await;
                let Ok(done) = this.update(cx, |this, cx| {
                    this.refresh_sync(cx);
                    this.sync.done || this.sync.error.is_some()
                }) else {
                    return;
                };
                if done {
                    return;
                }
            }
        }));
    }

    /// Reads the first sync's progress from the store.
    pub(crate) fn refresh_sync(&mut self, cx: &mut Context<Self>) {
        let Some(account_id) = self.account_id else {
            return;
        };
        let store = cx.global::<AccountSetupServices>().store.clone();
        let Some(progress) = zmail_setup::accounts::read_sync_progress(&store, account_id) else {
            return;
        };
        if progress != self.sync {
            self.sync = progress;
            cx.notify();
        }
    }

    /// The last step's Done: the host closes the flow.
    fn finish(&mut self, cx: &mut Context<Self>) {
        self.sync_task = None;
        cx.emit(AccountSetupEvent::Finished {
            account_id: self.account_id,
        });
    }
}
