//! The Proton harness's control API: zmail's front for go-proton-api's
//! fake server (`docker/proton-harness/overlay`, see
//! `docker/proton-harness/README.md`).
//!
//! The front sits between Zmail and the fake server. Through it a test can
//! create users for the sign-in scenarios the fake server lacks (TOTP,
//! two-password mode, human verification), read back what each send asked
//! for, and make chosen requests fail. The calls here block, so make them
//! outside async code (between `block_on` calls), as reqwest's blocking
//! client cannot run inside a tokio runtime.

use std::{collections::BTreeMap, time::Duration};

use anyhow::{Context, Result, bail};
use reqwest::blocking::{Client, Response};
use serde::{Deserialize, Serialize};

use crate::ProtonHarness;

/// Base URL of the control API (plain HTTP, loopback only).
pub const PROTON_HARNESS_CONTROL_URL: &str = "http://127.0.0.1:18081";

/// A TOTP secret for scenario users (base32, RFC 6238's example), so a test
/// can compute codes; [`ProtonHarness::totp_code`] does it for the
/// harness's clock.
pub const PROTON_HARNESS_TOTP_SECRET: &str = "JBSWY3DPEHPK3PXP";

/// A user to create for one sign-in scenario.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ProtonHarnessUser {
    /// Login name; the user's address is `<username>@proton.local`.
    pub username: String,
    /// The login password (in one-password mode, also the key password).
    pub password: String,
    /// The mailbox password for two-password mode, which then unlocks the
    /// keys while `password` only signs in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mailbox_password: Option<String>,
    /// A base32 TOTP secret: sign-in then asks for a code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub totp_secret: Option<String>,
    /// Whether sign-in first answers code 9001 (human verification).
    pub human_verification: bool,
}

impl ProtonHarnessUser {
    /// A one-password user with no second factor.
    pub fn new(username: &str, password: &str) -> Self {
        Self {
            username: username.to_owned(),
            password: password.to_owned(),
            ..Self::default()
        }
    }

    /// Puts the user in two-password mode with this mailbox password.
    pub fn with_mailbox_password(mut self, mailbox_password: &str) -> Self {
        self.mailbox_password = Some(mailbox_password.to_owned());
        self
    }

    /// Turns TOTP on with [`PROTON_HARNESS_TOTP_SECRET`].
    pub fn with_totp(mut self) -> Self {
        self.totp_secret = Some(PROTON_HARNESS_TOTP_SECRET.to_owned());
        self
    }

    /// Makes sign-in ask for human verification first.
    pub fn with_human_verification(mut self) -> Self {
        self.human_verification = true;
        self
    }
}

/// A user the control API created.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProtonHarnessCreatedUser {
    /// The server's user ID.
    pub user_id: String,
    /// The ID of the user's one address.
    pub address_id: String,
    /// The address, `<username>@proton.local`.
    pub email: String,
}

/// How a faulty request's connection is dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtonHarnessDrop {
    /// Closed without passing the request on: the server never sees it.
    Before,
    /// Passed on, then closed without the answer: the server has done what
    /// was asked, but the client cannot know.
    After,
}

/// What the next requests to a route get instead of the server's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProtonHarnessFault {
    /// The method to match, or any method when empty.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub method: String,
    /// The path to match exactly, or a prefix when it ends in `*`.
    pub path: String,
    /// How many requests it applies to.
    pub count: u32,
    /// The HTTP status to answer with (unused when dropping).
    pub status: u16,
    /// The Proton code in the JSON body; 0 answers with no body.
    pub code: i64,
    /// The `Error` text; the harness words one when empty.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// The `Retry-After` header, if any.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub retry_after: String,
    /// `before` or `after` to drop the connection instead of answering.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub drop: String,
}

impl ProtonHarnessFault {
    /// Answers the next request to `method path` with `status` and the
    /// Proton `code` (0 for a bare status).
    pub fn answer(method: &str, path: &str, status: u16, code: i64) -> Self {
        Self {
            method: method.to_owned(),
            path: path.to_owned(),
            count: 1,
            status,
            code,
            error: String::new(),
            retry_after: String::new(),
            drop: String::new(),
        }
    }

    /// Drops the connection of the next request to `method path`.
    pub fn drop_connection(method: &str, path: &str, when: ProtonHarnessDrop) -> Self {
        Self {
            drop: match when {
                ProtonHarnessDrop::Before => "before",
                ProtonHarnessDrop::After => "after",
            }
            .to_owned(),
            ..Self::answer(method, path, 0, 0)
        }
    }

    /// Applies to the next `count` requests instead of one.
    pub fn times(mut self, count: u32) -> Self {
        self.count = count;
        self
    }

    /// Sends `Retry-After: <seconds>` with the answer.
    pub fn retry_after(mut self, seconds: u64) -> Self {
        self.retry_after = seconds.to_string();
        self
    }

