//! Proton Mail API client for Zmail.
//!
//! A Rust port of [go-proton-api](https://github.com/ProtonMail/go-proton-api)
//! at the revision Proton Mail Bridge v3.27.2 uses, with Bridge's TLS
//! pinning (issue #237, ADR 0004). Pins and ported files are listed in
//! `docs/upstream/proton.md` and `docs/upstream/proton-ports.toml`; each
//! ported file names its upstream source and licence at the top.
//!
//! Nothing here is reachable from the UI until the local store is
//! encrypted at rest (#139).
//!
//! - [`ClientConfig`] fixes the API host, Zmail's identity (Bridge's
//!   `x-pm-appversion` and a User-Agent naming Zmail, ADR 0004) and TLS
//!   trust: the platform's roots plus Bridge's SPKI pins.
//! - [`Manager`] owns the HTTP connection pool, the cookie jar, the
//!   connection status and the retry rules (429 and 503 honour
//!   `Retry-After`; failed connects back off). [`tally`] counts the
//!   requests, rate limiting and retry waits of one piece of work.
//! - [`Client`] is one session: it sends `x-pm-uid` and the bearer token,
//!   and on 401 refreshes the session once and retries once.
//! - [`Manager::login`] signs in with SRP (`proton-srp`, with the modulus
//!   signature checked by rPGP), then [`Client::auth_2fa`] takes a TOTP
//!   code; [`HumanVerification`] covers code 9001.
//! - [`Salts::salt_for_key`], [`Keys::unlock`] and [`unlock`] turn the key
//!   password into unlocked user and address keys on rPGP (ADR 0004).
//! - [`Client::create_draft`], [`Client::upload_attachment`] and
//!   [`Client::send_draft`] send mail, with [`SendDraftReq`] packages built
//!   from each recipient's [`SendPreferences`].

mod address;
mod attachment;
mod auth;
mod boolean;
mod cert;
mod client;
mod config;
mod contact;
mod cookies;
mod crypto;
mod draft;
mod event;
mod header_types;
mod hv;
mod keyring;
mod keys;
mod label;
mod mail_settings;
mod manager;
mod manager_auth;
mod message;
#[cfg(any(test, feature = "test-harness"))]
#[doc(hidden)]
pub mod mock;
mod package;
mod paging;
mod pinning;
mod response;
mod salt;
mod srp_modulus;
mod tally;
mod unlock;
mod user;
mod vcard;

#[cfg(test)]
mod srp_vectors;
#[cfg(test)]
mod tests;

pub use address::{Address, AddressStatus, AddressType};
pub use attachment::{ATTACHMENT_DISPOSITION, Attachment, CreateAttachmentReq, INLINE_DISPOSITION};
pub use client::Client;
pub use config::{
    API_HOST_URL, AppVersion, ClientConfig, MAX_DATA_RESPONSE_BYTES, MAX_JSON_RESPONSE_BYTES,
};
pub use contact::{
    Card, CardType, Contact, ContactEmail, ContactSettings, MAX_CONTACT_EMAILS, same_address,
};
pub use cookies::{CookieJar, StoredCookie};
pub use crypto::{RecipientKey, SessionKey, Split};
pub use draft::{CreateDraftAction, CreateDraftReq, DraftTemplate, UpdateDraftReq};
pub use event::{AddressEvent, Event, EventAction, LabelEvent, MAX_COLLECTED_EVENTS, MessageEvent};
pub use header_types::Headers;
pub use hv::HumanVerification;
pub use keyring::{
    Key, KeyFlags, KeyRing, KeyUnlockError, KeyUnlockFailure, Keys, MAX_DECRYPTED_BYTES,
    UnlockedKey,
};
pub use keys::{PublicKey, RecipientType};
pub use label::*;
pub use mail_settings::MailSettings;
pub use manager::{Manager, Status};
pub use manager_auth::{Auth, AuthInfo, PasswordMode, TwoFaInfo, TwoFaStatus};
pub use message::{
    EmailAddress, MAX_STALE_ATTEMPTS, Message, MessageFilter, MessageFlags, MessageMetadata,
};
pub use package::{
    EncryptionScheme, MULTIPART_MIXED, MessagePackage, MessageRecipient, PackageKey, SendDraftReq,
    SendPreferences, SignatureType, TEXT_HTML, TEXT_PLAIN,
};
pub use paging::{MAX_PAGE_SIZE, MAX_PAGED_ITEMS, fetch_paged};
pub use pinning::{PinMismatch, PinParseError, PinSet};
pub use response::{ApiError, Code, Error};
pub use salt::{Salt, SaltedKeyPass, Salts};
pub use tally::{RequestTally, tally};
pub use unlock::{
    AddressUnlock, UnlockedAccount, key_password, no_address_unlocked, unlock, unlock_address,
};
pub use user::{ProductUsedSpace, User};
