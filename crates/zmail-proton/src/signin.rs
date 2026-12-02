// Ported from proton-bridge `internal/bridge/user.go` (`LoginAuth`,
// `LoginUser`, `LoginFull`, `loginUser`) at v3.27.2
// (3e9f85aa3c676a573b64b1d90829970ded26dbfa,
// https://github.com/ProtonMail/proton-bridge).
// Copyright (c) 2026 Proton AG. Proton Mail Bridge is free software under the
// GNU General Public License, version 3 or (at your option) any later
// version; this file is part of Zmail and is used under GPL-3.0-only.
// Modified by UnicornOps on 2026-10-21: rewritten in Rust as a step-by-step
// sign-in the onboarding UI drives: each step returns what to ask for next
// instead of calling back for the TOTP code and mailbox password. Human
// verification returns the verify.proton.me URL and the same sign-in
// retries with the token once the user has finished in the browser. A
// security key (FIDO2) without TOTP is refused (Zmail v1 has no FIDO2).
// The session's rotated tokens are tracked until the account is stored.
// Adding the Bridge user (`addUser`) is Zmail's account insert followed
// by `store`.
// Modified by UnicornOps on 2026-11-10: a session that cannot be stored in
// the keychain is signed out on Proton's side, so a failed add leaves no
// session behind.
// Modified by UnicornOps on 2026-11-29: a TOTP code refused with Proton's
// wrong-password code (8002) is worded as a refused code: the password was
// accepted before the code was asked for.

//! Signing in to a Proton account, one step at a time.

use std::sync::{Arc, Mutex as StdMutex};

use anyhow::{Result, anyhow, bail};
use tokio::sync::Mutex;
use zeroize::Zeroizing;
use zmail_proton_api::{
    AddressStatus, Auth, Client, Error, HumanVerification, Manager, PasswordMode, SaltedKeyPass,
};
use zmail_security::SecretStore;

use crate::session::{delete_session, store_new_session};

/// What the sign-in needs next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInStep {
    /// Proton wants proof a person is signing in: open `url` in the
    /// browser, then call [`ProtonSignIn::login`] again.
    HumanVerification {
        /// The verify.proton.me page.
        url: String,
    },
    /// The account has two-factor authentication: ask for the code.
    Totp,
    /// The account has a separate mailbox password: ask for it.
    MailboxPassword,
    /// Signed in, with the account's primary address.
    SignedIn(SignedInAccount),
}

/// The account a sign-in reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedInAccount {
    /// The primary (first enabled) address.
    pub email: String,
    /// Its display name, or the account's.
    pub display_name: String,
}

struct State {
    manager: Manager,
    username: String,
    password: Zeroizing<String>,
    hv: Option<HumanVerification>,
    client: Option<Client>,
    /// The latest session tokens; refreshes during sign-in update them.
    auth: Arc<StdMutex<Option<Auth>>>,
    password_mode: PasswordMode,
    needs_totp: bool,
    key_pass: Option<SaltedKeyPass>,
}

/// A sign-in in progress. Cheap to clone; the clones share the state, and
/// steps run one at a time.
#[derive(Clone)]
pub struct ProtonSignIn {
    state: Arc<Mutex<State>>,
}

impl std::fmt::Debug for ProtonSignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProtonSignIn")
    }
}

