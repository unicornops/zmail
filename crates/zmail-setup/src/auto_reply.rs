//! Automatic replies ("out of office", #138), shared by both frontends:
//! which accounts can have them, the form's fields and validation, the
//! change a saved form sends, and the wording of each account's line,
//! the quiet notice beside an account whose replies are on, and the
//! messages after saving. `zmail-ui`'s Settings → Accounts and
//! `zmail-tui`'s Setup → Accounts → Change draw it.
//!
//! The form works in whole days in the user's time zone: the first day
//! from its midnight, the last day up to the midnight after it (the
//! server's end is the first moment no reply goes out). A day the user
//! leaves as it was keeps the server's exact time, which another client
//! may have set to the hour. Zmail writes plain text only: a new message
//! clears a formatted (HTML) version set elsewhere, which would
//! otherwise still say the old thing.
//!
//! JMAP accounts whose server offers `VacationResponse` (RFC 8621
//! section 8) can have them, and IMAP accounts whose server offers
//! ManageSieve (RFC 5804) with the Sieve `vacation` extension (RFC 5230):
//! Zmail keeps a script of its own there, `zmail-vacation`, and won't
//! touch the user's own active filters (`Availability::OwnFilters`). A
//! Sieve server without the `date` extension can't keep days
//! (`Availability::Undated`, [`validate_with`]). Proton keeps its own
//! behind its API, and says so plainly.

use zmail_core::{
    ProtocolKind,
    auto_reply::{AutoReply, AutoReplyChange, AutoReplyLimits, AutoReplyPhase, NO_DAYS_REFUSAL},
    time::{Date, Stamp, TimeZone, ZonedDateTime, parse_timestamp},
};

/// The heading of the account's automatic replies.
pub const HEADING: &str = "Automatic replies";
/// The switch's label.
pub const ENABLED_LABEL: &str = "Send automatic replies";
/// What the dialog is for.
pub const DESCRIPTION: &str = "Your mail server answers new mail while you are away, \
    whether Zmail is running or not. Leave the days empty to start now and carry on until \
    you switch them off.";
/// Said when the server holds a formatted version too.
pub const HTML_NOTE: &str = "This reply also has a formatted version, set in another app. \
    Changing the message here replaces it with plain text.";

/// A field of the form, beside the switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AutoReplyField {
    /// The first day replies go out.
    FirstDay,
    /// The last day replies go out.
    LastDay,
    /// The replies' subject.
    Subject,
    /// The message.
    Message,
}

impl AutoReplyField {
    /// Every field, in the form's order.
    pub const ALL: [Self; 4] = [Self::FirstDay, Self::LastDay, Self::Subject, Self::Message];

    /// The field's label.
    pub fn label(self) -> &'static str {
        match self {
            Self::FirstDay => "First day",
            Self::LastDay => "Last day",
            Self::Subject => "Subject",
            Self::Message => "Message",
        }
    }

    /// What an empty field shows.
    pub fn placeholder(self) -> &'static str {
        match self {
            Self::FirstDay => "YYYY-MM-DD, optional",
            Self::LastDay => "YYYY-MM-DD, optional",
            Self::Subject => "Empty for the server's own",
            Self::Message => "I'm away until… and will reply when I'm back.",
        }
    }
}

/// The form's values, as typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoReplyForm {
    /// The switch.
    pub enabled: bool,
    /// The first day, `YYYY-MM-DD`, or empty.
    pub first_day: String,
    /// The last day, `YYYY-MM-DD`, or empty.
    pub last_day: String,
    /// The subject, or empty.
    pub subject: String,
    /// The message.
    pub message: String,
}

impl AutoReplyForm {
    /// The form filled from `reply`, its days as `zone` shows them.
    pub fn from_reply(reply: &AutoReply, zone: &TimeZone) -> Self {
        Self {
            enabled: reply.enabled,
            first_day: first_day(reply, zone)
                .map(|day| day.to_string())
                .unwrap_or_default(),
            last_day: last_day(reply, zone)
                .map(|day| day.to_string())
                .unwrap_or_default(),
            subject: reply.subject.clone().unwrap_or_default(),
            message: reply.text_body.clone().unwrap_or_default(),
        }
    }

    /// A field's value.
    pub fn value(&self, field: AutoReplyField) -> &str {
        match field {
            AutoReplyField::FirstDay => &self.first_day,
            AutoReplyField::LastDay => &self.last_day,
            AutoReplyField::Subject => &self.subject,
            AutoReplyField::Message => &self.message,
        }
    }

    /// Sets a field's value.
    pub fn set_value(&mut self, field: AutoReplyField, value: String) {
        match field {
            AutoReplyField::FirstDay => self.first_day = value,
            AutoReplyField::LastDay => self.last_day = value,
            AutoReplyField::Subject => self.subject = value,
            AutoReplyField::Message => self.message = value,
        }
    }
}

