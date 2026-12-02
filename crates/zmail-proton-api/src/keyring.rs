// Ported from go-proton-api `keyring.go` (`Key`, `Keys`, `Unlock`,
// `TryUnlock`, `getPassphraseFromToken`, `unlock`) and `keys_types.go`
// (`KeyState`) at 8a62023d3e38cb29749bcfc01bf44eafda6cec82
// (https://github.com/ProtonMail/go-proton-api).
// Copyright (c) 2020 James Houlahan, Copyright (c) 2022 Proton AG.
// Licensed under the MIT License; see crates/zmail-proton-api/LICENSE-MIT.
// Modified by UnicornOps on 2026-10-20: rewritten in Rust on rPGP (`pgp`)
// instead of gopenpgp (ADR 0004). Keys stay armored until unlocked, and
// unlocking removes the password from every secret (sub)key. Upstream
// relies on go-crypto validating private key material when it is
// decrypted; rPGP does not, so `check_key` signs and verifies (and
// encrypts and decrypts) a probe with each unlocked key to catch key
// overwriting. `Primary` and `ByID` return `Option` instead of panicking.
// `ExtractSignatures`, `DecodeKeyPacket` and key list signing are not
// ported.
// Modified by UnicornOps on 2026-10-24: hands rPGP the rand 0.10 thread RNG
// that the rpgp/rpgp#573 fork (RustCrypto 0.14 stack) takes; no change in
// behaviour.
// Modified by UnicornOps on 2026-10-24: a key's self-signatures are checked
// before it is unlocked, as go-crypto does when it reads a key (`cert.rs`):
// parts that do not verify and public-only subkeys are dropped, and a key
// without a valid self-signature does not unlock. Detached signatures are
// only checked with keys whose self-signature allows signing.
// Modified by UnicornOps on 2026-11-10: a key only unlocks when its primary
// key and every secret subkey is password-protected. gopenpgp's
// `Key.Unlock` refuses a key with no protected part ("key is not locked");
// rPGP's `remove_password` leaves unprotected material as it is, so without
// the check any passphrase would "unlock" a key the server made up. Zmail
// is stricter than upstream for a key with some parts protected and some
// not, which gopenpgp accepts. Decrypted data is read up to a limit, so a
// compressed message cannot expand without bound (`MAX_DECRYPTED_BYTES`).
// Modified by UnicornOps on 2026-12-02: a key that does not unlock says why
// (`KeyUnlockError`) instead of every failure reading as a wrong password,
// as it does in Bridge (#694). Only a passphrase that does not decrypt the
// secret material is a wrong password; `Keys::unlock` reports one only when
// no key's secret material opened with it.

//! User and address keys, and unlocking them into a [`KeyRing`].
//!
//! User keys are locked with the salted key password. Address keys are
//! either locked with a random token that is encrypted to, and signed by,
//! the user keys, or (on older "legacy" accounts) with the salted key
//! password itself.

use std::{fmt, io::Read};

use pgp::{
    composed::{Deserializable, DetachedSignature, Message, MessageBuilder, SignedSecretKey},
    crypto::{hash::HashAlgorithm, sym::SymmetricKeyAlgorithm},
    types::{
        EncryptionKey, KeyDetails, Password, S2kParams, SecretParams, SigningKey, VerifyingKey,
    },
};
use serde::{Deserialize, Deserializer};
use zeroize::Zeroizing;

use crate::{boolean::api_bool, cert, response::Error};

/// rPGP's RSA private-key operations are blinded (#681). `rsa` blinds
/// `PrivateKey::decrypt`, which rPGP decrypts every RSA session key and
/// key token with, and PKCS#1 v1.5 signing, with the operating system's
/// RNG only when its `getrandom` feature is on. rPGP turns `rsa`'s
/// default features off; the workspace turns that one back on, and
/// feature unification gives rPGP's `rsa` the same build. `pss_sign` is
/// behind the same feature, so naming it here turns losing the feature
/// into a build error instead of a silent return to unblinded RSA (ADR
/// 0004, "RUSTSEC-2023-0071").
const _: fn(&rsa::PrivateKey, &[u8]) -> rsa::Result<Vec<u8>> =
    rsa::PrivateKey::pss_sign::<rsa::sha2::Sha256>;

/// Key flags (go-proton-api's `KeyState`, a bit set).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct KeyFlags(pub u32);

impl KeyFlags {
    /// The key is not compromised: signatures from it can be trusted.
    pub const TRUSTED: u32 = 1;
    /// The key is still in use: mail can be encrypted to it.
    pub const ACTIVE: u32 = 2;

    /// Whether signatures from the key can be trusted.
    pub fn is_trusted(self) -> bool {
        self.0 & Self::TRUSTED != 0
    }

    /// Whether mail can be encrypted to the key.
    pub fn is_active(self) -> bool {
        self.0 & Self::ACTIVE != 0
    }
}

/// A locked private key as the API returns it.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct Key {
    /// Key ID.
    #[serde(rename = "ID")]
    pub id: String,
    /// The armored, password-protected private key.
    #[serde(rename = "PrivateKey")]
    pub private_key: String,
    /// For address keys: the key's passphrase, encrypted to the user keys.
    #[serde(rename = "Token", default, deserialize_with = "non_empty")]
    pub token: Option<String>,
    /// For address keys: the user keys' signature over the token.
    #[serde(rename = "Signature", default, deserialize_with = "non_empty")]
    pub signature: Option<String>,
    /// Whether this is the primary key.
    #[serde(rename = "Primary", default, deserialize_with = "api_bool")]
    pub primary: bool,
    /// Whether the key is active; inactive keys are never unlocked.
    #[serde(rename = "Active", default, deserialize_with = "api_bool")]
    pub active: bool,
    /// Key flags.
    #[serde(rename = "Flags", default)]
    pub flags: KeyFlags,
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Key")
            .field("id", &self.id)
            .field("has_token", &self.token.is_some())
            .field("primary", &self.primary)
            .field("active", &self.active)
            .field("flags", &self.flags)
            .finish_non_exhaustive()
    }
}

fn non_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.filter(|value| !value.is_empty()))
}

/// A list of keys (go-proton-api's `Keys`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Keys(pub Vec<Key>);

impl Keys {
    /// The primary key, if any (`Primary`).
    pub fn primary(&self) -> Option<&Key> {
        self.0.iter().find(|key| key.primary)
    }

    /// The key with the given ID, if any (`ByID`).
    pub fn by_id(&self, key_id: &str) -> Option<&Key> {
        self.0.iter().find(|key| key.id == key_id)
    }

    /// Unlocks every active key that opens with `passphrase` (or, for
    /// address keys with a token, with `user_keyring`), skipping the rest.
    /// Fails if none unlock (`Unlock`): with [`Error::KeyPasswordWrong`]
    /// when the passphrase is what failed, otherwise with
    /// [`Error::KeyUnlock`] naming the key that explains it (a key that
    /// opened and failed its check, else the primary key).
    pub fn unlock(
        &self,
        passphrase: &[u8],
        user_keyring: Option<&KeyRing>,
    ) -> Result<KeyRing, Error> {
        let (keyring, failures) = self.unlock_each(passphrase, user_keyring);
        if !keyring.is_empty() {
            return Ok(keyring);
        }
        Err(match deciding_failure(failures) {
            None => Error::Key("not able to unlock any key".to_owned()),
            Some(failure) if failure.failure == KeyUnlockFailure::WrongPassphrase => {
                Error::KeyPasswordWrong
            }
            Some(failure) => Error::KeyUnlock(failure),
        })
    }