impl ProtonSignIn {
    /// Starts a sign-in on `manager` (no network yet).
    pub fn new(manager: Manager, username: &str, password: &str) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                manager,
                username: username.trim().to_owned(),
                password: Zeroizing::new(password.to_owned()),
                hv: None,
                client: None,
                auth: Arc::new(StdMutex::new(None)),
                password_mode: PasswordMode::One,
                needs_totp: false,
                key_pass: None,
            })),
        }
    }

    /// Signs in with the username and password (`LoginAuth`), with the
    /// human verification token when an earlier attempt asked for one.
    pub async fn login(&self) -> Result<SignInStep> {
        let mut state = self.state.lock().await;
        if state.client.is_some() {
            return next_step(&mut state).await;
        }
        let result = state
            .manager
            .login_with_hv(&state.username, &state.password, state.hv.as_ref())
            .await;
        let (client, auth) = match result {
            Ok(session) => session,
            Err(error) => {
                if let Some(hv) = error.human_verification() {
                    let hv = hv?;
                    let url = hv.verify_url();
                    state.hv = Some(hv);
                    return Ok(SignInStep::HumanVerification { url });
                }
                return Err(sign_in_error(error));
            }
        };
        if auth.two_fa.enabled.has_fido2() && !auth.two_fa.enabled.has_totp() {
            let _ = client.auth_delete().await;
            bail!(
                "this Proton account signs in with a security key, which Zmail does not support yet; add an authenticator app (TOTP) to the account to use it here"
            );
        }
        state.needs_totp = auth.two_fa.enabled.has_totp();
        state.password_mode = auth.password_mode;
        let tokens = state.auth.clone();
        client.add_auth_handler(move |auth| {
            *tokens
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(auth.clone());
        });
        *state
            .auth
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(auth);
        state.client = Some(client);
        next_step(&mut state).await
    }

    /// Completes two-factor authentication with a TOTP code (`Auth2FA`).
    /// A wrong code can be tried again.
    pub async fn submit_totp(&self, code: &str) -> Result<SignInStep> {
        let mut state = self.state.lock().await;
        let client = state
            .client
            .as_ref()
            .ok_or_else(|| anyhow!("sign in with the password first"))?;
        client
            .auth_2fa(code.trim())
            .await
            .map_err(|error| match error {
                // The password was accepted before the code was asked for,
                // so a "wrong password" answer here is about the code.
                Error::Api(_) | Error::PasswordWrong(_) => {
                    anyhow!("Proton did not accept that code: {error}")
                }
                other => sign_in_error(other),
            })?;
        state.needs_totp = false;
        next_step(&mut state).await
    }

    /// Unlocks the keys with the mailbox password (two-password mode). A
    /// wrong password can be tried again.
    pub async fn submit_mailbox_password(&self, password: &str) -> Result<SignInStep> {
        let mut state = self.state.lock().await;
        if state.needs_totp {
            bail!("enter the two-factor code first");
        }
        let password = Zeroizing::new(password.to_owned());
        login_user(&mut state, &password).await
    }

    /// Stores the session for `account_id` in the keychain: the UID, the
    /// current refresh token and the salted key password (Bridge's
    /// `addUser` writing its vault).
    ///
    /// If the keychain refuses, the account cannot be kept, so the session
    /// is signed out on Proton's side (best effort) and whatever was
    /// written is removed again: a failed add leaves no live session.
    pub async fn store(&self, secrets: &dyn SecretStore, account_id: i64) -> Result<()> {
        let mut state = self.state.lock().await;
        let key_pass = state
            .key_pass
            .as_ref()
            .ok_or_else(|| anyhow!("the sign-in has not finished"))?;
        let auth = state
            .auth
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or_else(|| anyhow!("the sign-in has not finished"))?;
        let stored = store_new_session(secrets, account_id, &auth, key_pass);
        if stored.is_err() {
            let _ = delete_session(secrets, account_id);
            // The session is ending: it must not be stored later.
            state.key_pass = None;
            if let Some(client) = state.client.take() {
                let _ = client.auth_delete().await;
                client.close();
            }
        }
        stored
    }

    /// Gives up: signs the session out on Proton's side (`AuthDelete`).
    pub async fn abort(&self) {
        let mut state = self.state.lock().await;
        if let Some(client) = state.client.take() {
            let _ = client.auth_delete().await;
            client.close();
        }
    }
}

/// What comes after the password or the TOTP code (`LoginFull`).
async fn next_step(state: &mut State) -> Result<SignInStep> {
    if state.needs_totp {
        return Ok(SignInStep::Totp);
    }
    match state.password_mode {
        PasswordMode::Two => Ok(SignInStep::MailboxPassword),
        PasswordMode::One => {
            let password = state.password.clone();
            login_user(state, &password).await
        }
    }
}

