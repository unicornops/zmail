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
// Modified by UnicornOps on 2026-12-03: one address's keys can be unlocked
// again on their own (`unlock_address`), for an address that changed on
// Proton's side (#718); the unlocked key rings are shared (`Arc`), so a
// session's keys can be updated without copying the rest.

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
//!
//! When an address changes on Proton's side, its keys alone can be unlocked
//! again with the user keys already unlocked ([`unlock_address`]).

use std::{collections::HashMap, sync::Arc};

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
///
/// The key rings are shared, so an account whose address changed can be
/// rebuilt with that address's keys unlocked again and the rest as they
/// were, without copying any secret key.
#[derive(Debug)]
pub struct UnlockedAccount {
    /// The user keys.
    pub user: Arc<KeyRing>,
    /// The address keys, by address ID. Addresses whose keys could not be
    /// unlocked are missing.
    pub addresses: HashMap<String, Arc<KeyRing>>,
    /// Why each address that has keys but none unlocked is missing from
    /// [`UnlockedAccount::addresses`], by address ID.
    pub address_failures: HashMap<String, KeyUnlockError>,
}

/// What unlocking one address's keys found.
#[derive(Debug)]
pub enum AddressUnlock {
    /// At least one of its keys unlocked.
    Unlocked(KeyRing),
    /// It has active keys, and none unlocked: the failure that explains
    /// why.
    Failed(KeyUnlockError),
    /// It has no active key to try.
    NoKeys,
}

/// Unlocks one address's keys with the user keys (token) or the salted
/// key password (legacy), as [`unlock`] does for each address. The user
/// keys have opened, so the password is right: a key that does not
/// unlock is a key error naming the key, never a wrong password.
pub fn unlock_address(
    address: &Address,
    user_keyring: &KeyRing,
    salted_key_pass: &SaltedKeyPass,
) -> AddressUnlock {
    let (keyring, failures) = address
        .keys
        .unlock_each(salted_key_pass.as_bytes(), Some(user_keyring));
    if !keyring.is_empty() {
        return AddressUnlock::Unlocked(keyring);
    }
    match deciding_failure(failures) {
        Some(failure) => AddressUnlock::Failed(failure),
        None => AddressUnlock::NoKeys,
    }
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
        match unlock_address(address, &user_keyring, salted_key_pass) {
            AddressUnlock::Unlocked(keyring) => {
                unlocked.insert(address.id.clone(), Arc::new(keyring));
            }
            AddressUnlock::Failed(failure) => {
                first_failure.get_or_insert_with(|| failure.clone());
                address_failures.insert(address.id.clone(), failure);
            }
            AddressUnlock::NoKeys => {}
        }
    }
    if unlocked.is_empty() {
        return Err(no_address_unlocked(first_failure));
    }
    Ok(UnlockedAccount {
        user: Arc::new(user_keyring),
        addresses: unlocked,
        address_failures,
    })
}

/// The error for an account none of whose addresses unlocked: the first
/// address's failure, if any address had a key to try.
pub fn no_address_unlocked(first_failure: Option<KeyUnlockError>) -> Error {
    match first_failure {
        Some(failure) => Error::KeyUnlock(failure),
        None => Error::Key("failed to unlock any address keys".to_owned()),
    }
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

    /// #718: one address's keys unlock on their own with the user keys,
    /// saying why when none does, and that there was nothing to try when it
    /// has no active key.
    #[test]
    fn unlocks_one_address_with_the_user_keys() {
        let key_pass = SaltedKeyPass::from_secret("password");
        let user_keyring = Keys(vec![key("user", USER_KEY_PASSWORD)])
            .unlock(key_pass.as_bytes(), None)
            .expect("the user key opens");
        let address = |keys| Address {
            id: "addr".to_owned(),
            keys: Keys(keys),
            ..Address::default()
        };

        let unlocked = unlock_address(&address(vec![address_key()]), &user_keyring, &key_pass);
        assert!(
            matches!(&unlocked, AddressUnlock::Unlocked(keyring) if keyring.len() == 1),
            "{unlocked:?}"
        );
        let failed = unlock_address(
            &address(vec![key("garbled", "not a key")]),
            &user_keyring,
            &key_pass,
        );
        let AddressUnlock::Failed(failure) = failed else {
            panic!("expected a failure, got {failed:?}");
        };
        assert_eq!(failure.key_id, "garbled");
        assert_eq!(failure.failure, KeyUnlockFailure::Malformed);
        let mut inactive = key("inactive", USER_KEY_PASSWORD);
        inactive.active = false;
        assert!(matches!(
            unlock_address(&address(vec![inactive]), &user_keyring, &key_pass),
            AddressUnlock::NoKeys
        ));
    }
}
