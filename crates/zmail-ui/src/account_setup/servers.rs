//! Editing a stored account's server settings in the add-account flow's
//! manual form (#469), opened from Settings → Accounts' Server Settings….
//!
//! The form is filled from the account (`zmail_setup::servers`), with the
//! protocol fixed and the password field under the servers: left empty,
//! the saved password is used for the connection test and kept. Save runs
//! the same connection test as adding an account; only when it passes are
//! the settings stored, in one transaction, and the account reconnects.
//! A failed test changes nothing and offers no Save anyway. When the new
//! settings may be another mailbox (a new host or user name), a warning
//! above the form says that the mail downloads again.
//!
//! An account that signs in through a custom OAuth service has no
//! password field: Save first signs in through that service with the
//! account's saved grant, off the UI thread, and tests the new settings
//! with the access token it gets.

use std::sync::Arc;

use gpui::{AppContext as _, Context, Window};
use zmail_setup::{AccountFormValues, check::CheckPart, servers::ServerEdit};
use zmail_store::ServerSettings;

use super::{AccountField, AccountSetupEvent, AccountSetupServices, Stage};

/// What the progress line says while an OAuth account signs in through
/// its OAuth service, before the servers are tested.
const OAUTH_SIGN_IN_LABEL: &str = "Signing in through the account's OAuth service";
use crate::account_setup::AccountSetupView;

impl AccountSetupView {
    /// Opens the manual form on `account_id`'s server settings, or says
    /// why they can't be edited.
    pub(crate) fn edit_servers(
        &mut self,
        account_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let store = cx.global::<AccountSetupServices>().store.clone();
        let edit = match ServerEdit::open(&store, account_id) {
            Ok(edit) => edit,
            Err(reason) => {
                cx.emit(AccountSetupEvent::Error(reason));
                return;
            }
        };
        let filled = edit.form();
        self.stop_check();
        self.check_failure = None;
        self.form.errors.clear();
        self.form.set_provider(None, cx);
        self.form.use_oauth = false;
        self.form.allow_cleartext = filled.allow_cleartext;
        self.form.update(cx, |values| *values = filled);
        self.sync_selects(cx);
        self.discovery = None;
        self.found = None;
        // An OAuth account signs in through its OAuth service instead.
        self.password_with_servers = !edit.uses_oauth();
        self.editing = Some(edit);
        self.servers_blocked = None;
        self.history.clear();
        self.stage = Stage::Manual;
        self.focus_stage(window, cx);
        cx.notify();
    }

    /// The account whose servers this flow edits, if it does.
    pub(crate) fn editing_servers(&self) -> Option<&ServerEdit> {
        self.editing.as_ref()
    }

    /// Whether saving the form as it stands downloads the mail again.
    pub(crate) fn edit_resets_mail(&self, values: &AccountFormValues) -> bool {
        self.editing
            .as_ref()
            .is_some_and(|edit| edit.resets_mail(values))
    }

    /// Save: checks the form, then tests the new settings with the typed
    /// password or the saved one. [`AccountSetupView::check_finished`]
    /// saves them once the test passes.
    pub(super) fn save_servers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.editing.clone() else {
            return;
        };
        let values = self.form.values(cx);
        let errors = edit.validate(&values);
        if !errors.is_empty() {
            self.show_errors(errors, window, cx);
            return;
        }
        let store = cx.global::<AccountSetupServices>().store.clone();
        self.servers_blocked = edit.reset_blocker(&store, &values);
        if self.servers_blocked.is_some() {
            cx.notify();
            return;
        }
        let settings = match edit.settings(&values) {
            Ok(settings) => settings,
            Err(error) => {
                cx.emit(AccountSetupEvent::Error(format!("{error:#}")));
                return;
            }
        };
        let secrets = cx.global::<AccountSetupServices>().secrets.clone();
        if edit.uses_oauth() {
            return self.sign_in_through_oauth(edit, values, settings, window, cx);
        }
        let secret = match zmail_setup::servers::sign_in_secret(
            secrets.as_ref(),
            edit.account_id,
            &values,
        ) {
            Ok(secret) => secret,
            Err(error) => {
                self.show_errors(
                    vec![(AccountField::Password, format!("{error:#}"))],
                    window,
                    cx,
                );
                return;
            }
        };
        self.check_failure = None;
        let account = Arc::new(edit.check_account(&settings));
        // The test runs off the UI thread with its own copy (not wiped).
        let secret = Arc::from(secret.as_str());
        self.start_check(values, account, secret, window, cx);
    }

    /// Save for an OAuth account: signs in through the account's own
    /// OAuth service with its saved grant, off the UI thread, then tests
    /// the new settings with the access token. When the service doesn't
    /// sign in, nothing is tested or changed, and the banner above the
    /// form says why.
    fn sign_in_through_oauth(
        &mut self,
        edit: ServerEdit,
        values: AccountFormValues,
        settings: ServerSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let services = cx.global::<AccountSetupServices>().clone();
        self.check_failure = None;
        self.checking = Some((CheckPart::Incoming, OAUTH_SIGN_IN_LABEL.to_owned()));
        let account_id = edit.account_id;
        let signed_in = cx.background_spawn(async move {
            zmail_setup::servers::oauth_sign_in(
                &services.store,
                services.secrets.as_ref(),
                account_id,
            )
        });
        self.check_task = Some(cx.spawn_in(window, async move |this, cx| {
            let token = signed_in.await;
            let _ = this.update_in(cx, |this, window, cx| match token {
                Ok(token) => {
                    let account = Arc::new(edit.check_account(&settings));
                    // The test runs off the UI thread with its own copy
                    // (not wiped).
                    let secret = Arc::from(token.as_str());
                    this.start_check(values, account, secret, window, cx);
                }
                Err(error) => {
                    this.checking = None;
                    this.check_task = None;
                    let error = format!("{error:#}");
                    this.servers_blocked = Some(format!(
                        "{} {}.",
                        zmail_setup::servers::NOTHING_CHANGED,
                        error.trim_end_matches('.')
                    ));
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// The test passed: stores the settings, tells every window, and
    /// closes the flow. A failure to store them changes nothing.
    pub(super) fn store_servers(&mut self, values: &AccountFormValues, cx: &mut Context<Self>) {
        let Some(edit) = self.editing.clone() else {
            return;
        };
        let services = cx.global::<AccountSetupServices>().clone();
        match zmail_setup::servers::save(
            &services.store,
            services.secrets.as_ref(),
            Some(&services.sync_service),
            &edit,
            values,
        ) {
            Ok(message) => {
                self.form.set_text(AccountField::Password, "", cx);
                cx.defer(move |cx| super::window::show_status_everywhere(&message, cx));
                cx.emit(AccountSetupEvent::Finished {
                    account_id: Some(edit.account_id),
                });
            }
            Err(error) => cx.emit(AccountSetupEvent::Error(format!("{error:#}"))),
        }
    }
}