    /// Unlocks every active key it can, as [`Keys::unlock`] does, and
    /// returns the keys that did not unlock with the reason for each.
    /// Inactive keys are never tried, so they are in neither.
    pub fn unlock_each(
        &self,
        passphrase: &[u8],
        user_keyring: Option<&KeyRing>,
    ) -> (KeyRing, Vec<KeyUnlockError>) {
        let mut keys = Vec::new();
        let mut failures = Vec::new();
        // Upstream logs each failure and carries on.
        for key in self.0.iter().filter(|key| key.active) {
            match key.unlock(passphrase, user_keyring) {
                Ok(unlocked) => keys.push(unlocked),
                Err(failure) => failures.push(failure),
            }
        }
        (KeyRing { keys }, failures)
    }

    /// Like [`Keys::unlock`], but `None` when nothing unlocks (`TryUnlock`).
    pub fn try_unlock(&self, passphrase: &[u8], user_keyring: Option<&KeyRing>) -> Option<KeyRing> {
        self.unlock(passphrase, user_keyring).ok()
    }
}

/// The failure that explains why none of a list's keys unlocked, from the
/// failures [`Keys::unlock_each`] returned:
///
/// 1. A key whose secret material opened with the passphrase and then
///    failed its check: the passphrase is right, so this is never a wrong
///    password, whatever the other keys say.
/// 2. Otherwise the primary key's failure: it is the key the password is
///    set on, while an old key may still be locked with an old password.
/// 3. Otherwise the first failure that is not a wrong passphrase, or the
///    first failure.
///
/// `None` when there was no active key to try.
pub(crate) fn deciding_failure(failures: Vec<KeyUnlockError>) -> Option<KeyUnlockError> {
    let rank = |failure: &KeyUnlockError| {
        if failure.failure == KeyUnlockFailure::Check {
            0
        } else if failure.primary {
            1
        } else if failure.failure != KeyUnlockFailure::WrongPassphrase {
            2
        } else {
            3
        }
    };
    // `min_by_key` keeps the first of equal ranks.
    failures.into_iter().min_by_key(rank)
}

/// Why a key did not unlock (#694).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyUnlockFailure {
    /// The passphrase does not decrypt the key's secret material. Only
    /// this one can mean the password is wrong.
    WrongPassphrase,
    /// The key could not be read: its armor or packets are malformed, its
    /// self-signature does not verify, or a subkey does not open with the
    /// passphrase that opened its primary key.
    Malformed,
    /// The key uses an algorithm, version or protection Zmail does not
    /// support.
    Unsupported,
    /// A secret part of the key is not password-protected, so it is not
    /// tied to the account.
    NotLocked,
    /// The address key's token did not decrypt or verify with the user
    /// keys, or does not open the key.
    Token,
    /// The secret material opened, but the key failed the check that its
    /// private and public parts match.
    Check,
}

impl KeyUnlockFailure {
    /// The reason, in words, for the user.
    pub fn reason(self) -> &'static str {
        match self {
            Self::WrongPassphrase => "it is locked with a different password from the user keys",
            Self::Malformed => "Zmail could not read it",
            Self::Unsupported => "it uses a key type or protection Zmail does not support",
            Self::NotLocked => "it is not password-protected, so Zmail does not trust it",
            Self::Token => "its key token did not decrypt or verify with the user keys",
            Self::Check => {
                "it opened with the password, but failed the check that its private and public \
                 parts match"
            }
        }
    }
}

/// A key that did not unlock: which key, why, and the detail behind it.
///
/// The key is named by its OpenPGP fingerprint, as Proton's settings show
/// it, or by its Proton key ID when it could not be read. Neither the
/// passphrase nor any secret key material is ever part of it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Proton key {} could not be unlocked: {} ({detail})", self.name(), failure.reason())]
pub struct KeyUnlockError {
    /// The Proton key ID.
    pub key_id: String,
    /// The key's OpenPGP fingerprint, in upper-case hex, when it could be
    /// read.
    pub fingerprint: Option<String>,
    /// Whether the key is the list's primary key.
    pub primary: bool,
    /// Why it did not unlock.
    pub failure: KeyUnlockFailure,
    /// What failed, for diagnostics (rPGP's error, or Zmail's check).
    pub detail: String,
}

impl KeyUnlockError {
    /// How the key is named: its fingerprint, or its Proton key ID.
    pub fn name(&self) -> String {
        match &self.fingerprint {
            Some(fingerprint) => fingerprint.clone(),
            None => format!("with ID {}", self.key_id),
        }
    }
}

impl Key {
    /// Unlocks this key: with the token when it has one, otherwise with
    /// `passphrase` (`Key.Unlock`).
    pub fn unlock(
        &self,
        passphrase: &[u8],
        user_keyring: Option<&KeyRing>,
    ) -> Result<UnlockedKey, KeyUnlockError> {
        let mut fingerprint = None;
        let fail = |fingerprint: &Option<String>, failure, detail: String| KeyUnlockError {
            key_id: self.id.clone(),
            fingerprint: fingerprint.clone(),
            primary: self.primary,
            failure,
            detail,
        };
        let (key, _) = SignedSecretKey::from_string(&self.private_key).map_err(|error| {
            let failure = if is_unsupported(&error) {
                KeyUnlockFailure::Unsupported
            } else {
                KeyUnlockFailure::Malformed
            };
            fail(&fingerprint, failure, error.to_string())
        })?;
        fingerprint = Some(format!("{:X}", key.primary_key.public_key().fingerprint()));
        // Only the parts whose self-signatures verify are unlocked or used.
        let mut key = cert::verify_secret(key)
            .map_err(|error| fail(&fingerprint, KeyUnlockFailure::Malformed, detail(error)))?;
        ensure_locked(&key)
            .map_err(|error| fail(&fingerprint, KeyUnlockFailure::NotLocked, detail(error)))?;
        let token = self.token.as_ref().zip(self.signature.as_ref());
        let secret = match token {
            Some((token, signature)) => {
                let user_keyring = user_keyring.ok_or_else(|| {
                    fail(
                        &fingerprint,
                        KeyUnlockFailure::Token,
                        "no user key was provided".to_owned(),
                    )
                })?;
                passphrase_from_token(user_keyring, token, signature)
                    .map_err(|error| fail(&fingerprint, KeyUnlockFailure::Token, detail(error)))?
            }
            None => Zeroizing::new(passphrase.to_vec()),
        };
        let password = Password::from(secret.as_slice());
        // A passphrase that does not open the primary key is wrong, unless
        // it came from the token: then the token is what is wrong.
        let primary_failure = if token.is_some() {
            SecretFailure::Token
        } else {
            SecretFailure::Passphrase
        };
        remove_password(&mut key.primary_key, &password, primary_failure)
            .map_err(|(failure, detail)| fail(&fingerprint, failure, detail))?;
        // The passphrase opened the primary key, so it is right: a subkey
        // that does not open with it is a broken key, not a wrong password.
        for subkey in &mut key.secret_subkeys {
            remove_password(&mut subkey.key, &password, SecretFailure::Subkey)
                .map_err(|(failure, detail)| fail(&fingerprint, failure, detail))?;
        }
        check_key(&key)
            .map_err(|error| fail(&fingerprint, KeyUnlockFailure::Check, detail(error)))?;
        Ok(UnlockedKey {
            id: self.id.clone(),
            primary: self.primary,
            flags: self.flags,
            key,
        })
    }
}