/// The day replies start on in `zone`, when they wait for one.
fn first_day(reply: &AutoReply, zone: &TimeZone) -> Option<Date> {
    let from = parse_timestamp(reply.from_date.as_deref()?)?;
    Some(from.date_in(zone))
}

/// The last day replies go out on in `zone`, when they end: the day of
/// the moment before the end.
fn last_day(reply: &AutoReply, zone: &TimeZone) -> Option<Date> {
    let to = parse_timestamp(reply.to_date.as_deref()?)?;
    Some(Stamp::from_seconds(to.seconds() - 1)?.date_in(zone))
}

/// Whether an account can have automatic replies, and the reply its
/// server holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// The server's reply, which the user can change.
    Available(AutoReply),
    /// The server's reply, which the user can change, but not to set
    /// days: a Sieve server without the `date` extension.
    Undated(AutoReply),
    /// An IMAP account whose server runs the user's own Sieve filters,
    /// which Zmail won't change.
    OwnFilters,
    /// An account whose server doesn't offer them (or hasn't said yet).
    NotOffered,
    /// An account kind Zmail can't set them on yet.
    NotSupported(ProtocolKind),
}

impl Availability {
    /// Whether the user can change them from Zmail.
    pub fn can_change(&self) -> bool {
        self.reply().is_some()
    }

    /// The reply, when there is one to change.
    pub fn reply(&self) -> Option<&AutoReply> {
        match self {
            Self::Available(reply) | Self::Undated(reply) => Some(reply),
            _ => None,
        }
    }

    /// Whether the server can keep replies to set days.
    pub fn days_allowed(&self) -> bool {
        !matches!(self, Self::Undated(_))
    }
}

/// Whether an account of `protocol` with `stored` and `limits` (the
/// store's `LocalStore::auto_reply` and `LocalStore::auto_reply_limits`)
/// can have automatic replies.
pub fn availability(
    protocol: ProtocolKind,
    stored: Option<AutoReply>,
    limits: AutoReplyLimits,
) -> Availability {
    match (protocol, stored) {
        (ProtocolKind::Proton, _) => Availability::NotSupported(ProtocolKind::Proton),
        (_, None) => Availability::NotOffered,
        (ProtocolKind::Imap, Some(_)) if limits.own_filters => Availability::OwnFilters,
        (ProtocolKind::Imap, Some(reply)) if limits.no_days => Availability::Undated(reply),
        (_, Some(reply)) => Availability::Available(reply),
    }
}

/// `YYYY-MM-DD`, or empty; anything else is an error.
fn parse_day(text: &str) -> Result<Option<Date>, ()> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    Date::parse(text).map(Some).ok_or(())
}

/// The problems with `form`, field by field; none means it can be saved.
/// `today` is the user's today.
pub fn validate(form: &AutoReplyForm, today: Date) -> Vec<(AutoReplyField, String)> {
    validate_with(form, today, true)
}

/// [`validate`] for a server that can keep days (`days_allowed`) or not
/// ([`Availability::days_allowed`]): without, any day is a problem.
pub fn validate_with(
    form: &AutoReplyForm,
    today: Date,
    days_allowed: bool,
) -> Vec<(AutoReplyField, String)> {
    if !days_allowed {
        let mut errors = [AutoReplyField::FirstDay, AutoReplyField::LastDay]
            .into_iter()
            .filter(|field| !form.value(*field).trim().is_empty())
            .map(|field| (field, NO_DAYS_REFUSAL.to_owned()))
            .collect::<Vec<_>>();
        if errors.is_empty() {
            return validate_with(form, today, true);
        }
        errors.extend(
            validate_with(form, today, true)
                .into_iter()
                .filter(|(field, _)| *field == AutoReplyField::Message),
        );
        return errors;
    }
    let mut errors = Vec::new();
    let bad_date = || "Enter a date like 2026-12-24, or leave it empty.".to_owned();
    let first = parse_day(&form.first_day);
    let last = parse_day(&form.last_day);
    if first.is_err() {
        errors.push((AutoReplyField::FirstDay, bad_date()));
    }
    match (first, last) {
        (_, Err(())) => errors.push((AutoReplyField::LastDay, bad_date())),
        (Ok(Some(first)), Ok(Some(last))) if last < first => errors.push((
            AutoReplyField::LastDay,
            "The last day can't be before the first day.".to_owned(),
        )),
        (_, Ok(Some(last))) if form.enabled && last < today => errors.push((
            AutoReplyField::LastDay,
            "That day has passed, so no replies would go out.".to_owned(),
        )),
        _ => {}
    }
    if form.enabled && form.message.trim().is_empty() {
        errors.push((
            AutoReplyField::Message,
            "Write the message people get back.".to_owned(),
        ));
    }
    errors
}

