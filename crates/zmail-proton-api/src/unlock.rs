// Ported from go-proton-api `unlock.go` at
// 8a62023d3e38cb29749bcfc01bf44eafda6cec82
// (https://github.com/ProtonMail/go-proton-api), Copyright (c) 2020 James
// Houlahan, Copyright (c) 2022 Proton AG, MIT License
// (crates/zmail-proton-api/LICENSE-MIT); and from proton-bridge
// `internal/bridge/user.go` (`LoginFull` key password choice and
// `loginUser` salting) at v3.27.2
// (3e9f85aa3c676a573b64b1d90829970ded26dbfa), Copyright (c) 2026 Proton AG,
// GPL-3.0-or-later, used under GPL-3.0-only.
// Modified by UnicornOps on 2026-10-20: rewritten in Rust on rPGP. Address
// keys are unlocked one after another rather than in parallel.
// Modified by UnicornOps on 2026-12-02: only a key password that does not
// decrypt the user keys is reported as wrong; other failures name the key
// and say why (#694). Once the user keys open, an address key that does
// not unlock is a key error, never a wrong password, and the reason is kept
// in `UnlockedAccount::address_failures`.

//! Unlocking an account: the user keys, then each address's keys.
//!
//! The order follows Bridge:
//!
//! 1. Pick the key password: the login password in one-password mode, or
//!    the separate mailbox password in two-password mode ([`key_password`]).
//! 2. Salt it with the primary user key's salt ([`Client::salted_key_pass`]);
//!    this is the secret Zmail stores, never the password.
//! 3. Unlock the user keys with it, then every address's keys with the user
//!    keys (token) or the salted key password (legacy) ([`unlock`]).

use std::collections::HashMap;

use crate::{
    address::Address,
    client::Client,
    keyring::{KeyRing, KeyUnlockError, deciding_failure},
    manager_auth::PasswordMode,
    response::Error,
    salt::SaltedKeyPass,
    user::User,
};

/// Picks the password that unlocks the keys (Bridge's `LoginFull`): the
/// login password in one-password mode, the mailbox password in
/// two-password mode.
pub fn key_password<'a>(
    mode: PasswordMode,
    login_password: &'a str,
    mailbox_password: Option<&'a str>,
) -> Result<&'a str, Error> {
    match mode {
        PasswordMode::One => Ok(login_password),
        PasswordMode::Two => mailbox_password.ok_or(Error::MailboxPasswordRequired),
    }
}

impl Client {
    /// Salts the key password with the primary user key's salt (Bridge's
    /// `loginUser`) and checks that it unlocks the user keys.
    ///
    /// Fails with [`Error::KeyPasswordWrong`] only when the password does
    /// not decrypt the user keys (Bridge says so for every failure); a key
    /// that does not unlock for another reason is [`Error::KeyUnlock`].
    pub async fn salted_key_pass(
        &self,
        user: &User,
        key_pass: &str,
    ) -> Result<SaltedKeyPass, Error> {
        let primary = user
            .keys
            .primary()
            .ok_or_else(|| Error::Key("the user has no primary key".to_owned()))?;
        let salts = self.get_salts().await?;
        let salted = salts.salt_for_key(key_pass, &primary.id)?;
        user.keys.unlock(salted.as_bytes(), None)?;
        Ok(salted)
    }
}

/// The unlocked user keys and, per address ID, that address's keys.
#[derive(Debug)]
pub struct UnlockedAccount {
    /// The user keys.
    pub user: KeyRing,
    /// The address keys, by address ID. Addresses whose keys could not be
    /// unlocked are missing.
    pub addresses: HashMap<String, KeyRing>,
    /// Why each address that has keys but none unlocked is missing from
    /// [`UnlockedAccount::addresses`], by address ID.
    pub address_failures: HashMap<String, KeyUnlockError>,
}

