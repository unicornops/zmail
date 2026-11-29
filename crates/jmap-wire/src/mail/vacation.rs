//! Vacation responses (RFC 8621 section 8): the automatic reply a
//! server sends to incoming mail while the user is away.

use serde::Serialize;
use serde_json::Value;

use super::UtcDate;
use crate::{
    capability,
    method::{GetObject, NoArguments, Object, PatchObject, SetObject},
    record::record,
};

/// The VacationResponse data type (RFC 8621 section 8), for
/// [`Get`](crate::Get)`<VacationResponse>` and
/// [`Set`](crate::Set)`<VacationResponse>`. Its methods need the vacation
/// response capability and no other.
///
/// An account has exactly one, whose id is [`SINGLETON`](Self::SINGLETON):
/// it can be read and updated, never created or destroyed, which a
/// server refuses with a `singleton` [`SetError`](crate::SetError). So a
/// `Set<VacationResponse>` has no record to create: its
/// [`Create`](SetObject::Create) type, [`NotCreatable`], has no values.
///
/// ```
/// use jmap_wire::{Get, Request, mail::VacationResponse};
///
/// let mut request = Request::new();
/// let call = request.call(Get::<VacationResponse>::new("u1").ids([VacationResponse::SINGLETON]))?;
/// assert_eq!(call.name(), "VacationResponse/get");
/// # Ok::<(), jmap_wire::Error>(())
/// ```
#[derive(Debug, Clone, Copy)]
pub enum VacationResponse {}

impl VacationResponse {
    /// The id of an account's one VacationResponse.
    pub const SINGLETON: &'static str = "singleton";
}

impl Object for VacationResponse {
    const NAME: &'static str = "VacationResponse";
    const CAPABILITY: &'static str = capability::VACATION_RESPONSE;
}

impl GetObject for VacationResponse {
    type Record = VacationResponseRecord;
}

impl SetObject for VacationResponse {
    type Create = NotCreatable;
    type Created = VacationResponseRecord;
    type Arguments = NoArguments;
}

/// A record to create of a data type with none to create, such as
/// [`VacationResponse`]: there are no values of this type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum NotCreatable {}

record! {
    /// The VacationResponse as the server returns it (RFC 8621 section
    /// 8).
    pub struct VacationResponseRecord {
        /// Its id, always [`VacationResponse::SINGLETON`].
        "id" => id: String,
        /// Whether replies are sent.
        "isEnabled" => is_enabled: bool,
        /// The first moment replies go out, if they wait for one.
        "fromDate" => from_date: UtcDate,
        /// The moment replies stop, not included, if they do.
        "toDate" => to_date: UtcDate,
        /// The replies' subject; without one the server picks its own.
        "subject" => subject: String,
        /// The reply as plain text.
        "textBody" => text_body: String,
        /// The reply as HTML.
        "htmlBody" => html_body: String,
    }
}

/// Changes to the VacationResponse (RFC 8621 section 8.2): a
/// [`PatchObject`] with a setter for each property. A property left
/// alone is not in the patch, so the server keeps its value; `None`
/// writes `null`, which clears it.
///
/// ```
/// use jmap_wire::{Set, mail::{VacationResponse, VacationResponseUpdate}};
///
/// let mut set = Set::<VacationResponse>::new("u1");
/// set.update(
///     VacationResponse::SINGLETON,
///     VacationResponseUpdate::new().enabled(true).to_date(None),
/// );
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VacationResponseUpdate(PatchObject);

impl VacationResponseUpdate {
    /// No changes.
    pub fn new() -> Self {
        Self::default()
    }

    fn set(self, name: &str, value: Value) -> Self {
        Self(self.0.set(name, value))
    }

    /// Whether replies are sent.
    pub fn enabled(self, enabled: bool) -> Self {
        self.set("isEnabled", Value::Bool(enabled))
    }

    /// The first moment replies go out; `None` for no wait.
    pub fn from_date(self, date: Option<UtcDate>) -> Self {
        self.set("fromDate", text(date.map(|date| date.as_str().to_owned())))
    }

    /// The moment replies stop; `None` for no end.
    pub fn to_date(self, date: Option<UtcDate>) -> Self {
        self.set("toDate", text(date.map(|date| date.as_str().to_owned())))
    }

    /// The replies' subject; `None` for the server's own.
    pub fn subject(self, subject: Option<String>) -> Self {
        self.set("subject", text(subject))
    }

    /// The reply as plain text; `None` clears it.
    pub fn text_body(self, body: Option<String>) -> Self {
        self.set("textBody", text(body))
    }

    /// The reply as HTML; `None` clears it, and a server may then make
    /// one from the plain text.
    pub fn html_body(self, body: Option<String>) -> Self {
        self.set("htmlBody", text(body))
    }
}

impl From<VacationResponseUpdate> for PatchObject {
    fn from(update: VacationResponseUpdate) -> Self {
        update.0
    }
}

/// `String|null` as JSON.
fn text(value: Option<String>) -> Value {
    value.map_or(Value::Null, Value::String)
}