/// What a secret part that does not decrypt with the passphrase means.
#[derive(Clone, Copy)]
enum SecretFailure {
    /// The primary key, with the passphrase given: a wrong passphrase.
    Passphrase,
    /// The primary key, with the passphrase from the token: a bad token.
    Token,
    /// A subkey, after the primary key opened: a broken key.
    Subkey,
}

/// A secret part of a key, which rPGP unlocks the same way for the primary
/// key and subkeys.
trait LockedPart {
    fn secret_params(&self) -> &SecretParams;
    fn remove_password(&mut self, password: &Password) -> pgp::errors::Result<()>;
}

impl LockedPart for pgp::packet::SecretKey {
    fn secret_params(&self) -> &SecretParams {
        pgp::packet::SecretKey::secret_params(self)
    }

    fn remove_password(&mut self, password: &Password) -> pgp::errors::Result<()> {
        pgp::packet::SecretKey::remove_password(self, password)
    }
}

impl LockedPart for pgp::packet::SecretSubkey {
    fn secret_params(&self) -> &SecretParams {
        pgp::packet::SecretSubkey::secret_params(self)
    }

    fn remove_password(&mut self, password: &Password) -> pgp::errors::Result<()> {
        pgp::packet::SecretSubkey::remove_password(self, password)
    }
}

/// Removes the password from one secret part, and says what a failure
/// means.
///
/// rPGP reports a passphrase that does not decrypt the material as
/// "invalid input" (the SHA-1 checksum of S2K usage 254, which Proton's
/// keys use), an AEAD error (S2K usage 253) or a checksum mismatch. The
/// older usages (255 and a bare cipher) have no integrity check, so any
/// failure there may be a wrong passphrase. An unsupported algorithm or
/// S2K is never one; anything else is a key that could not be read.
fn remove_password(
    part: &mut impl LockedPart,
    password: &Password,
    meaning: SecretFailure,
) -> Result<(), (KeyUnlockFailure, String)> {
    let checked = match part.secret_params() {
        SecretParams::Encrypted(encrypted) => matches!(
            encrypted.string_to_key_params(),
            S2kParams::Cfb { .. } | S2kParams::Aead { .. }
        ),
        SecretParams::Plain(_) => true,
    };
    let Err(error) = part.remove_password(password) else {
        return Ok(());
    };
    let not_decrypted = matches!(
        error,
        pgp::errors::Error::InvalidInput { .. }
            | pgp::errors::Error::Aead { .. }
            | pgp::errors::Error::ChecksumMissmatch { .. }
    );
    let failure = if is_unsupported(&error) {
        KeyUnlockFailure::Unsupported
    } else if not_decrypted || !checked {
        match meaning {
            SecretFailure::Passphrase => KeyUnlockFailure::WrongPassphrase,
            SecretFailure::Token => KeyUnlockFailure::Token,
            SecretFailure::Subkey => KeyUnlockFailure::Malformed,
        }
    } else {
        KeyUnlockFailure::Malformed
    };
    let detail = match meaning {
        SecretFailure::Passphrase => error.to_string(),
        SecretFailure::Token => format!("the token does not open the key: {error}"),
        SecretFailure::Subkey => {
            format!(
                "a subkey does not open with the passphrase that opened its primary key: {error}"
            )
        }
    };
    Err((failure, detail))
}

/// Whether rPGP failed because it does not support something in the key.
fn is_unsupported(error: &pgp::errors::Error) -> bool {
    matches!(
        error,
        pgp::errors::Error::Unsupported { .. } | pgp::errors::Error::Unimplemented { .. }
    )
}

/// The detail of one of this module's own errors, without the "Proton key
/// error:" prefix its message has.
fn detail(error: Error) -> String {
    match error {
        Error::Key(detail) => detail,
        other => other.to_string(),
    }
}

/// Refuses a key with any secret part that is not password-protected.
///
/// The password is what ties a key to the account: a user key opens with
/// the salted key password, an address key with a token the user keys
/// signed. A key that needs no password proves neither, so the server
/// could list one of its own.
fn ensure_locked(key: &SignedSecretKey) -> Result<(), Error> {
    let locked = key.primary_key.secret_params().is_encrypted()
        && key
            .secret_subkeys
            .iter()
            .all(|subkey| subkey.key.secret_params().is_encrypted());
    if locked {
        Ok(())
    } else {
        Err(Error::Key("key is not locked".to_owned()))
    }
}

/// Decrypts an address key token with the user keys and checks the user
/// keys' signature over it (`getPassphraseFromToken`).
fn passphrase_from_token(
    user_keyring: &KeyRing,
    token: &str,
    signature: &str,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let passphrase = user_keyring.decrypt_armored_within(token, MAX_TOKEN_BYTES)?;
    user_keyring.verify_detached_armored(&passphrase, signature)?;
    Ok(passphrase)
}

/// Checks that an unlocked key's private material matches its public
/// material, as go-crypto does when it decrypts a private key: every key
/// that can sign must produce a signature its public key verifies, and
/// every key that can encrypt must decrypt a message encrypted to it.
/// A server that tampered with the key (a "key overwriting" attack) fails
/// here instead of later leaking key material through bad signatures.
fn check_key(key: &SignedSecretKey) -> Result<(), Error> {
    let primary = key.primary_key.public_key();
    if primary.algorithm().can_sign() {
        check_signing(&key.primary_key, primary)?;
    }
    if primary.algorithm().can_encrypt() {
        check_encryption(key, primary)?;
    }
    for subkey in &key.secret_subkeys {
        let public = subkey.key.public_key();
        if public.algorithm().can_sign() {
            check_signing(&subkey.key, public)?;
        }
        if public.algorithm().can_encrypt() {
            check_encryption(key, public)?;
        }
    }
    Ok(())
}

const PROBE: &[u8] = b"zmail key check";

fn check_signing(secret: &impl SigningKey, public: &impl VerifyingKey) -> Result<(), Error> {
    DetachedSignature::sign_binary_data(
        &mut rand::rng(),
        secret,
        &Password::empty(),
        HashAlgorithm::Sha256,
        PROBE,
    )
    .and_then(|signature| signature.verify(public, PROBE))
    .map_err(|error| Error::Key(format!("key check failed: {error}")))
}

fn check_encryption(key: &SignedSecretKey, public: &impl EncryptionKey) -> Result<(), Error> {
    let mut rng = rand::rng();
    let mut builder = MessageBuilder::from_bytes("", PROBE.to_vec())
        .seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
    let check_failed = |error: Error| Error::Key(format!("key check failed: {}", detail(error)));
    builder
        .encrypt_to_key(&mut rng, public)
        .map_err(|error| check_failed(key_error(error)))?;
    let encrypted = builder
        .to_vec(&mut rng)
        .map_err(|error| check_failed(key_error(error)))?;
    let decrypted = decrypt_bytes(&encrypted, &[key]).map_err(check_failed)?;
    if decrypted.as_slice() == PROBE {
        Ok(())
    } else {
        Err(Error::Key("key check failed: wrong plaintext".to_owned()))
    }
}