/// Checks the key password against the user keys and reads the account's
/// primary address (`loginUser`). A wrong key password can be retried;
/// any other failure signs the session out, as Bridge's `LoginUser` does.
async fn login_user(state: &mut State, key_pass: &str) -> Result<SignInStep> {
    let client = state
        .client
        .as_ref()
        .ok_or_else(|| anyhow!("sign in with the password first"))?;
    let result = async {
        let user = client.get_user().await?;
        let salted = client.salted_key_pass(&user, key_pass).await?;
        let addresses = client.get_addresses().await?;
        Ok::<_, Error>((user, salted, addresses))
    }
    .await;
    let (user, salted, mut addresses) = match result {
        Ok(found) => found,
        Err(Error::KeyPasswordWrong) => bail!("that mailbox password is wrong"),
        Err(error) => {
            if let Some(client) = state.client.take() {
                let _ = client.auth_delete().await;
                client.close();
            }
            return Err(sign_in_error(error));
        }
    };
    addresses.sort_by_key(|address| address.order);
    let primary = addresses
        .iter()
        .find(|address| address.status == AddressStatus::ENABLED)
        .ok_or_else(|| anyhow!("the Proton account has no enabled address"))?;
    let display_name = if primary.display_name.is_empty() {
        user.display_name.clone()
    } else {
        primary.display_name.clone()
    };
    let account = SignedInAccount {
        email: primary.email.clone(),
        display_name,
    };
    state.key_pass = Some(salted);
    Ok(SignInStep::SignedIn(account))
}

/// A user-facing message for a sign-in failure.
fn sign_in_error(error: Error) -> anyhow::Error {
    match error {
        Error::PasswordWrong(_) => anyhow!("the Proton username or password is wrong"),
        Error::PaidPlanRequired(_) => {
            anyhow!("Proton only allows third-party mail clients on paid plans")
        }
        Error::AppVersion(_) => anyhow!(
            "Proton did not accept this version of Zmail; Proton may be blocking third-party clients"
        ),
        other => anyhow!(other),
    }
}

#[cfg(test)]
mod tests {
    use zmail_proton_api::{AppVersion, ClientConfig};
    use zmail_security::{InMemorySecretStore, SecretSlot};

    use super::*;

    /// A keychain that takes the session UID and refuses the rest.
    #[derive(Default)]
    struct RefusesTokens(InMemorySecretStore);

    impl SecretStore for RefusesTokens {
        fn set_account_secret(&self, account_id: i64, secret: &str) -> Result<()> {
            self.0.set_account_secret(account_id, secret)
        }

        fn get_account_secret(&self, account_id: i64) -> Result<Zeroizing<String>> {
            self.0.get_account_secret(account_id)
        }

        fn delete_account_secret(&self, account_id: i64) -> Result<()> {
            self.0.delete_account_secret(account_id)
        }

        fn set_account_secret_in_slot(
            &self,
            account_id: i64,
            slot: SecretSlot,
            secret: &str,
        ) -> Result<()> {
            if slot == SecretSlot::ProtonUid {
                self.0.set_account_secret_in_slot(account_id, slot, secret)
            } else {
                bail!("the keychain is locked")
            }
        }

        fn get_account_secret_from_slot(
            &self,
            account_id: i64,
            slot: SecretSlot,
        ) -> Result<Zeroizing<String>> {
            self.0.get_account_secret_from_slot(account_id, slot)
        }

        fn delete_account_secret_in_slot(&self, account_id: i64, slot: SecretSlot) -> Result<()> {
            self.0.delete_account_secret_in_slot(account_id, slot)
        }
    }

    const USER_KEY_ID: &str =
        "aTdvCsWuv2V_YQQ5nLKsWPkHWMrlHfUxL9aTWakz6blhwI0q_j4MKnxO29xMQ4slCRvo3lFLE8ljb3kvMP2PQQ==";

