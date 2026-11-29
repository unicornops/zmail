//! The Snoozed folder (#138, ADR 0011): the mailbox whose role is
//! `snoozed` (RFC 9979), or a top-level mailbox named "Snoozed" with no
//! role, made on the server when there is neither.

use anyhow::{Context, Result, anyhow, bail};
use jmap_wire::{
    Set,
    mail::{Mailbox, NewMailbox},
};
use zmail_core::{MailboxSnapshot, ProtocolKind, SyncTarget};

use crate::{JmapMailbox, connect_client, fetch_mailboxes, paths, wording};

/// The role, and the name of a folder Zmail makes.
const ROLE: &str = "snoozed";
const NAME: &str = "Snoozed";

/// Gives the `snoozed` role to a top-level mailbox named "Snoozed" (in
/// any case) that has no role, when no mailbox has that role: the
/// folder Zmail makes on servers that do not set the role themselves.
pub(crate) fn find_by_name(mailboxes: &mut [JmapMailbox]) {
    if mailboxes
        .iter()
        .any(|mailbox| mailbox.role.as_deref() == Some(ROLE))
    {
        return;
    }
    if let Some(mailbox) = mailboxes.iter_mut().find(|mailbox| {
        mailbox.role.is_none()
            && mailbox.parent.is_none()
            && mailbox.name.eq_ignore_ascii_case(NAME)
    }) {
        mailbox.role = Some(ROLE.to_owned());
    }
}

/// The `Mailbox/set` that makes the Snoozed folder, and the creation id
/// of the folder in it: a top-level mailbox named "Snoozed". It asks for
/// no role, which not every server lets a client set; [`find_by_name`]
/// gives it one when it is listed.
pub(crate) fn create_set(account_id: &str) -> (Set<Mailbox>, String) {
    let mut set = Set::<Mailbox>::new(account_id);
    let creation_id = set.create(NewMailbox::new(NAME));
    (set, creation_id)
}

/// The account's Snoozed folder, made on the server when there is none,
/// as an empty snapshot for the store to add before the next sync lists
/// it.
pub async fn ensure_snoozed_mailbox(target: &SyncTarget, secret: &str) -> Result<MailboxSnapshot> {
    if target.protocol != ProtocolKind::Jmap {
        bail!("JMAP adapter received a non-JMAP sync target");
    }
    let client = connect_client(&target.endpoint, &target.username, secret, target.auth).await?;
    let (mailboxes, _) = fetch_mailboxes(&client).await?;
    if let Some(mailbox) = mailboxes
        .iter()
        .find(|mailbox| mailbox.role.as_deref() == Some(ROLE))
    {
        return Ok(snapshot(mailbox.name.clone(), mailbox.parent.clone()));
    }

    let (set, creation_id) = create_set(client.account_id());
    let response = client
        .call(set)
        .await
        .map_err(wording::reported)
        .context("failed to create the Snoozed folder")?;
    match response.outcome_of_create(&creation_id) {
        jmap_wire::SetOutcome::Done(_) => Ok(snapshot(NAME.to_owned(), None)),
        jmap_wire::SetOutcome::Refused(error) => Err(anyhow!(
            "the server refused to create the Snoozed folder: {}",
            error
                .description
                .clone()
                .unwrap_or_else(|| format!("{:?}", error.error_type))
        )),
        jmap_wire::SetOutcome::Unanswered => {
            bail!("the server did not say whether it created the Snoozed folder")
        }
    }
}

fn snapshot(name: String, parent: Option<String>) -> MailboxSnapshot {
    MailboxSnapshot {
        name,
        role: Some(ROLE.to_owned()),
        delimiter: Some(paths::DELIMITER.to_owned()),
        parent,
        threads: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::find_by_name;
    use crate::JmapMailbox;

    fn mailbox(name: &str, role: Option<&str>, parent: Option<&str>) -> JmapMailbox {
        JmapMailbox {
            id: format!("m-{name}"),
            name: name.to_owned(),
            own_name: name.rsplit('/').next().unwrap_or(name).to_owned(),
            role: role.map(str::to_owned),
            sort_order: 0,
            parent: parent.map(str::to_owned),
        }
    }

    fn roles(mut mailboxes: Vec<JmapMailbox>) -> Vec<Option<String>> {
        find_by_name(&mut mailboxes);
        mailboxes.into_iter().map(|mailbox| mailbox.role).collect()
    }

    #[test]
    fn a_top_level_snoozed_folder_without_a_role_is_the_snoozed_folder() {
        assert_eq!(
            roles(vec![
                mailbox("Inbox", Some("inbox"), None),
                mailbox("snoozed", None, None),
            ]),
            [Some("inbox".to_owned()), Some("snoozed".to_owned())]
        );
        // Not a nested one, and not when the server names its own.
        assert_eq!(
            roles(vec![mailbox("Projects/Snoozed", None, Some("Projects"))]),
            [None]
        );
        assert_eq!(
            roles(vec![
                mailbox("Snoozed", None, None),
                mailbox("Later", Some("snoozed"), None),
            ]),
            [None, Some("snoozed".to_owned())]
        );
    }
}