/// The instant a day starts in `zone`, as the server writes it.
fn day_start(day: Date, zone: &TimeZone) -> Option<String> {
    Some(Stamp::from_seconds(day.start_in(zone)?)?.format_utc())
}

/// What saving `form` (already [`validate`]d) changes in `original`, the
/// server's reply it was filled from. Days are read in `zone`.
pub fn change(original: &AutoReply, form: &AutoReplyForm, zone: &TimeZone) -> AutoReplyChange {
    let shown = AutoReplyForm::from_reply(original, zone);
    let mut change = AutoReplyChange::default();
    if form.enabled != original.enabled {
        change.enabled = Some(form.enabled);
    }
    if form.first_day.trim() != shown.first_day {
        let day = parse_day(&form.first_day).ok().flatten();
        change.from_date = Some(day.and_then(|day| day_start(day, zone)));
    }
    if form.last_day.trim() != shown.last_day {
        let day = parse_day(&form.last_day).ok().flatten();
        change.to_date = Some(
            day.and_then(Date::next_day)
                .and_then(|day| day_start(day, zone)),
        );
    }
    let subject = form.subject.trim();
    if subject != shown.subject.trim() {
        change.subject = Some((!subject.is_empty()).then(|| subject.to_owned()));
    }
    if form.message != shown.message {
        let message = form.message.trim_end();
        change.text_body = Some((!message.is_empty()).then(|| message.to_owned()));
        if original.html_body.is_some() {
            change.html_body = Some(None);
        }
    }
    change
}

/// The user's today, from `now`.
fn today(now: &ZonedDateTime) -> Date {
    Date::of(now)
}

/// "On until 4 Jan" and the like, without the leading capital: the
/// state of a reply that the user can change.
fn state(reply: &AutoReply, now: &ZonedDateTime) -> String {
    let zone = now.time_zone();
    let today = today(now);
    let label = |day: Option<Date>| day.map(|day| day.label(today));
    match reply.phase_at(Stamp::from(now)) {
        AutoReplyPhase::Off => "off".to_owned(),
        AutoReplyPhase::Scheduled => {
            match (label(first_day(reply, zone)), label(last_day(reply, zone))) {
                (Some(first), Some(last)) => format!("from {first} to {last}"),
                (Some(first), None) => format!("from {first}"),
                _ => "on".to_owned(),
            }
        }
        AutoReplyPhase::On => match label(last_day(reply, zone)) {
            Some(last) => format!("on until {last}"),
            None => "on".to_owned(),
        },
        AutoReplyPhase::Ended => match label(last_day(reply, zone)) {
            Some(last) => format!("ended on {last}"),
            None => "ended".to_owned(),
        },
    }
}

/// `text` with its first letter a capital.
fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The account's line under [`HEADING`]: its state, or why it can't have
/// automatic replies.
pub fn status(availability: &Availability, now: &ZonedDateTime) -> String {
    match availability {
        Availability::Available(reply) => capitalised(&state(reply, now)),
        Availability::Undated(reply) => capitalised(&state(reply, now)),
        Availability::OwnFilters => "Not available for this account: your server already runs \
            its own mail filters, and Zmail won't change them."
            .to_owned(),
        Availability::NotOffered => {
            "Not available for this account: its server doesn't offer automatic replies.".to_owned()
        }
        Availability::NotSupported(ProtocolKind::Proton) => {
            "Not available for this account yet: Zmail can't set Proton Mail's automatic replies."
                .to_owned()
        }
        Availability::NotSupported(_) => {
            "Not available for this account yet: Zmail can't set this account's automatic replies."
                .to_owned()
        }
    }
}

/// The quiet notice beside an account whose replies are on, or will be:
/// `None` when they are off or have ended.
pub fn notice(reply: &AutoReply, now: &ZonedDateTime) -> Option<String> {
    reply
        .phase_at(Stamp::from(now))
        .is_pending()
        .then(|| format!("Automatic replies {}", state(reply, now)))
}

/// What both frontends say after saving, or when saving fails.
pub mod messages {
    use zmail_core::{auto_reply::AutoReply, time::ZonedDateTime};

    /// Saving a form that changed nothing.
    pub const NOTHING_CHANGED: &str = "Nothing changed.";

    /// The server took the change; `reply` is what it now holds.
    pub fn saved(account: &str, reply: &AutoReply, now: &ZonedDateTime) -> String {
        format!(
            "Saved automatic replies for {account}: {}.",
            super::state(reply, now)
        )
    }

    /// The server didn't take it.
    pub fn refused(account: &str, error: &str) -> String {
        format!("{account}'s server didn't take the automatic replies: {error}")
    }
}

#[cfg(test)]
mod tests;