/// An unlocked private key. Its secret material is zeroized on drop.
pub struct UnlockedKey {
    /// Key ID.
    pub id: String,
    /// Whether this is the primary key.
    pub primary: bool,
    /// Key flags.
    pub flags: KeyFlags,
    key: SignedSecretKey,
}

impl UnlockedKey {
    /// The unlocked rPGP key (no password needed for its operations).
    pub fn secret_key(&self) -> &SignedSecretKey {
        &self.key
    }
}

impl fmt::Debug for UnlockedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnlockedKey")
            .field("id", &self.id)
            .field("primary", &self.primary)
            .field("flags", &self.flags)
            .field("fingerprint", &self.key.fingerprint())
            .finish_non_exhaustive()
    }
}

/// A set of unlocked keys (gopenpgp's `KeyRing`).
#[derive(Debug, Default)]
pub struct KeyRing {
    keys: Vec<UnlockedKey>,
}

impl KeyRing {
    /// The unlocked keys.
    pub fn keys(&self) -> &[UnlockedKey] {
        &self.keys
    }

    /// The number of unlocked keys.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether no key is unlocked.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The first key (gopenpgp's `FirstKey`): the one go-proton-api
    /// encrypts drafts and attachments with.
    pub fn first(&self) -> Option<&UnlockedKey> {
        self.keys.first()
    }

    /// The primary key, if it is unlocked.
    pub fn primary(&self) -> Option<&UnlockedKey> {
        self.keys.iter().find(|key| key.primary)
    }

    /// Decrypts an armored message with any of the keys. The plaintext is
    /// zeroized on drop; signatures inside the message are not checked.
    /// Fails if the plaintext is over [`MAX_DECRYPTED_BYTES`].
    pub fn decrypt_armored(&self, armored: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        self.decrypt_armored_within(armored, MAX_DECRYPTED_BYTES)
    }

    /// Like [`KeyRing::decrypt_armored`], for data known to be small:
    /// fails if the plaintext is over `limit` bytes.
    pub fn decrypt_armored_within(
        &self,
        armored: &str,
        limit: usize,
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        let (message, _) = Message::from_string(armored).map_err(key_error)?;
        let secret_keys: Vec<&SignedSecretKey> = self.keys.iter().map(|key| &key.key).collect();
        decrypt_message(message, &secret_keys, limit)
    }

    /// Decrypts a binary OpenPGP message (such as an attachment's key
    /// packets followed by its data packets) with any of the keys. Fails
    /// if the plaintext is over [`MAX_DECRYPTED_BYTES`].
    pub fn decrypt_binary(&self, message: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        let secret_keys: Vec<&SignedSecretKey> = self.keys.iter().map(|key| &key.key).collect();
        decrypt_bytes(message, &secret_keys)
    }

    /// Verifies an armored detached signature over `data` with any of the
    /// keys: a primary key or subkey whose self-signature allows signing.
    pub fn verify_detached_armored(&self, data: &[u8], armored: &str) -> Result<(), Error> {
        let (signature, _) = DetachedSignature::from_string(armored).map_err(key_error)?;
        let verified = self.keys.iter().any(|unlocked| {
            let key = &unlocked.key;
            let primary = key.primary_key.public_key();
            (cert::primary_verifies(&key.details, primary)
                && signature.verify(primary, data).is_ok())
                || cert::verifying_subkeys(&key.secret_subkeys, |subkey| {
                    (subkey.key.public_key(), &subkey.signatures)
                })
                .any(|subkey| signature.verify(subkey.key.public_key(), data).is_ok())
        });
        if verified {
            Ok(())
        } else {
            Err(Error::Key("signature verification failed".to_owned()))
        }
    }
}

/// The most plaintext one message body or attachment may decrypt to.
///
/// A compressed OpenPGP message of a few kilobytes can expand to many
/// gigabytes, and anyone who has the user's public key can send one, so
/// decryption stops with an error here instead of running out of memory.
/// Proton limits a message with its attachments to 25 MB; this is five
/// times that, so no mail Proton accepts comes near it.
pub const MAX_DECRYPTED_BYTES: usize = 128 * 1024 * 1024;

/// The most an address key token may decrypt to. Tokens are 64 characters.
const MAX_TOKEN_BYTES: usize = 64 * 1024;

fn decrypt_bytes(bytes: &[u8], keys: &[&SignedSecretKey]) -> Result<Zeroizing<Vec<u8>>, Error> {
    let message = Message::from_bytes(bytes).map_err(key_error)?;
    decrypt_message(message, keys, MAX_DECRYPTED_BYTES)
}

fn decrypt_message(
    message: Message<'_>,
    keys: &[&SignedSecretKey],
    limit: usize,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let unlocked = Password::empty();
    let passwords = vec![&unlocked; keys.len()];
    let mut message = message
        .decrypt_with_keys(passwords, keys.to_vec())
        .map_err(key_error)?;
    if message.is_compressed() {
        message = message.decompress().map_err(key_error)?;
    }
    // Decompression happens as the message is read: read one byte past the
    // limit at most, and refuse the message if that byte is there.
    let mut data = Zeroizing::new(Vec::new());
    let allowed = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    (&mut message)
        .take(allowed)
        .read_to_end(&mut data)
        .map_err(|error| Error::Key(format!("reading decrypted data: {error}")))?;
    if data.len() > limit {
        return Err(Error::Key(format!(
            "the decrypted data is over the {limit}-byte limit"
        )));
    }
    Ok(data)
}

