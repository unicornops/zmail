//! Automatic replies on IMAP accounts (#138, ADR 0012), through the
//! account's ManageSieve server (RFC 5804) and a Sieve `vacation` script
//! (RFC 5230) of Zmail's own.
//!
//! The server is the IMAP host on port 4190, always over STARTTLS
//! ([`managesieve`]). It offers automatic replies when its Sieve has the
//! `vacation` extension; without `date` and `relational` it can't keep
//! days.
//!
//! The safety rules:
//!
//! - Zmail owns exactly one script, [`SCRIPT_NAME`], which starts with
//!   its marker ([`script::MARKER`]). It never writes, activates,
//!   deactivates or deletes any other script, and never reads one beyond
//!   seeing which is active.
//! - Switching on uploads Zmail's script and makes it the active one,
//!   only when no script is active or Zmail's is. Switching off
//!   deactivates it (`SETACTIVE ""`) only when it is the active one, and
//!   keeps it, so the message is there next time.
//! - When another script is active (the user's own mail filters), or a
//!   script of Zmail's name that Zmail didn't write is there, nothing is
//!   changed: [`SieveUpdate::OwnFilters`]. ManageSieve has one active
//!   script, so joining them would mean changing the user's.
//!
//! The state is read back from the server after every change, as the
//! JMAP side does, so the store keeps what the server holds.

use anyhow::{Result, bail};
use zmail_core::{
    AuthKind,
    auto_reply::{AutoReply, AutoReplyChange, AutoReplyLimits, NO_DAYS_REFUSAL},
};

pub mod managesieve;
pub mod script;

use managesieve::{ManageSieve, SieveServer, Unreachable};

/// The one script Zmail keeps on a ManageSieve server.
pub const SCRIPT_NAME: &str = "zmail-vacation";

/// What reading an account's ManageSieve server found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SieveAutoReply {
    /// No ManageSieve server answered, or its Sieve has no `vacation`.
    NotOffered,
    /// The automatic reply (Zmail's script, or off), and what the server
    /// allows.
    Read {
        /// The reply: on when Zmail's script is the active one.
        reply: AutoReply,
        /// What the server allows.
        limits: AutoReplyLimits,
    },
}

/// What a change on a ManageSieve server came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SieveUpdate {
    /// No ManageSieve server with `vacation` answered; nothing changed.
    NotOffered,
    /// The user's own filters are active (or a script of Zmail's name
    /// that Zmail didn't write is there); nothing changed.
    OwnFilters {
        /// The reply as it stands.
        reply: AutoReply,
        /// What the server allows (`own_filters` is set).
        limits: AutoReplyLimits,
    },
    /// The change was made; what the server then holds.
    Saved {
        /// The reply, read back.
        reply: AutoReply,
        /// What the server allows.
        limits: AutoReplyLimits,
    },
}

/// Whether Zmail's script is there, and Zmail's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ours {
    Missing,
    Zmail,
    /// A script of Zmail's name without its marker.
    Foreign,
}

/// The server's scripts, as far as Zmail looks.
#[derive(Debug)]
struct ServerState {
    reply: AutoReply,
    limits: AutoReplyLimits,
    ours: Ours,
    /// Whether Zmail's script is the active one.
    ours_active: bool,
}

/// Connects, checks the server has `vacation` and signs in; `None` when
/// it offers no automatic replies.
async fn open(
    server: &SieveServer,
    username: &str,
    secret: &str,
    auth: AuthKind,
) -> Result<Option<ManageSieve>> {
    let mut session = match ManageSieve::connect(server).await {
        Ok(session) => session,
        Err(error) if error.downcast_ref::<Unreachable>().is_some() => return Ok(None),
        Err(error) => return Err(error),
    };
    if !session.capabilities().has_extension("vacation") {
        session.logout().await;
        return Ok(None);
    }
    session.authenticate(username, secret, auth).await?;
    Ok(Some(session))
}