    /// Words the answer's `Error` field.
    pub fn message(mut self, message: &str) -> Self {
        self.error = message.to_owned();
        self
    }
}

/// An armed fault as the harness holds it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProtonHarnessArmedFault {
    /// The method it matches (empty for any).
    pub method: String,
    /// The path it matches.
    pub path: String,
    /// Requests it still applies to.
    #[serde(rename = "count")]
    pub remaining: u32,
    /// Requests it has applied to.
    pub used: u32,
}

/// One API request the harness saw, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProtonHarnessRequest {
    /// The HTTP method.
    pub method: String,
    /// The path, without the query.
    pub path: String,
    /// The status answered, 0 when the connection was dropped.
    pub status: u16,
    /// Whether an armed fault answered or dropped it.
    pub fault: bool,
}

/// What the last create or update of a draft asked for (the body, which is
/// encrypted to the sender, is left out).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ProtonHarnessDraft {
    /// The subject.
    pub subject: String,
    /// The sending address.
    pub sender: String,
    /// The To addresses.
    pub to: Vec<String>,
    /// The Cc addresses.
    pub cc: Vec<String>,
    /// The Bcc addresses (the server needs them to deliver).
    pub bcc: Vec<String>,
    /// The `ReplyTos` addresses, if the client sent any.
    pub reply_tos: Vec<String>,
    /// The ExternalID (the Message-ID).
    pub external_id: String,
    /// The body's MIME type.
    pub mime_type: String,
    /// The answered or forwarded message's ID.
    pub parent_id: String,
    /// The draft action (0 reply, 1 reply all, 2 forward), when given.
    pub action: Option<i64>,
}

/// One send request (`POST /mail/v4/messages/{draft ID}`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProtonHarnessSent {
    /// The draft sent.
    pub draft_id: String,
    /// The status the server answered (whatever a fault did to it).
    pub status: u16,
    /// The draft as last created or updated through the harness.
    pub draft: Option<ProtonHarnessDraft>,
    /// The packages, one per body form.
    pub packages: Vec<ProtonHarnessPackage>,
}

impl ProtonHarnessSent {
    /// The package that goes to `email`, if any.
    pub fn package_for(&self, email: &str) -> Option<&ProtonHarnessPackage> {
        self.packages
            .iter()
            .find(|package| package.recipients.contains_key(email))
    }

    /// The scheme `email` is sent with ([`ProtonHarnessPackage::INTERNAL`]
    /// and the others), if it is a recipient.
    pub fn scheme_for(&self, email: &str) -> Option<u32> {
        self.package_for(email)
            .and_then(|package| package.recipients.get(email).copied())
    }
}

/// One send package.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProtonHarnessPackage {
    /// The package type: the schemes of its recipients, combined.
    #[serde(rename = "type")]
    pub package_type: u32,
    /// The body's MIME type (`text/plain`, `multipart/mixed`, ...).
    pub mime_type: String,
    /// Each recipient's scheme.
    pub recipients: BTreeMap<String, u32>,
    /// The decrypted body, when the package carries its session key (clear
    /// and clear MIME packages); empty otherwise.
    pub body: String,
    /// Why a body that carried its key did not decrypt.
    #[serde(default)]
    pub body_error: Option<String>,
}

impl ProtonHarnessPackage {
    /// A Proton address, encrypted to its key.
    pub const INTERNAL: u32 = 1;
    /// Outside Proton, in the clear.
    pub const CLEAR: u32 = 4;
    /// Outside Proton, PGP/Inline to the contact's key.
    pub const PGP_INLINE: u32 = 8;
    /// Outside Proton, PGP/MIME to the contact's key.
    pub const PGP_MIME: u32 = 16;
    /// Outside Proton, clear MIME (signed, when the contact asks).
    pub const CLEAR_MIME: u32 = 32;
}

impl ProtonHarness {
    /// Base URL of the control API.
    pub fn control_url(&self) -> &str {
        &self.state().control_url
    }

    /// Creates a user for a sign-in scenario.
    pub fn create_user(&self, user: &ProtonHarnessUser) -> Result<ProtonHarnessCreatedUser> {
        let response = self
            .control_client()?
            .post(self.control("users"))
            .json(user)
            .send()
            .context("failed to reach the Proton harness control API")?;
        checked(response, "creating a user")?
            .json()
            .context("unreadable user")
    }

    /// The current TOTP code of a user created with a TOTP secret.
    pub fn totp_code(&self, username: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Code {
            code: String,
        }
        let response = self
            .control_client()?
            .get(self.control(&format!("totp/{username}")))
            .send()
            .context("failed to reach the Proton harness control API")?;
        let code: Code = checked(response, "reading a TOTP code")?
            .json()
            .context("unreadable TOTP code")?;
        Ok(code.code)
    }