/// Unlocks the user keys, then the address keys (`Unlock`). Fails if no
/// user key or no address key unlocks.
///
/// A key password that does not decrypt the user keys is
/// [`Error::KeyPasswordWrong`]. Once the user keys have opened, the
/// password is known to be right, so an address key that does not unlock
/// is an [`Error::KeyUnlock`] naming the key, even when it is locked with
/// another password (a legacy key).
pub fn unlock(
    user: &User,
    addresses: &[Address],
    salted_key_pass: &SaltedKeyPass,
) -> Result<UnlockedAccount, Error> {
    let user_keyring = user.keys.unlock(salted_key_pass.as_bytes(), None)?;
    let mut unlocked = HashMap::new();
    let mut address_failures = HashMap::new();
    let mut first_failure = None;
    for address in addresses {
        let (keyring, failures) = address
            .keys
            .unlock_each(salted_key_pass.as_bytes(), Some(&user_keyring));
        if !keyring.is_empty() {
            unlocked.insert(address.id.clone(), keyring);
        } else if let Some(failure) = deciding_failure(failures) {
            first_failure.get_or_insert_with(|| failure.clone());
            address_failures.insert(address.id.clone(), failure);
        }
    }
    if unlocked.is_empty() {
        return Err(match first_failure {
            Some(failure) => Error::KeyUnlock(failure),
            None => Error::Key("failed to unlock any address keys".to_owned()),
        });
    }
    Ok(UnlockedAccount {
        user: user_keyring,
        addresses: unlocked,
        address_failures,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        address::Address,
        keyring::{KeyUnlockFailure, Keys, tests::*},
        user::User,
    };

    fn user(keys: Keys) -> User {
        User {
            id: "user".to_owned(),
            keys,
            ..User::default()
        }
    }

    #[test]
    fn picks_the_key_password_by_mode() {
        assert_eq!(
            key_password(PasswordMode::One, "login", None).ok(),
            Some("login")
        );
        assert_eq!(
            key_password(PasswordMode::One, "login", Some("mailbox")).ok(),
            Some("login")
        );
        assert_eq!(
            key_password(PasswordMode::Two, "login", Some("mailbox")).ok(),
            Some("mailbox")
        );
        assert!(matches!(
            key_password(PasswordMode::Two, "login", None),
            Err(Error::MailboxPasswordRequired)
        ));
    }

    #[test]
    fn unlocks_user_then_address_keys() {
        // The user key opens with "password" here, so the fixture's token
        // address key can be unlocked through it; a second address with a
        // legacy key and a third with nothing usable are also present.
        let account = unlock(
            &user(Keys(vec![key("user", USER_KEY_PASSWORD)])),
            &[
                Address {
                    id: "addr-token".to_owned(),
                    keys: Keys(vec![address_key()]),
                    ..Address::default()
                },
                Address {
                    id: "addr-legacy".to_owned(),
                    keys: Keys(vec![key("legacy", USER_KEY_PASSWORD)]),
                    ..Address::default()
                },
                Address {
                    id: "addr-locked".to_owned(),
                    keys: Keys(vec![key("locked", USER_KEY_SALTED)]),
                    ..Address::default()
                },
            ],
            &SaltedKeyPass::from_secret("password"),
        )
        .expect("unlock");
        assert_eq!(account.user.len(), 1);
        let mut ids: Vec<&str> = account.addresses.keys().map(String::as_str).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["addr-legacy", "addr-token"]);
    }

    #[test]
    fn fails_without_user_or_address_keys() {
        // The user keys open, but there is no address to unlock.
        let error = unlock(
            &user(Keys(vec![key("user", USER_KEY_PASSWORD)])),
            &[],
            &SaltedKeyPass::from_secret("password"),
        )
        .expect_err("no addresses");
        assert!(error.to_string().contains("address keys"));
        // No user key opens.
        let salted = salted_password();
        let error = unlock(
            &user(Keys(vec![key("user", USER_KEY_PASSWORD)])),
            &[],
            &salted,
        )
        .expect_err("no user key");
        assert!(matches!(error, Error::KeyPasswordWrong), "{error:?}");
        assert_eq!(error.to_string(), "the Proton mailbox password is wrong");
        // An address with no active key has nothing to report.
        let mut inactive = key("inactive", USER_KEY_PASSWORD);
        inactive.active = false;
        let error = unlock(
            &user(Keys(vec![key(USER_KEY_ID, USER_KEY_SALTED)])),
            &[Address {
                id: "addr".to_owned(),
                keys: Keys(vec![inactive]),
                ..Address::default()
            }],
            &salted,
        )
        .expect_err("no address key");
        assert!(error.to_string().contains("address keys"), "{error}");
    }

    /// #694: once the user key opens, the password is right. An address
    /// key that then does not open with it (a legacy key locked with
    /// another password) is a key error naming that key, not a wrong
    /// password.
    #[test]
    fn an_address_key_failing_after_the_user_key_opens_is_not_a_wrong_password() {
        let salted = salted_password();
        let error = unlock(
            &user(Keys(vec![key(USER_KEY_ID, USER_KEY_SALTED)])),
            &[Address {
                id: "addr".to_owned(),
                keys: Keys(vec![key("legacy", USER_KEY_PASSWORD)]),
                ..Address::default()
            }],
            &salted,
        )
        .expect_err("no address key");
        let Error::KeyUnlock(failure) = &error else {
            panic!("expected a key error, got {error:?}");
        };
        assert_eq!(failure.key_id, "legacy");
        assert_eq!(failure.failure, KeyUnlockFailure::WrongPassphrase);
        let text = error.to_string();
        assert!(
            text.contains(
                "could not be unlocked: it is locked with a different password from the user keys"
            ),
            "{text}"
        );
        assert!(!text.contains("password is wrong"), "{text}");
    }

    /// #694: when some addresses unlock and others do not, the account
    /// unlocks, and the reason for each missing address is kept for the
    /// error a send from it gives.
    #[test]
    fn keeps_why_an_address_did_not_unlock() {
        let account = unlock(
            &user(Keys(vec![key("user", USER_KEY_PASSWORD)])),
            &[
                Address {
                    id: "addr-token".to_owned(),
                    keys: Keys(vec![address_key()]),
                    ..Address::default()
                },
                Address {
                    id: "addr-garbled".to_owned(),
                    keys: Keys(vec![key("garbled", "not a key")]),
                    ..Address::default()
                },
            ],
            &SaltedKeyPass::from_secret("password"),
        )
        .expect("unlock");
        let ids: Vec<&str> = account.addresses.keys().map(String::as_str).collect();
        assert_eq!(ids, ["addr-token"]);
        let failure = account
            .address_failures
            .get("addr-garbled")
            .expect("the reason is kept");
        assert_eq!(failure.key_id, "garbled");
        assert_eq!(failure.failure, KeyUnlockFailure::Malformed);
        assert_eq!(account.address_failures.len(), 1);
    }
}