fn key_error(error: pgp::errors::Error) -> Error {
    Error::Key(error.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    //! Fixtures from proton-crypto-account's `tests/keys.rs` and
    //! `tests/common.rs` (proton-crypto-rs
    //! c468e282625206eda9b48d539949e6183b1da32a, Copyright (c) 2025 Proton
    //! AG, MIT License), in `testdata/keys/`:
    //!
    //! - `user-key-salted.asc`: a user key locked with the salted key
    //!   password for "password" and salt `6bIzN4A8bOwmsiEuCPj74g==`.
    //! - `user-key-password.asc`: a user key locked with "password".
    //! - `address-key.asc` with its token and token signature: an address
    //!   key whose token is encrypted to, and signed by,
    //!   `user-key-password.asc`.

    use super::*;
    use rand::{SeedableRng as _, rngs::StdRng};

    pub(crate) const USER_KEY_SALTED: &str = include_str!("testdata/keys/user-key-salted.asc");
    pub(crate) const USER_KEY_PASSWORD: &str = include_str!("testdata/keys/user-key-password.asc");
    pub(crate) const ADDRESS_KEY: &str = include_str!("testdata/keys/address-key.asc");
    pub(crate) const ADDRESS_KEY_TOKEN: &str = include_str!("testdata/keys/address-key-token.asc");
    pub(crate) const ADDRESS_KEY_TOKEN_SIGNATURE: &str =
        include_str!("testdata/keys/address-key-token-signature.asc");
    pub(crate) const USER_KEY_ID: &str =
        "aTdvCsWuv2V_YQQ5nLKsWPkHWMrlHfUxL9aTWakz6blhwI0q_j4MKnxO29xMQ4slCRvo3lFLE8ljb3kvMP2PQQ==";
    pub(crate) const USER_KEY_SALT: &str = "6bIzN4A8bOwmsiEuCPj74g==";

    pub(crate) fn key(id: &str, armored: &str) -> Key {
        Key {
            id: id.to_owned(),
            private_key: armored.to_owned(),
            token: None,
            signature: None,
            primary: true,
            active: true,
            flags: KeyFlags(3),
        }
    }

    pub(crate) fn address_key() -> Key {
        Key {
            token: Some(ADDRESS_KEY_TOKEN.to_owned()),
            signature: Some(ADDRESS_KEY_TOKEN_SIGNATURE.to_owned()),
            ..key("address-key", ADDRESS_KEY)
        }
    }

    pub(crate) fn salted_password() -> crate::SaltedKeyPass {
        crate::Salts(vec![crate::Salt {
            id: USER_KEY_ID.to_owned(),
            key_salt: Some(USER_KEY_SALT.to_owned()),
        }])
        .salt_for_key("password", USER_KEY_ID)
        .expect("salted")
    }

    #[test]
    fn unlocks_user_keys_with_the_salted_key_password() {
        let keys = Keys(vec![key(USER_KEY_ID, USER_KEY_SALTED)]);
        let keyring = keys
            .unlock(salted_password().as_bytes(), None)
            .expect("unlock");
        assert_eq!(keyring.len(), 1);
        assert_eq!(
            keyring.primary().map(|key| key.id.as_str()),
            Some(USER_KEY_ID)
        );

        // The unsalted password, or a wrong one, unlocks nothing.
        assert!(keys.unlock(b"password", None).is_err());
        let wrong = crate::Salts(vec![crate::Salt {
            id: USER_KEY_ID.to_owned(),
            key_salt: Some(USER_KEY_SALT.to_owned()),
        }])
        .salt_for_key("password1", USER_KEY_ID)
        .expect("salted");
        assert!(keys.try_unlock(wrong.as_bytes(), None).is_none());
    }

    /// go-proton-api `TestKeyring_Unlock`: keys that do not open are
    /// skipped, inactive keys are never tried.
    #[test]
    fn skips_keys_that_do_not_unlock() {
        let mut inactive = key("inactive", USER_KEY_PASSWORD);
        inactive.active = false;
        let keys = Keys(vec![
            key("good-1", USER_KEY_PASSWORD),
            key(USER_KEY_ID, USER_KEY_SALTED),
            key("good-2", USER_KEY_PASSWORD),
            inactive,
        ]);
        assert!(keys.unlock(b"ugly_phrase", None).is_err());
        let keyring = keys.unlock(b"password", None).expect("unlock");
        let ids: Vec<&str> = keyring.keys().iter().map(|key| key.id.as_str()).collect();
        assert_eq!(ids, ["good-1", "good-2"]);
        assert_eq!(keys.by_id(USER_KEY_ID).map(|key| key.primary), Some(true));
        assert!(keys.by_id("missing").is_none());
    }

    #[test]
    fn unlocks_address_keys_through_the_signed_token() {
        let user_keyring = Keys(vec![key("user", USER_KEY_PASSWORD)])
            .unlock(b"password", None)
            .expect("user keys");
        let address = Keys(vec![address_key()]);

        // The passphrase argument is ignored when the key has a token.
        let keyring = address
            .unlock(b"irrelevant", Some(&user_keyring))
            .expect("address keys");
        assert_eq!(keyring.len(), 1);

        // Without the user keys, or with the wrong ones, nothing unlocks.
        assert!(address.unlock(b"password", None).is_err());
        let other_user = Keys(vec![key(USER_KEY_ID, USER_KEY_SALTED)])
            .unlock(salted_password().as_bytes(), None)
            .expect("other user key");
        assert!(address.unlock(b"password", Some(&other_user)).is_err());
    }

    #[test]
    fn rejects_a_token_with_a_bad_signature() {
        let user_keyring = Keys(vec![key("user", USER_KEY_PASSWORD)])
            .unlock(b"password", None)
            .expect("user keys");
        // A valid signature, but over different data: verification must
        // fail even though the token decrypts.
        let token = user_keyring
            .decrypt_armored(ADDRESS_KEY_TOKEN)
            .expect("token decrypts");
        assert!(
            user_keyring
                .verify_detached_armored(&token, ADDRESS_KEY_TOKEN_SIGNATURE)
                .is_ok()
        );
        assert!(
            user_keyring
                .verify_detached_armored(b"another token", ADDRESS_KEY_TOKEN_SIGNATURE)
                .is_err()
        );
    }

    #[test]
    fn unlocks_legacy_address_keys_with_the_salted_key_password() {
        // A legacy address key has no token: it is locked with the salted
        // key password like the user keys.
        let legacy = Keys(vec![key("legacy-address", USER_KEY_SALTED)]);
        let user_keyring = Keys(vec![key("user", USER_KEY_PASSWORD)])
            .unlock(b"password", None)
            .expect("user keys");
        let keyring = legacy
            .unlock(salted_password().as_bytes(), Some(&user_keyring))
            .expect("legacy address key");
        assert_eq!(keyring.len(), 1);
    }

    /// A server that swaps in other private material for a key's public
    /// key (key overwriting) must not get an unlocked key back.
    #[test]
    fn check_key_catches_mismatched_private_material() {
        let unlocked = |armored: &str, password: &str| {
            let (mut key, _) = SignedSecretKey::from_string(armored).expect("parse");
            let password = Password::from(password);
            key.primary_key.remove_password(&password).expect("primary");
            for subkey in &mut key.secret_subkeys {
                subkey.key.remove_password(&password).expect("subkey");
            }
            key
        };
        let a = unlocked(USER_KEY_PASSWORD, "password");
        let b = unlocked(USER_KEY_SALTED, &salted_password().to_secret_string());
        check_key(&a).expect("a is consistent");
        check_key(&b).expect("b is consistent");

        let mut primary_swapped = a.clone();
        primary_swapped.primary_key = pgp::packet::SecretKey::new(
            a.primary_key.public_key().clone(),
            b.primary_key.secret_params().clone(),
        )
        .expect("packet");
        assert!(check_key(&primary_swapped).is_err());

        let mut subkey_swapped = a.clone();
        subkey_swapped.secret_subkeys[0].key = pgp::packet::SecretSubkey::new(
            a.secret_subkeys[0].key.public_key().clone(),
            b.secret_subkeys[0].key.secret_params().clone(),
        )
        .expect("packet");
        assert!(check_key(&subkey_swapped).is_err());
    }

    /// The fingerprint a key is named by in a [`KeyUnlockError`].
    fn fingerprint_of(armored: &str) -> String {
        let (key, _) = SignedSecretKey::from_string(armored).expect("parse");
        format!("{:X}", key.primary_key.public_key().fingerprint())
    }

    /// #694: a passphrase that does not decrypt the secret material is the
    /// one failure worded as a wrong password.
    #[test]
    fn a_wrong_passphrase_is_a_wrong_password() {
        let failure = key("user", USER_KEY_PASSWORD)
            .unlock(b"not the password", None)
            .expect_err("wrong passphrase");
        assert_eq!(failure.failure, KeyUnlockFailure::WrongPassphrase);
        assert_eq!(
            failure.fingerprint.as_deref(),
            Some(fingerprint_of(USER_KEY_PASSWORD).as_str())
        );

        let error = Keys(vec![key("user", USER_KEY_PASSWORD)])
            .unlock(b"not the password", None)
            .expect_err("wrong passphrase");
        assert!(matches!(error, Error::KeyPasswordWrong), "{error:?}");
        assert_eq!(error.to_string(), "the Proton mailbox password is wrong");
    }

    /// A key whose encryption subkey carries another key's private
    /// material, locked with `password`: its secret material opens, and
    /// its self-signatures verify, but it fails the key check.
    pub(crate) fn key_failing_its_check(password: &str) -> String {
        let good = cert::fixtures::generate(true, 1, 0);
        let other = cert::fixtures::generate(true, 1, 0);
        let mut broken = good.clone();
        broken.secret_subkeys[0].key = pgp::packet::SecretSubkey::new(
            good.secret_subkeys[0].key.public_key().clone(),
            other.secret_subkeys[0].key.secret_params().clone(),
        )
        .expect("packet");
        armored(&cert::fixtures::locked(&broken, password))
    }

    /// #694: a key that opens with the password and then fails its check
    /// (the rPGP RSA bug fixed in #692 failed here) is a key error naming
    /// the key, never a wrong password.
    #[test]
    fn a_key_that_fails_its_check_is_not_a_wrong_password() {
        let broken = key_failing_its_check("secret");
        let failure = key("broken", &broken)
            .unlock(b"secret", None)
            .expect_err("check fails");
        assert_eq!(failure.failure, KeyUnlockFailure::Check);
        assert!(failure.detail.contains("key check failed"), "{failure}");

        // Next to an old key locked with another password, the check
        // failure decides: the password opened the broken key, so it is
        // right, whichever key is primary.
        for broken_is_primary in [true, false] {
            let keys = Keys(vec![
                Key {
                    primary: !broken_is_primary,
                    ..key("old", USER_KEY_PASSWORD)
                },
                Key {
                    primary: broken_is_primary,
                    ..key("broken", &broken)
                },
            ]);
            let error = keys.unlock(b"secret", None).expect_err("nothing unlocks");
            let Error::KeyUnlock(failure) = &error else {
                panic!("expected a key error, got {error:?}");
            };
            assert_eq!(failure.failure, KeyUnlockFailure::Check);
            assert_eq!(failure.key_id, "broken");
            let text = error.to_string();
            assert!(
                text.starts_with(&format!(
                    "Proton key {} could not be unlocked: it opened with the password, but failed \
                     the check",
                    fingerprint_of(&broken)
                )),
                "{text}"
            );
            assert!(text.contains("key check failed"), "{text}");
            assert!(!text.contains("password is wrong"), "{text}");
        }
    }

    /// #694: a key that cannot be read, or uses what Zmail does not
    /// support, is a key error. One that cannot be read is named by its
    /// Proton key ID, as it has no fingerprint.
    #[test]
    fn a_malformed_or_unsupported_key_is_not_a_wrong_password() {
        let error = Keys(vec![key("garbled", "not a key")])
            .unlock(b"password", None)
            .expect_err("malformed");
        let Error::KeyUnlock(failure) = &error else {
            panic!("expected a key error, got {error:?}");
        };
        assert_eq!(failure.failure, KeyUnlockFailure::Malformed);
        assert_eq!(failure.fingerprint, None);
        assert!(
            error.to_string().starts_with(
                "Proton key with ID garbled could not be unlocked: Zmail could not read it ("
            ),
            "{error}"
        );

        // A primary key locked with a cipher rPGP does not implement.
        let locked = cert::fixtures::locked(&cert::fixtures::generate(true, 1, 0), "secret");
        let SecretParams::Encrypted(encrypted) = locked.primary_key.secret_params() else {
            panic!("locked");
        };
        let S2kParams::Cfb { s2k, .. } = encrypted.string_to_key_params() else {
            panic!("S2K usage 254");
        };
        let unknown_cipher = pgp::types::EncryptedSecretParams::new(
            encrypted.data().to_vec().into(),
            S2kParams::Cfb {
                sym_alg: SymmetricKeyAlgorithm::Other(120),
                s2k: s2k.clone(),
                iv: Vec::new().into(),
            },
        );
        let mut unsupported = locked.clone();
        unsupported.primary_key = pgp::packet::SecretKey::new(
            locked.primary_key.public_key().clone(),
            SecretParams::Encrypted(unknown_cipher),
        )
        .expect("packet");
        let error = Keys(vec![key("unsupported", &armored(&unsupported))])
            .unlock(b"secret", None)
            .expect_err("unsupported");
        let Error::KeyUnlock(failure) = &error else {
            panic!("expected a key error, got {error:?}");
        };
        assert_eq!(failure.failure, KeyUnlockFailure::Unsupported, "{error}");
        assert!(error.to_string().contains("does not support"), "{error}");
        assert!(!error.to_string().contains("password is wrong"), "{error}");
    }

    /// #694: an address key whose token does not decrypt with the user
    /// keys is a token error, not a wrong password.
    #[test]
    fn a_token_that_does_not_decrypt_is_not_a_wrong_password() {
        let other_user = Keys(vec![key(USER_KEY_ID, USER_KEY_SALTED)])
            .unlock(salted_password().as_bytes(), None)
            .expect("other user key");
        let error = Keys(vec![address_key()])
            .unlock(b"password", Some(&other_user))
            .expect_err("token does not decrypt");
        let Error::KeyUnlock(failure) = &error else {
            panic!("expected a key error, got {error:?}");
        };
        assert_eq!(failure.failure, KeyUnlockFailure::Token);
        assert_eq!(
            failure.fingerprint.as_deref(),
            Some(fingerprint_of(ADDRESS_KEY).as_str())
        );
        assert!(
            error
                .to_string()
                .contains("its key token did not decrypt or verify with the user keys"),
            "{error}"
        );

        // Without the user keys there is nothing to decrypt it with.
        let failure = address_key()
            .unlock(b"password", None)
            .expect_err("no user keys");
        assert_eq!(failure.failure, KeyUnlockFailure::Token);
    }

    fn armored(key: &SignedSecretKey) -> String {
        key.to_armored_string(pgp::composed::ArmorOptions::default())
            .expect("armor")
    }

    /// gopenpgp's `Key.Unlock` refuses a key that is not locked. rPGP's
    /// `remove_password` leaves such a key alone, so without the check any
    /// passphrase "unlocks" a key the server made up.
    #[test]
    fn refuses_an_unprotected_user_key() {
        let made_up = cert::fixtures::generate(true, 1, 0);
        let unprotected = key("made-up", &armored(&made_up));
        for passphrase in [&b""[..], b"password", salted_password().as_bytes()] {
            let error = unprotected.unlock(passphrase, None).expect_err("refused");
            assert_eq!(error.failure, KeyUnlockFailure::NotLocked);
            assert!(error.to_string().contains("key is not locked"), "{error}");
        }
        assert!(Keys(vec![unprotected.clone()]).unlock(b"", None).is_err());

        // The same key, locked, unlocks with its password only.
        let locked = key(
            "locked",
            &armored(&cert::fixtures::locked(&made_up, "secret")),
        );
        assert!(locked.unlock(b"secret", None).is_ok());
        assert!(locked.unlock(b"", None).is_err());

        // Listed next to the user's real key, only the real key unlocks.
        let keys = Keys(vec![unprotected, key(USER_KEY_ID, USER_KEY_SALTED)]);
        let keyring = keys
            .unlock(salted_password().as_bytes(), None)
            .expect("the real key");
        let ids: Vec<&str> = keyring.keys().iter().map(|key| key.id.as_str()).collect();
        assert_eq!(ids, [USER_KEY_ID]);
    }

    /// An address key with no token is a legacy key, locked with the
    /// salted key password. An unprotected one listed first would become
    /// the key drafts are encrypted to and signed with.
    #[test]
    fn refuses_an_unprotected_address_key_without_a_token() {
        let user_keyring = Keys(vec![key("user", USER_KEY_PASSWORD)])
            .unlock(b"password", None)
            .expect("user keys");
        let made_up = armored(&cert::fixtures::generate(true, 1, 0));
        let unprotected = Key {
            primary: false,
            ..key("made-up", &made_up)
        };
        assert!(
            Keys(vec![unprotected.clone()])
                .unlock(b"password", Some(&user_keyring))
                .is_err()
        );

        // In front of the real address key, it is skipped.
        let keyring = Keys(vec![unprotected.clone(), address_key()])
            .unlock(b"password", Some(&user_keyring))
            .expect("the real address key");
        assert_eq!(keyring.len(), 1);
        assert_eq!(
            keyring.first().map(|key| key.id.as_str()),
            Some("address-key")
        );

        // Borrowing a real key's token and signature does not help either.
        let with_token = Key {
            token: Some(ADDRESS_KEY_TOKEN.to_owned()),
            signature: Some(ADDRESS_KEY_TOKEN_SIGNATURE.to_owned()),
            ..unprotected
        };
        let error = with_token
            .unlock(b"password", Some(&user_keyring))
            .expect_err("refused");
        assert!(error.to_string().contains("key is not locked"), "{error}");
    }

    /// Every secret part must be locked. gopenpgp accepts a key with some
    /// parts locked and some not; Zmail does not.
    #[test]
    fn refuses_a_mix_of_locked_and_unprotected_parts() {
        let plain = cert::fixtures::generate(true, 2, 0);
        let locked = cert::fixtures::locked(&plain, "secret");
        key("locked", &armored(&locked))
            .unlock(b"secret", None)
            .expect("fully locked key unlocks");

        let mut plain_subkey = locked.clone();
        plain_subkey.secret_subkeys[1] = plain.secret_subkeys[1].clone();
        let mut plain_primary = locked.clone();
        plain_primary.primary_key = plain.primary_key.clone();
        let mut only_primary_locked = plain.clone();
        only_primary_locked.primary_key = locked.primary_key.clone();

        for mixed in [&plain_subkey, &plain_primary, &only_primary_locked] {
            let error = key("mixed", &armored(mixed))
                .unlock(b"secret", None)
                .expect_err("refused");
            assert!(error.to_string().contains("key is not locked"), "{error}");
        }
    }

    fn zeros<'a>(
        keyring: &KeyRing,
        plain_len: u64,
    ) -> pgp::composed::MessageBuilder<
        'a,
        std::io::Take<std::io::Repeat>,
        pgp::composed::EncryptionSeipdV1,
    > {
        let key = keyring.first().expect("key").secret_key();
        let mut rng = rand::rng();
        let mut builder = MessageBuilder::from_reader("", std::io::repeat(0).take(plain_len))
            .seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
        builder.compression(pgp::types::CompressionAlgorithm::ZLIB);
        builder
            .encrypt_to_key(&mut rng, &key.secret_subkeys[0].key.public_key())
            .expect("encrypt");
        builder
    }

    /// A message that is small as sent and large once decompressed:
    /// `plain_len` zero bytes, compressed and encrypted to `keyring`.
    pub(crate) fn compressed_zeros(keyring: &KeyRing, plain_len: u64) -> Vec<u8> {
        zeros(keyring, plain_len)
            .to_vec(&mut rand::rng())
            .expect("message")
    }

    /// [`compressed_zeros`], armored.
    pub(crate) fn compressed_zeros_armored(keyring: &KeyRing, plain_len: u64) -> String {
        zeros(keyring, plain_len)
            .to_armored_string(&mut rand::rng(), pgp::composed::ArmorOptions::default())
            .expect("message")
    }

    /// A compression bomb fails with an error at the limit instead of
    /// being expanded into memory.
    #[test]
    fn stops_decrypting_at_the_limit() {
        let keyring = Keys(vec![key("user", USER_KEY_PASSWORD)])
            .unlock(b"password", None)
            .expect("user keys");
        let keys: Vec<&SignedSecretKey> = keyring.keys().iter().map(|key| &key.key).collect();
        let decrypt = |bytes: &[u8], limit| {
            decrypt_message(Message::from_bytes(bytes).expect("message"), &keys, limit)
        };

        // 16 MiB of plaintext in a message of a few kilobytes.
        let plain_len = 16 * 1024 * 1024;
        let small = compressed_zeros(&keyring, plain_len);
        assert!(small.len() < 64 * 1024, "{} bytes", small.len());
        let limit = usize::try_from(plain_len).expect("fits");
        assert_eq!(decrypt(&small, limit).expect("at the limit").len(), limit);
        for limit in [limit - 1, 1024 * 1024, 0] {
            let error = decrypt(&small, limit).expect_err("over the limit");
            assert!(error.to_string().contains("-byte limit"), "{error}");
        }
        assert_eq!(
            keyring.decrypt_binary(&small).expect("decrypts").len(),
            limit
        );

        // The limit bodies and attachments get.
        let bomb = compressed_zeros(&keyring, MAX_DECRYPTED_BYTES as u64 + 1);
        assert!(bomb.len() < 1024 * 1024, "{} bytes", bomb.len());
        let error = keyring.decrypt_binary(&bomb).expect_err("over the limit");
        assert!(error.to_string().contains("-byte limit"), "{error}");
    }

    #[test]
    fn stops_decrypting_armored_data_at_the_limit() {
        let keyring = Keys(vec![key("user", USER_KEY_PASSWORD)])
            .unlock(b"password", None)
            .expect("user keys");
        let armored = compressed_zeros_armored(&keyring, 1024 * 1024);
        assert_eq!(
            keyring.decrypt_armored(&armored).expect("decrypts").len(),
            1024 * 1024
        );
        assert!(
            keyring
                .decrypt_armored_within(&armored, 1024 * 1024)
                .is_ok()
        );
        let error = keyring
            .decrypt_armored_within(&armored, 1024 * 1024 - 1)
            .expect_err("over the limit");
        assert!(error.to_string().contains("-byte limit"), "{error}");
    }

    #[test]
    fn decodes_api_keys() {
        let keys: Keys = serde_json::from_value(serde_json::json!([
            {"ID": "k1", "PrivateKey": "armored", "Token": null, "Signature": "", "Primary": 1, "Active": 1, "Flags": 3, "Version": 3},
            {"ID": "k2", "PrivateKey": "armored", "Token": "t", "Signature": "s", "Primary": 0, "Active": 0, "Flags": 1},
        ]))
        .expect("keys");
        assert_eq!(keys.primary().map(|key| key.id.as_str()), Some("k1"));
        assert!(keys.0[0].token.is_none() && keys.0[0].signature.is_none());
        assert!(keys.0[0].flags.is_active() && keys.0[0].flags.is_trusted());
        assert_eq!(keys.0[1].token.as_deref(), Some("t"));
        assert!(!keys.0[1].active && !keys.0[1].flags.is_active());
        assert!(!format!("{:?}", keys.0[0]).contains("armored"));
    }

    /// An unprotected RSA key (2048-bit primary for signing, 2048-bit
    /// subkey for encryption) made with GnuPG for these tests. Older Proton
    /// accounts still have RSA user and address keys.
    const RSA_KEY: &str = include_str!("testdata/keys/rsa-key.asc");

    /// A seeded CSPRNG for the RSA tests. What a message to the RSA key
    /// looks like (its session key, its PKCS#1 padding and so its RSA
    /// ciphertext) depends on the RNG, and about one RSA ciphertext in 256
    /// is shorter than the modulus, which decryption once failed on: with
    /// `rand::rng()` the tests passed or failed by chance.
    fn seeded(seed: u64) -> StdRng {
        StdRng::seed_from_u64(seed)
    }

    /// `plaintext` encrypted to the RSA key's encryption subkey, as rPGP
    /// writes a message, with `rng` for everything random in it.
    fn rsa_encrypted(key: &SignedSecretKey, plaintext: &[u8], rng: &mut StdRng) -> Vec<u8> {
        let mut builder = MessageBuilder::from_bytes("", plaintext.to_vec())
            .seipd_v1(&mut *rng, SymmetricKeyAlgorithm::AES256);
        builder
            .encrypt_to_key(&mut *rng, &key.secret_subkeys[0].key.public_key())
            .expect("encrypt");
        builder.to_vec(rng).expect("message")
    }

    /// The length in octets of the RSA ciphertext in `message`'s first
    /// PKESK, as the MPI carries it (without leading zero octets).
    fn rsa_ciphertext_len(message: &[u8]) -> usize {
        use pgp::{composed::Esk, types::PkeskBytes};

        let Message::Encrypted { esk, .. } = Message::from_bytes(message).expect("a message")
        else {
            panic!("an encrypted message");
        };
        let Some(Esk::PublicKeyEncryptedSessionKey(pkesk)) = esk.first() else {
            panic!("a PKESK");
        };
        let Ok(PkeskBytes::Rsa { mpi }) = pkesk.values() else {
            panic!("an RSA PKESK");
        };
        mpi.len()
    }

    /// A binary message to the RSA key's encryption subkey: a version 3
    /// PKESK whose RSA ciphertext decrypts to `session_key` as it stands
    /// (no algorithm byte or checksum added), then a SEIPD packet of
    /// random bytes, all from `rng`.
    fn rsa_message(key: &SignedSecretKey, session_key: &[u8], rng: &mut StdRng) -> Vec<u8> {
        use pgp::{
            crypto::rsa,
            ser::Serialize,
            types::{PkeskBytes, PublicParams},
        };
        use rand::RngExt as _;

        let subkey = key.secret_subkeys[0].public_key();
        let PublicParams::RSA(params) = subkey.public_params() else {
            panic!("the fixture's subkey is RSA");
        };
        let Ok(PkeskBytes::Rsa { mpi }) = rsa::encrypt(&mut *rng, &params.key, session_key) else {
            panic!("RSA encryption");
        };
        let mut pkesk = vec![3];
        pkesk.extend_from_slice(subkey.legacy_key_id().as_ref());
        pkesk.push(1); // RSA (Encrypt or Sign)
        mpi.to_writer(&mut pkesk).expect("mpi");

        let mut seipd = vec![1];
        seipd.extend_from_slice(&rng.random::<[u8; 64]>());

        let mut message = Vec::new();
        for (tag, body) in [(1u8, pkesk), (18, seipd)] {
            // New-format header with a five-octet length.
            message.push(0xC0 | tag);
            message.push(0xFF);
            let len = u32::try_from(body.len()).expect("fits");
            message.extend_from_slice(&len.to_be_bytes());
            message.extend_from_slice(&body);
        }
        message
    }

    /// An RSA key still signs, verifies and decrypts with blinding on
    /// (#681): `check_key` signs with the fixture's primary key and
    /// decrypts a message to its encryption subkey, both through `rsa`'s
    /// blinded private-key operation.
    #[test]
    fn an_rsa_key_signs_and_decrypts_with_blinding_on() {
        let (key, _) = SignedSecretKey::from_string(RSA_KEY).expect("key");
        check_key(&key).expect("the RSA key signs and decrypts");
    }

    /// GHSA-v7wh-x8v3-vgrv: a PKESK whose RSA plaintext is too short for
    /// a session key (empty, an algorithm byte alone, no checksum) is an
    /// error, not an index-out-of-bounds panic. With `rsa` 0.10's implicit
    /// rejection a garbled ciphertext can decrypt to any length, an empty
    /// one included, so anyone who can send mail to an RSA key could
    /// otherwise crash decryption.
    #[test]
    fn a_short_rsa_session_key_is_an_error_not_a_panic() {
        let (key, _) = SignedSecretKey::from_string(RSA_KEY).expect("key");
        let keys = [&key];

        // The fixture and the packet layout are right: a well-formed
        // message to the same key decrypts.
        let good = rsa_encrypted(&key, b"hello", &mut seeded(0));
        assert_eq!(
            decrypt_bytes(&good, &keys).expect("decrypts").as_slice(),
            b"hello"
        );

        let aes256 = u8::from(SymmetricKeyAlgorithm::AES256);
        let short: [&[u8]; 3] = [&[], &[aes256], &[aes256, 0x01, 0x02]];
        for (seed, session_key) in (1..).zip(short) {
            let message = rsa_message(&key, session_key, &mut seeded(seed));
            let error = std::panic::catch_unwind(|| decrypt_bytes(&message, &keys))
                .unwrap_or_else(|_| panic!("panicked on {session_key:02x?}"))
                .expect_err("a short session key does not decrypt");
            assert!(matches!(error, Error::Key(_)), "{error}");
        }
    }

    /// An RSA ciphertext is a number below the modulus, written as an MPI,
    /// which leaves out leading zero octets: about one in 256 starts with
    /// one and so reaches the decryptor shorter than the modulus. Such a
    /// message decrypts like any other. `rsa` 0.10.0 refuses a ciphertext
    /// that is not exactly the modulus's length, so until the `pgp` fork
    /// padded it back out these messages failed with "missing key"
    /// (docs/upstream/proton.md, "rPGP").
    #[test]
    fn an_rsa_ciphertext_shorter_than_the_modulus_decrypts() {
        // The fixture's encryption subkey is 2048-bit.
        const MODULUS_OCTETS: usize = 256;
        let (key, _) = SignedSecretKey::from_string(RSA_KEY).expect("key");

        // The first seeds that give a full-length ciphertext and a short
        // one: the same for every run, found in a few hundred tries.
        let message = |seed| rsa_encrypted(&key, b"hello", &mut seeded(seed));
        let full = (0..4_096)
            .find(|&seed| rsa_ciphertext_len(&message(seed)) == MODULUS_OCTETS)
            .expect("a seed with a full-length ciphertext");
        let short = (0..4_096)
            .find(|&seed| rsa_ciphertext_len(&message(seed)) < MODULUS_OCTETS)
            .expect("a seed with a short ciphertext");

        for seed in [full, short] {
            let message = message(seed);
            let decrypted = decrypt_bytes(&message, &[&key]).unwrap_or_else(|error| {
                panic!(
                    "seed {seed}, a {}-octet RSA ciphertext: {error}",
                    rsa_ciphertext_len(&message)
                )
            });
            assert_eq!(decrypted.as_slice(), b"hello", "seed {seed}");
        }
    }
}