    /// Marks a human verification token (from a 9001 answer) completed,
    /// as the user finishing the check on verify.proton.me would.
    pub fn complete_human_verification(&self, token: &str) -> Result<()> {
        let response = self
            .control_client()?
            .post(self.control(&format!("human-verification/{token}")))
            .send()
            .context("failed to reach the Proton harness control API")?;
        checked(response, "completing human verification").map(drop)
    }

    /// Arms a fault for the next matching requests.
    pub fn arm_fault(&self, fault: &ProtonHarnessFault) -> Result<()> {
        let response = self
            .control_client()?
            .post(self.control("faults"))
            .json(fault)
            .send()
            .context("failed to reach the Proton harness control API")?;
        checked(response, "arming a fault").map(drop)
    }

    /// The faults armed so far, used up or not.
    pub fn faults(&self) -> Result<Vec<ProtonHarnessArmedFault>> {
        self.get_json("faults")
    }

    /// Removes every armed fault.
    pub fn clear_faults(&self) -> Result<()> {
        self.delete("faults")
    }

    /// Every API request seen since the start (or the last
    /// [`Self::clear_requests`]), oldest first.
    pub fn requests(&self) -> Result<Vec<ProtonHarnessRequest>> {
        self.get_json("requests")
    }

    /// Forgets the requests seen so far.
    pub fn clear_requests(&self) -> Result<()> {
        self.delete("requests")
    }

    /// Every send request seen, oldest first.
    pub fn sent(&self) -> Result<Vec<ProtonHarnessSent>> {
        self.get_json("sent")
    }

    fn control(&self, path: &str) -> String {
        format!("{}/{path}", self.control_url().trim_end_matches('/'))
    }

    fn control_client(&self) -> Result<Client> {
        // Creating a user generates RSA keys, which takes a moment.
        Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(60))
            .build()
            .context("failed to construct the proton harness control client")
    }

    fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let response = self
            .control_client()?
            .get(self.control(path))
            .send()
            .context("failed to reach the Proton harness control API")?;
        checked(response, path)?
            .json()
            .with_context(|| format!("unreadable {path} from the Proton harness"))
    }

    fn delete(&self, path: &str) -> Result<()> {
        let response = self
            .control_client()?
            .delete(self.control(path))
            .send()
            .context("failed to reach the Proton harness control API")?;
        checked(response, path).map(drop)
    }
}

fn checked(response: Response, what: &str) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().unwrap_or_default();
    bail!("the Proton harness refused {what} ({status}): {body}")
}

#[cfg(test)]
mod tests {
    use super::{ProtonHarnessDrop, ProtonHarnessFault, ProtonHarnessSent, ProtonHarnessUser};

    #[test]
    fn faults_encode_as_the_front_reads_them() {
        let refused = ProtonHarnessFault::answer("GET", "/core/v4/users", 429, 0)
            .retry_after(2)
            .times(3);
        assert_eq!(
            serde_json::to_value(&refused).expect("encodes"),
            serde_json::json!({
                "method": "GET", "path": "/core/v4/users", "count": 3,
                "status": 429, "code": 0, "retry_after": "2",
            })
        );
        let dropped = ProtonHarnessFault::drop_connection("", "/auth/v4", ProtonHarnessDrop::After);
        assert_eq!(
            serde_json::to_value(&dropped).expect("encodes"),
            serde_json::json!({
                "path": "/auth/v4", "count": 1, "status": 0, "code": 0, "drop": "after",
            })
        );
    }

    #[test]
    fn users_encode_only_their_scenarios() {
        let user = ProtonHarnessUser::new("two", "login")
            .with_mailbox_password("mailbox")
            .with_totp();
        assert_eq!(
            serde_json::to_value(&user).expect("encodes"),
            serde_json::json!({
                "username": "two", "password": "login", "mailbox_password": "mailbox",
                "totp_secret": "JBSWY3DPEHPK3PXP", "human_verification": false,
            })
        );
    }

    #[test]
    fn reads_the_send_record() {
        let sent: Vec<ProtonHarnessSent> = serde_json::from_str(
            r#"[{"draft_id":"d1","status":200,
                 "draft":{"subject":"Hi","sender":"a@proton.local","to":["b@proton.local"],
                          "cc":[],"bcc":["c@example.com"],"reply_tos":[],"external_id":"m@x",
                          "mime_type":"text/plain","parent_id":"","action":null},
                 "packages":[{"type":1,"mime_type":"text/plain","recipients":{"b@proton.local":1},"body":""},
                             {"type":4,"mime_type":"text/plain","recipients":{"c@example.com":4},"body":"Hello"}]}]"#,
        )
        .expect("decodes");
        assert_eq!(sent[0].scheme_for("b@proton.local"), Some(1));
        assert_eq!(
            sent[0]
                .package_for("c@example.com")
                .map(|p| p.body.as_str()),
            Some("Hello")
        );
        assert_eq!(sent[0].scheme_for("nobody@example.com"), None);
        assert_eq!(sent[0].draft.as_ref().map(|d| d.action), Some(None));
    }
}