    /// A sign-in waiting for the mailbox password, against a server whose
    /// user has one key, `private_key`, salted for "password".
    async fn at_the_mailbox_password(
        private_key: &'static str,
    ) -> (zmail_proton_api::mock::MockServer, ProtonSignIn) {
        use zmail_proton_api::mock::{MockServer, Reply};

        let server = MockServer::start(move |request, _| match request.path.as_str() {
            "/core/v4/users" => Reply::json(
                200,
                serde_json::json!({"Code": 1000, "User": {"ID": "user-1", "Name": "zmail", "Keys": [
                    {"ID": USER_KEY_ID, "PrivateKey": private_key, "Primary": 1, "Active": 1, "Flags": 3},
                ]}}),
            ),
            "/core/v4/keys/salts" => Reply::json(
                200,
                serde_json::json!({"Code": 1000, "KeySalts": [
                    {"ID": USER_KEY_ID, "KeySalt": "6bIzN4A8bOwmsiEuCPj74g=="},
                ]}),
            ),
            _ => Reply::json(200, serde_json::json!({"Code": 1000})),
        })
        .await;
        let manager =
            Manager::new(zmail_proton_api::mock::config(&server.url, None)).expect("manager");
        let client = manager.new_client("uid", "access", "refresh");
        let sign_in = ProtonSignIn::new(manager, "zmail", "login password");
        {
            let mut state = sign_in.state.lock().await;
            state.client = Some(client);
            state.password_mode = PasswordMode::Two;
        }
        (server, sign_in)
    }

    /// #694: a mailbox password that does not decrypt the user key is a
    /// wrong password, which can be tried again.
    #[tokio::test]
    async fn a_wrong_mailbox_password_can_be_tried_again() {
        let (_server, sign_in) = at_the_mailbox_password(include_str!(
            "../../zmail-proton-api/src/testdata/keys/user-key-salted.asc"
        ))
        .await;
        let error = sign_in
            .submit_mailbox_password("not the password")
            .await
            .expect_err("wrong password");
        assert_eq!(format!("{error:#}"), "that mailbox password is wrong");
        assert!(sign_in.state.lock().await.client.is_some());
    }

    /// #694: a user key that does not unlock for another reason is a key
    /// error naming the key, and ends the sign-in, as any other failure.
    #[tokio::test]
    async fn a_key_error_is_not_called_a_wrong_mailbox_password() {
        let (_server, sign_in) = at_the_mailbox_password("not a key").await;
        let error = sign_in
            .submit_mailbox_password("password")
            .await
            .expect_err("key error");
        let text = format!("{error:#}");
        assert!(
            text.starts_with(&format!(
                "Proton key with ID {USER_KEY_ID} could not be unlocked: Zmail could not read it ("
            )),
            "{text}"
        );
        assert!(!text.contains("password is wrong"), "{text}");
        assert!(sign_in.state.lock().await.client.is_none());
    }

    /// A session the keychain will not keep is given up whole: what was
    /// written is removed, and the sign-in drops its client (which is
    /// signed out on Proton's side first; that call needs the harness).
    #[tokio::test]
    async fn a_session_that_cannot_be_stored_leaves_nothing_behind() {
        let manager = Manager::new(
            ClientConfig::production(AppVersion::zmail("0.0.1").expect("version")).expect("config"),
        )
        .expect("manager");
        let sign_in = ProtonSignIn::new(manager, "zmail", "password");
        {
            let mut state = sign_in.state.lock().await;
            state.key_pass = Some(SaltedKeyPass::from_secret("salted"));
            *state.auth.lock().expect("auth") = Some(Auth {
                uid: "uid-1".to_owned(),
                access_token: "access".to_owned().into(),
                refresh_token: "refresh".to_owned().into(),
                ..Auth::default()
            });
        }

        let secrets = RefusesTokens::default();
        let error = sign_in.store(&secrets, 7).await.expect_err("refused");
        assert!(format!("{error:#}").contains("the keychain is locked"));
        assert!(
            secrets
                .get_account_secret_from_slot(7, SecretSlot::ProtonUid)
                .is_err(),
            "the UID written before the failure is removed again"
        );
        assert!(sign_in.state.lock().await.client.is_none());

        // The session was given up, so it cannot be stored afterwards.
        let secrets = InMemorySecretStore::default();
        assert!(sign_in.store(&secrets, 7).await.is_err());
        assert!(!crate::session::has_session(&secrets, 7));
    }
}
