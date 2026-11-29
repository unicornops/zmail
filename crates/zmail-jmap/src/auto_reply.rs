//! Automatic replies (#138): the account's `VacationResponse` (RFC 8621
//! section 8), read with each sync and changed when the user saves one in
//! Zmail.
//!
//! Only a session that offers the vacation response capability is asked,
//! in the session's primary account for it (or, when it names none, the
//! mail account, when that account has the capability). A change is a
//! patch of what the user changed, so what another client set in the
//! other properties stays; the same request reads the singleton back, so
//! the store keeps what the server now holds.

use anyhow::{Result, anyhow, bail};
use jmap_wire::{
    Get, Request, Set,
    capability::VACATION_RESPONSE,
    mail::{UtcDate, VacationResponse, VacationResponseRecord, VacationResponseUpdate},
};
use serde_json::Value;
use zmail_core::{
    SyncTarget,
    auto_reply::{AutoReply, AutoReplyChange},
};

use crate::{
    Connection, connect_client,
    identities::{method_arguments, refusal_reason},
};

/// What a sync learnt of the account's automatic reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerAutoReply {
    /// The server doesn't offer automatic replies.
    NotOffered,
    /// The server's automatic reply.
    Read(AutoReply),
}

/// The account the session keeps automatic replies in, when it offers
/// them.
fn vacation_account(client: &Connection) -> Option<String> {
    let session = client.wire_session();
    if !session.has_capability(VACATION_RESPONSE) {
        return None;
    }
    if let Some(primary) = session.primary_account(VACATION_RESPONSE) {
        return Some(primary.to_owned());
    }
    let mail = client.account_id();
    session
        .accounts
        .get(mail)
        .is_some_and(|account| account.account_capabilities.contains_key(VACATION_RESPONSE))
        .then(|| mail.to_owned())
}

/// A `VacationResponse/get` of the singleton.
pub(crate) fn get_request(account_id: &str) -> Result<Request> {
    let mut request = Request::new();
    request.call(Get::<VacationResponse>::new(account_id).ids([VacationResponse::SINGLETON]))?;
    Ok(request)
}

/// A `VacationResponse/set` of `change`, then a `/get` of the singleton.
pub(crate) fn set_request(account_id: &str, change: &AutoReplyChange) -> Result<Request> {
    let mut update = VacationResponseUpdate::new();
    if let Some(enabled) = change.enabled {
        update = update.enabled(enabled);
    }
    if let Some(date) = &change.from_date {
        update = update.from_date(date.clone().map(UtcDate::new));
    }
    if let Some(date) = &change.to_date {
        update = update.to_date(date.clone().map(UtcDate::new));
    }
    if let Some(subject) = &change.subject {
        update = update.subject(subject.clone());
    }
    if let Some(body) = &change.text_body {
        update = update.text_body(body.clone());
    }
    if let Some(body) = &change.html_body {
        update = update.html_body(body.clone());
    }
    let mut set = Set::<VacationResponse>::new(account_id);
    set.update(VacationResponse::SINGLETON, update);
    let mut request = Request::new();
    request.call(set)?;
    request.call(Get::<VacationResponse>::new(account_id).ids([VacationResponse::SINGLETON]))?;
    Ok(request)
}

/// The account's automatic reply, for the sync; never a request when the
/// session doesn't offer one.
pub(crate) async fn fetch_auto_reply(client: &Connection) -> Result<ServerAutoReply> {
    let Some(account_id) = vacation_account(client) else {
        return Ok(ServerAutoReply::NotOffered);
    };
    let response = client
        .send_first(&get_request(&account_id)?)
        .await
        .map_err(|error| anyhow!("failed to fetch the automatic reply: {error}"))?;
    singleton(response.as_ref()).map(ServerAutoReply::Read)
}

/// Sets what `change` names on the account's server and returns the
/// automatic reply the server then holds. A refusal is the error, with
/// the server's reason.
pub async fn update_auto_reply(
    target: &SyncTarget,
    secret: &str,
    change: &AutoReplyChange,
) -> Result<AutoReply> {
    let client = connect_client(&target.endpoint, &target.username, secret, target.auth).await?;
    update_auto_reply_on(&client, change).await
}

pub(crate) async fn update_auto_reply_on(
    client: &Connection,
    change: &AutoReplyChange,
) -> Result<AutoReply> {
    let Some(account_id) = vacation_account(client) else {
        bail!("this account's server doesn't offer automatic replies");
    };
    let response = client
        .wire()
        .send(&set_request(&account_id, change)?)
        .await
        .map_err(|error| anyhow!("failed to change the automatic reply: {error}"))?;
    let answers = response
        .method_responses
        .iter()
        .map(|answer| serde_json::to_value(answer).ok())
        .collect::<Vec<_>>();
    updated(answers.first().and_then(Option::as_ref))?;
    singleton(answers.get(1).and_then(Option::as_ref))
}

/// Whether a `VacationResponse/set` answer updated the singleton, or why
/// not.
fn updated(method_response: Option<&Value>) -> Result<()> {
    let arguments = method_arguments(method_response, "VacationResponse/set")?;
    let id = VacationResponse::SINGLETON;
    if arguments
        .get("updated")
        .and_then(Value::as_object)
        .is_some_and(|updated| updated.contains_key(id))
    {
        return Ok(());
    }
    match arguments
        .get("notUpdated")
        .and_then(|refused| refused.get(id))
    {
        Some(error) => bail!(
            "the server refused the automatic reply: {}",
            refusal_reason(error)
        ),
        None => bail!("the server did not say whether it changed the automatic reply"),
    }
}

/// The singleton in a `VacationResponse/get` answer.
fn singleton(method_response: Option<&Value>) -> Result<AutoReply> {
    let arguments = method_arguments(method_response, "VacationResponse/get")?;
    let record = arguments
        .get("list")
        .and_then(Value::as_array)
        .and_then(|list| {
            list.iter()
                .find(|record| {
                    record.get("id").and_then(Value::as_str) == Some(VacationResponse::SINGLETON)
                })
                .or_else(|| list.first())
        })
        .ok_or_else(|| anyhow!("the server listed no automatic reply"))?;
    let record: VacationResponseRecord = serde_json::from_value(record.clone())
        .map_err(|error| anyhow!("the server's automatic reply could not be read: {error}"))?;
    Ok(AutoReply {
        enabled: record.is_enabled.unwrap_or(false),
        from_date: record.from_date.map(|date| date.as_str().to_owned()),
        to_date: record.to_date.map(|date| date.as_str().to_owned()),
        subject: record.subject,
        text_body: record.text_body,
        html_body: record.html_body,
    })
}

#[cfg(test)]
#[path = "auto_reply_tests.rs"]
mod tests;