async fn read_state(session: &mut ManageSieve) -> Result<ServerState> {
    let scripts = session.list_scripts().await?;
    let active = scripts
        .iter()
        .find(|script| script.active)
        .map(|script| script.name.clone());
    let content = if scripts.iter().any(|script| script.name == SCRIPT_NAME) {
        // Only Zmail's own name is ever fetched.
        Some(session.get_script(SCRIPT_NAME).await?)
    } else {
        None
    };
    let parsed = content.as_deref().map(script::read_vacation);
    let ours = match parsed {
        None => Ours::Missing,
        Some(Some(_)) => Ours::Zmail,
        Some(None) => Ours::Foreign,
    };
    let ours_active = ours == Ours::Zmail && active.as_deref() == Some(SCRIPT_NAME);
    let capabilities = session.capabilities();
    let limits = AutoReplyLimits {
        no_days: !(capabilities.has_extension("date") && capabilities.has_extension("relational")),
        own_filters: ours == Ours::Foreign || (active.is_some() && !ours_active),
    };
    let reply = parsed
        .flatten()
        .map(|script| script.reply(ours_active))
        .unwrap_or_default();
    Ok(ServerState {
        reply,
        limits,
        ours,
        ours_active,
    })
}

/// The account's automatic reply on its ManageSieve server, for a sync.
pub async fn read_auto_reply(
    server: &SieveServer,
    username: &str,
    secret: &str,
    auth: AuthKind,
) -> Result<SieveAutoReply> {
    let Some(mut session) = open(server, username, secret, auth).await? else {
        return Ok(SieveAutoReply::NotOffered);
    };
    let state = read_state(&mut session).await;
    session.logout().await;
    let state = state?;
    Ok(SieveAutoReply::Read {
        reply: state.reply,
        limits: state.limits,
    })
}

/// Makes `change` to the account's automatic reply on its ManageSieve
/// server, by the safety rules above, and reads back what the server
/// then holds. Days on a server that can't keep them are an error before
/// anything is written ([`NO_DAYS_REFUSAL`]); so is a refusal by the
/// server, with its words.
pub async fn update_auto_reply(
    server: &SieveServer,
    username: &str,
    secret: &str,
    auth: AuthKind,
    change: &AutoReplyChange,
) -> Result<SieveUpdate> {
    let Some(mut session) = open(server, username, secret, auth).await? else {
        return Ok(SieveUpdate::NotOffered);
    };
    let result = update_on(&mut session, change).await;
    session.logout().await;
    result
}

async fn update_on(session: &mut ManageSieve, change: &AutoReplyChange) -> Result<SieveUpdate> {
    let state = read_state(session).await?;
    if state.limits.own_filters {
        return Ok(SieveUpdate::OwnFilters {
            reply: state.reply,
            limits: state.limits,
        });
    }
    let mut wanted = change.applied_to(&state.reply);
    // Zmail writes plain text only, and Sieve has no other version.
    wanted.html_body = None;
    if state.limits.no_days && (wanted.from_date.is_some() || wanted.to_date.is_some()) {
        bail!(NO_DAYS_REFUSAL);
    }
    let keeps_something = wanted.enabled || wanted.subject.is_some() || wanted.text_body.is_some();
    if state.ours == Ours::Zmail || keeps_something {
        let text = script::write_vacation(&wanted)?;
        if session.capabilities().version.is_some() {
            session.check_script(&text).await?;
        }
        session.put_script(SCRIPT_NAME, &text).await?;
    }
    if wanted.enabled && !state.ours_active {
        session.set_active(SCRIPT_NAME).await?;
    } else if !wanted.enabled && state.ours_active {
        session.set_active("").await?;
    }
    let after = read_state(session).await?;
    Ok(SieveUpdate::Saved {
        reply: after.reply,
        limits: after.limits,
    })
}

#[cfg(test)]
mod managesieve_tests;
#[cfg(test)]
mod script_tests;
#[cfg(test)]
mod vacation_tests;
