// Ported from proton-bridge `internal/services/smtp/smtp.go`
// (`smtpSendMail`, `sendWithKey`, `getParentID`, `createDraft`,
// `createAttachments`, `getRecipients`, `getContactSettings`,
// `constructEmail`),
// `smtp_packages.go` (`createSendReq`,
// `recipients`), `errors.go` (the API error codes) and
// `internal/usertypes/types.go` (`SanitizeEmail`) at v3.27.2
// (3e9f85aa3c676a573b64b1d90829970ded26dbfa,
// https://github.com/ProtonMail/proton-bridge).
// Copyright (c) 2026 Proton AG. Proton Mail Bridge is free software under the
// GNU General Public License, version 3 or (at your option) any later
// version; this file is part of Zmail and is used under GPL-3.0-only.
// Modified by UnicornOps on 2026-10-21: rewritten in Rust for Zmail's
// outbox, which hands over a composed plain-text message rather than MIME
// from an SMTP client, so there is no MIME parsing: the plain body is both
// the "rich" and the plain body, as Bridge's parser makes them for a
// text/plain message. The send recorder (duplicate detection) is
// replaced by the outbox claiming each job once. Attachments are uploaded
// and recipients looked up one at a time rather than in parallel, and the
// attachments' session keys are kept from encryption rather than decrypted
// from the upload response, so a send decrypts nothing the server supplies
// (ADR 0004). If sending fails before the draft is sent, the
// draft is deleted, so outbox retries do not leave drafts behind; Bridge
// leaves it. The MIME body for PGP/MIME and clear MIME recipients is
// written from the composed message (`outgoing.rs`) rather than taken from
// an SMTP client.
// Modified by UnicornOps on 2026-10-24: takes the account's key trust
// decisions for recipients whose contact card pins other keys (see
// `send_prefs.rs`, ADR 0004).
// Modified by UnicornOps on 2026-11-01: recipients kept as `Name
// <address>` are split into the name and the address. The parent message
// comes from the
// outbox message's In-Reply-To and References, as Bridge reads them from
// the MIME it is handed, and its Message-ID is the draft's ExternalID. A
// reply-all is created with the reply-all action, which Bridge cannot
// tell from a reply. `getParentID` does not collect referenced drafts to
// delete after sending: Zmail's drafts are local, so its mail never
// references a Proton draft. The addresses are always combined, so the
// metadata lookups are not limited to the sending address.
// Modified by UnicornOps on 2026-11-02: the sending identity's reply-to
// goes in the MIME body as `Reply-To`, where Bridge finds an SMTP
// client's. Like Bridge, the draft is created without `ReplyTos`
// (go-proton-api's `DraftTemplate` has none), so only the MIME packages
// (PGP/MIME and clear MIME recipients) carry it.
// Modified by UnicornOps on 2026-11-04: a send that was interrupted (Zmail
// stopped mid-send) is found again by its ExternalID, as `getParentID`
// looks messages up. A sent message settles it; a draft that was never
// sent is sent as it is, unless attachments had been uploaded to it (their
// session keys went with the stopped process), in which case it is deleted
// and the message is sent from a new draft.
// Modified by UnicornOps on 2026-11-05: a `SendDraft` that fails without
// proving Proton refused it (a timeout, a dropped connection, a 5xx or
// 429) is marked as possibly sent, so the outbox looks the message up by
// its ExternalID before any retry, as for an interrupted send, rather than
// sending it again from a new draft.
// Modified by UnicornOps on 2026-11-10: `getContactSettings` compares the
// contact's address with the recipient without regard to case (asking
// again in lower case when the address as typed finds no contact), and a
// contact card that may hold settings for the recipient but does not
// verify stops the send with `UnverifiedContactCard`, where Bridge sends
// as if there were no contact (ADR 0004). A card that does not verify and
// holds nothing for the recipient is ignored as in Bridge, and the
// recipient is noted so the user is told to check the contact.
// Modified by UnicornOps on 2026-11-28: `getRecipients` remembers what each
// verified contact card pins and whether it requires encryption, through
// the caller's `RecipientKeys`, and keeps a later send to those pins when
// the card is gone or pins nothing (`send_prefs.rs`, ADR 0004).
// Modified by UnicornOps on 2026-12-02: a send from an address whose keys
// did not unlock says why, naming the key (#694).

//! Sending a message through Proton: Bridge's SMTP service.

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow, bail};
use zmail_core::{
    OutgoingMessage, ReplyAction, UnconfirmedSend,
    key_change::{RecipientKeys, RecipientPins},
    participants::{Participant, envelope_address},
};
use zmail_proton_api::{
    ATTACHMENT_DISPOSITION, Address, AddressStatus, CardType, Client, ContactEmail,
    ContactSettings, CreateAttachmentReq, CreateDraftAction, CreateDraftReq, DraftTemplate,
    EmailAddress, EncryptionScheme, Error, KeyRing, MULTIPART_MIXED, MailSettings, Message,
    MessageFilter, MessageFlags, PublicKey, RecipientType, SendDraftReq, SendPreferences,
    SessionKey, TEXT_HTML, TEXT_PLAIN, UnlockedKey, same_address,
};

use crate::{
    ProtonSession,
    message::INTERNAL_ID_DOMAIN,
    outgoing::{MimeSource, OutgoingFile, build_mime_body},
    send_prefs::{Recipient, build_send_prefs},
    session::ContactWarnings,
};

/// `errCodeAddressDoesNotExist`.
const ADDRESS_DOES_NOT_EXIST: i64 = 33102;
/// `errCodeValidationFailed`.
const VALIDATION_FAILED: i64 = 2001;
/// `errCodeMessageTooLarge`.
const MESSAGE_TOO_LARGE: i64 = 2024;
/// `errCodeInvalidListOfRecipients`.
const INVALID_LIST_OF_RECIPIENTS: i64 = 2002;

/// Sends a composed message from one of the account's addresses
/// (`smtpSendMail`). `keys` holds the served keys the user trusted for
/// recipients whose contact card pins other keys and the pins remembered
/// from earlier verified cards; the send notes there what it sees on
/// verified cards, for the caller to save.
pub(crate) async fn send_message(
    session: &ProtonSession,
    message: &OutgoingMessage,
    keys: &RecipientKeys,
) -> Result<()> {
    send(session, message, keys, None).await
}

/// What the account's mail shows of a message whose send was interrupted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutgoingTrace {
    /// It was sent.
    Sent,
    /// Only its draft, which was never sent: its ID.
    Draft(String),
    /// Nothing: the send stopped before it created the draft.
    None,
}

/// Looks for the message an interrupted send was sending by its
/// Message-ID, the ExternalID its draft was created with, with the
/// metadata lookup `getParentID` makes.
pub(crate) async fn find_outgoing_message(
    session: &ProtonSession,
    message_id: &str,
) -> Result<OutgoingTrace> {
    if message_id.is_empty() {
        bail!("an outgoing message without a Message-ID cannot be looked up");
    }
    let metadata = session
        .client()
        .get_message_metadata(&MessageFilter {
            external_id: message_id.to_owned(),
            ..MessageFilter::default()
        })
        .await
        .context("failed to look the message up")?;
    if metadata
        .iter()
        .any(|metadata| metadata.flags.has(MessageFlags::SENT))
    {
        return Ok(OutgoingTrace::Sent);
    }
    // Listed by ID, oldest first; the newest draft is the last attempt's.
    Ok(metadata
        .iter()
        .rev()
        .find(|metadata| metadata.is_draft())
        .map_or(OutgoingTrace::None, |draft| {
            OutgoingTrace::Draft(draft.id.clone())
        }))
}

/// Sends the draft `draft_id` an interrupted send created
/// ([`find_outgoing_message`]), as [`send_message`] would have.
pub(crate) async fn send_existing_draft(
    session: &ProtonSession,
    draft_id: &str,
    message: &OutgoingMessage,
    keys: &RecipientKeys,
) -> Result<()> {
    send(session, message, keys, Some(draft_id)).await
}

/// [`send_message`], from a new draft or the existing `draft_id`.
async fn send(
    session: &ProtonSession,
    message: &OutgoingMessage,
    recipient_keys: &RecipientKeys,
    draft_id: Option<&str>,
) -> Result<()> {
    message.check_recipients()?;
    // The store checked the envelope when the draft was queued, but an
    // identity edited since, or a job an older Zmail queued, can still
    // carry an address no server should be handed. Checked here, before
    // anything reaches Proton, it fails the job at once, naming the
    // address, as the SMTP and JMAP sends do (#460, #649).
    message.check_addresses()?;
    let client = session.client();
    let mut addresses = client.get_addresses().await?;
    addresses.sort_by_key(|address| address.order);
    let emails: Vec<String> = addresses
        .iter()
        .map(|address| address.email.clone())
        .collect();
    let to: Vec<String> = message
        .to
        .iter()
        .chain(&message.cc)
        .chain(&message.bcc)
        .map(|recipient| envelope_address(recipient))
        .collect();

    let from = message.from_email.as_str();
    let from_addr = get_addr(&addresses, from)
        .ok_or_else(|| anyhow!("{from} is not an address of this Proton account"))?;
    if !from_addr.send || from_addr.status != AddressStatus::ENABLED {
        bail!("cannot send emails from address: {}", from_addr.email);
    }

    // Load the user's mail settings.
    let settings = client
        .get_mail_settings()
        .await
        .context("failed to get mail settings")?;

    let keys = session.unlocked_keys().await?;
    let addr_kr = keys.addresses.get(&from_addr.id).with_context(|| {
        match keys.address_failures.get(&from_addr.id) {
            Some(failure) => format!(
                "the keys of {} are not unlocked: {failure}",
                from_addr.email
            ),
            None => format!("the keys of {} are not unlocked", from_addr.email),
        }
    })?;
    // Use the first key for encrypting the message.
    let addr_key = addr_kr
        .first()
        .context("failed to get first key: the address has no keys")?;

    let mut attachments: Vec<OutgoingFile> = message
        .attachments
        .iter()
        .map(|attachment| OutgoingFile {
            name: attachment.filename.clone(),
            mime_type: attachment.content_type.clone(),
            data: attachment.bytes.clone(),
        })
        .collect();

    // If we have to attach the public key, do it now.
    if settings.attach_public_key {
        let fingerprint = addr_key.fingerprint_hex().to_uppercase();
        attachments.push(OutgoingFile {
            name: format!(
                "publickey - {} - 0x{}.asc",
                addr_key.identity_name(),
                &fingerprint[..fingerprint.len().min(8)]
            ),
            mime_type: "application/pgp-keys".to_owned(),
            data: addr_key.armored_public_key()?.into_bytes(),
        });
    }

    send_with_key(
        client,
        &SendContext {
            settings: &settings,
            user_kr: &keys.user,
            addr_key,
            emails: &emails,
            from,
            to: &to,
            keys: recipient_keys,
            warnings: session.contact_warnings(),
        },
        message,
        &attachments,
        draft_id,
    )
    .await
    .context("failed to send the message through Proton")
    .map_err(explain_unverified_card)
}

/// Finds the account address a message is sent from (`GetAddr`).
fn get_addr<'a>(addresses: &'a [Address], email: &str) -> Option<&'a Address> {
    let email = sanitize_email(email);
    addresses
        .iter()
        .find(|address| address.email.eq_ignore_ascii_case(&email))
}

/// Drops a `+suffix` from the local part (`SanitizeEmail`).
fn sanitize_email(email: &str) -> String {
    let parts: Vec<&str> = email.split('@').collect();
    if parts.len() != 2 {
        return email.to_owned();
    }
    let local = parts[0].split('+').next().unwrap_or_default();
    format!("{local}@{}", parts[1])
}

/// What `sendWithKey` works with besides the message.
struct SendContext<'a> {
    /// The user's mail settings.
    settings: &'a MailSettings,
    /// The user keys, which verify contact cards.
    user_kr: &'a KeyRing,
    /// The sending address's first key.
    addr_key: &'a UnlockedKey,
    /// The account's addresses.
    emails: &'a [String],
    /// The sending address.
    from: &'a str,
    /// Every recipient (the SMTP envelope).
    to: &'a [String],
    /// The served keys the user trusted despite a contact card's pins,
    /// and the pins remembered from earlier verified cards.
    keys: &'a RecipientKeys,
    /// Where contacts whose card did not verify are noted for the user.
    warnings: &'a ContactWarnings,
}

/// Sends the message with the given address key (`sendWithKey`), from a
/// new draft or, resuming an interrupted send, the existing `draft_id`.
async fn send_with_key(
    client: &Client,
    context: &SendContext<'_>,
    message: &OutgoingMessage,
    attachments: &[OutgoingFile],
    draft_id: Option<&str>,
) -> Result<()> {
    let SendContext {
        settings,
        user_kr,
        addr_key,
        emails,
        from,
        to,
        keys,
        warnings,
    } = *context;
    // A plain-text message: the body is the plain body and the rich body.
    let mime_type = TEXT_PLAIN;
    let body = message.text_body.as_str();
    // Drafts keep recipients as `Name <address>`.
    let address = |recipient: &String| {
        let participant = Participant::parse(recipient);
        EmailAddress {
            name: participant.name.unwrap_or_default(),
            address: participant
                .email
                .unwrap_or_else(|| recipient.trim().to_owned()),
        }
    };
    let template = DraftTemplate {
        subject: message.subject.clone(),
        body: body.to_owned(),
        mime_type: mime_type.to_owned(),
        sender: EmailAddress {
            name: message.from_name.clone().unwrap_or_default(),
            address: from.to_owned(),
        },
        to_list: message.to.iter().map(address).collect(),
        cc_list: message.cc.iter().map(address).collect(),
        bcc_list: message.bcc.iter().map(address).collect(),
        external_id: message.message_id.clone().unwrap_or_default(),
        ..DraftTemplate::default()
    };
    // In the MIME only, as Bridge sends an SMTP client's Reply-To.
    let reply_to: Vec<EmailAddress> = message.reply_to.iter().map(address).collect();
    let mime_body = build_mime_body(
        &MimeSource {
            from: &template.sender,
            to: &template.to_list,
            cc: &template.cc_list,
            reply_to: &reply_to,
            subject: &template.subject,
            text: body,
            message_id: message.message_id.as_deref(),
            in_reply_to: message.in_reply_to.as_deref(),
            references: &message.references,
        },
        attachments,
    );

    let existing = match draft_id {
        Some(draft_id) => resumable_draft(client, draft_id).await?,
        None => None,
    };
    let draft = match existing {
        Some(draft) => draft,
        None => {
            let mut references = message.references.clone();
            if let Some(in_reply_to) = &message.in_reply_to {
                references.push(in_reply_to.clone());
            }
            // A parent that cannot be found leaves the message unthreaded
            // at Proton, never unsent.
            let parent_id = get_parent_id(client, &references).await.unwrap_or_default();
            let action = draft_action(message);

            create_draft(
                client, addr_key, emails, from, to, &parent_id, action, template,
            )
            .await
            .map_err(|error| draft_error(&error).unwrap_or_else(|| anyhow!(error)))
            .context("failed to create draft")?
        }
    };

    let prepared = async {
        let att_keys = create_attachments(client, addr_key, &draft.metadata.id, attachments)
            .await
            .context("failed to create attachments")?;
        let recipients = get_recipients(client, user_kr, settings, &draft, keys, warnings)
            .await
            .context("failed to get recipients")?;
        create_send_req(addr_key, &mime_body, body, body, &recipients, &att_keys)
            .context("failed to create packages")
    }
    .await;
    let req = match prepared {
        Ok(req) => req,
        Err(error) => {
            // Nothing was sent: remove the draft so a retry starts clean.
            let _ = client
                .delete_messages(std::slice::from_ref(&draft.metadata.id))
                .await;
            return Err(error);
        }
    };

    client
        .send_draft(&draft.metadata.id, &req)
        .await
        .map_err(send_error)
        .context("failed to send draft")?;
    Ok(())
}

/// A failed `SendDraft`, marked [`UnconfirmedSend`] when Proton may have
/// sent the message all the same ([`Error::may_have_been_carried_out`]).
/// Everything before it (the draft, the attachments, the recipients'
/// keys, the packages) sends nothing, so its failures are always definite
/// and keep their retry from a new draft. An unconfirmed send is never
/// sent again blind: the outbox looks the message up first
/// ([`find_outgoing_message`]), sends its draft if that is all there is,
/// and starts again only when there is no trace. Bridge's client
/// (go-proton-api) repeats a request that got no answer as it is, so
/// Bridge too sends the same draft again after a timeout, but without
/// looking first.
fn send_error(error: Error) -> anyhow::Error {
    let unconfirmed = error.may_have_been_carried_out();
    let error = anyhow!(error);
    if unconfirmed {
        error.context(UnconfirmedSend)
    } else {
        error
    }
}

/// The draft an interrupted send created, to send as it is: created with
/// the message's recipients, parent and ExternalID. When attachments had
/// been uploaded to it, it is deleted instead (`None`): their session
/// keys went with the stopped process, and a send decrypts nothing the
/// server supplies, so the message goes from a new draft.
async fn resumable_draft(client: &Client, draft_id: &str) -> Result<Option<Message>> {
    let draft = client
        .get_message(draft_id)
        .await
        .context("failed to get the draft")?;
    if draft.metadata.num_attachments == 0 {
        return Ok(Some(draft));
    }
    client
        .delete_messages(&[draft_id.to_owned()])
        .await
        .context("failed to delete the draft")?;
    Ok(None)
}

/// Bridge's typed errors for draft creation.
fn draft_error(error: &Error) -> Option<anyhow::Error> {
    if error.status() != Some(422) {
        return None;
    }
    match error.code()?.0 {
        VALIDATION_FAILED => Some(anyhow!("Proton rejected the message: validation failed")),
        MESSAGE_TOO_LARGE => Some(anyhow!("the message is too large for Proton")),
        INVALID_LIST_OF_RECIPIENTS => Some(anyhow!("Proton rejected the list of recipients")),
        _ => None,
    }
}

/// Finds the Proton message a reply answers from its References and
/// In-Reply-To ids (`getParentID`): an internal reference names it by ID;
/// otherwise the last external reference is looked up by external ID, and
/// counts when exactly one sent or received message has it, or exactly
/// one of several was sent by this account. Empty when there is none.
async fn get_parent_id(client: &Client, references: &[String]) -> Result<String, Error> {
    let mut parent_id = String::new();
    let (internal, external): (Vec<&String>, Vec<&String>) = references
        .iter()
        .partition(|reference| reference.contains(INTERNAL_ID_DOMAIN));

    // Try to find a parent ID in the internal references.
    for internal in internal {
        let id = internal
            .strip_suffix(&format!("@{INTERNAL_ID_DOMAIN}"))
            .unwrap_or(internal);
        let metadata = client
            .get_message_metadata(&MessageFilter {
                id: vec![id.to_owned()],
                ..MessageFilter::default()
            })
            .await?;
        // A referenced draft is not a parent (Bridge deletes such drafts
        // after sending; Zmail's mail never references one).
        if let Some(metadata) = metadata.iter().rev().find(|metadata| !metadata.is_draft()) {
            parent_id = metadata.id.clone();
        }
    }

    // If no parent was found, try to find it in the last external
    // reference.
    if let (true, Some(last)) = (parent_id.is_empty(), external.last()) {
        let metadata = client
            .get_message_metadata(&MessageFilter {
                external_id: (*last).clone(),
                ..MessageFilter::default()
            })
            .await?;
        match metadata.as_slice() {
            [only] => {
                // Only a message that has been sent or received can be
                // referenced.
                if only.flags.has(MessageFlags::SENT) || only.flags.has(MessageFlags::RECEIVED) {
                    parent_id = only.id.clone();
                }
            }
            [] => {}
            several => {
                if let Some(sent) = several
                    .iter()
                    .find(|metadata| metadata.flags.has(MessageFlags::SENT))
                {
                    parent_id = sent.id.clone();
                }
            }
        }
    }
    Ok(parent_id)
}

/// How the draft answers its parent: a message with an In-Reply-To
/// replies (to all, when it came from reply-all), anything else forwards,
/// as in Bridge's `createDraft`.
fn draft_action(message: &OutgoingMessage) -> CreateDraftAction {
    match (message.in_reply_to.is_some(), message.reply_action) {
        (true, Some(ReplyAction::ReplyAll)) => CreateDraftAction::ReplyAll,
        (true, _) => CreateDraftAction::Reply,
        (false, _) => CreateDraftAction::Forward,
    }
}

/// Creates the draft to send (`createDraft`).
#[allow(clippy::too_many_arguments)]
async fn create_draft(
    client: &Client,
    addr_key: &UnlockedKey,
    emails: &[String],
    from: &str,
    to: &[String],
    parent_id: &str,
    action: CreateDraftAction,
    mut template: DraftTemplate,
) -> Result<Message, Error> {
    // Check sender: set the sender if it's missing.
    if template.sender.address.is_empty() {
        template.sender.address = from.to_owned();
    }

    // Check that the sending address is owned by the user, and if so,
    // sanitize it.
    let sanitized = sanitize_email(&template.sender.address);
    let Some(owned) = emails
        .iter()
        .find(|email| email.eq_ignore_ascii_case(&sanitized))
    else {
        return Err(Error::Package(format!(
            "address {:?} is not owned by user",
            template.sender.address
        )));
    };
    template.sender.address = construct_email(&template.sender.address, owned);

    // Check ToList: ensure that ToList only contains addresses we actually
    // plan to send to.
    template
        .to_list
        .retain(|address| to.contains(&address.address));

    // Check BCCList: any recipients not present in the ToList or CCList are
    // BCC recipients.
    for recipient in to {
        let listed = template
            .to_list
            .iter()
            .chain(&template.cc_list)
            .chain(&template.bcc_list)
            .any(|address| &address.address == recipient);
        if !listed {
            template.bcc_list.push(EmailAddress {
                name: String::new(),
                address: recipient.clone(),
            });
        }
    }

    client
        .create_draft(
            addr_key,
            CreateDraftReq {
                message: template,
                parent_id: parent_id.to_owned(),
                action,
                ..CreateDraftReq::default()
            },
        )
        .await
}

/// Uploads the attachments to the draft and returns their session keys by
/// attachment ID (`createAttachments`).
async fn create_attachments(
    client: &Client,
    addr_key: &UnlockedKey,
    draft_id: &str,
    attachments: &[OutgoingFile],
) -> Result<BTreeMap<String, SessionKey>> {
    let mut keys = BTreeMap::new();
    for attachment in attachments {
        // Zmail attachments have no content ID, so they are never inline.
        let req = CreateAttachmentReq {
            message_id: draft_id.to_owned(),
            filename: attachment.name.clone(),
            // Exclude name from params since this is already provided
            // using Filename.
            mime_type: without_name_params(&attachment.mime_type),
            disposition: ATTACHMENT_DISPOSITION.to_owned(),
            content_id: String::new(),
            body: attachment.data.clone(),
        };
        let (uploaded, key) = client
            .upload_attachment(addr_key, &req)
            .await
            .context("failed to upload attachment")?;
        keys.insert(uploaded.id, key);
    }
    Ok(keys)
}

/// Drops the `name` and `filename` parameters from a media type.
fn without_name_params(media_type: &str) -> String {
    let mut parts = media_type.split(';').map(str::trim);
    let mut out = parts.next().unwrap_or_default().to_owned();
    for param in parts.filter(|param| !param.is_empty()) {
        let key = param
            .split('=')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if key != "name" && key != "filename" {
            out.push_str("; ");
            out.push_str(param);
        }
    }
    out
}

/// Works out how to send to each recipient of the draft
/// (`getRecipients`).
async fn get_recipients(
    client: &Client,
    user_kr: &KeyRing,
    settings: &MailSettings,
    draft: &Message,
    keys: &RecipientKeys,
    warnings: &ContactWarnings,
) -> Result<Recipients> {
    let meta = &draft.metadata;
    let mut recipients = Recipients::new();
    for address in meta
        .to_list
        .iter()
        .chain(&meta.cc_list)
        .chain(&meta.bcc_list)
    {
        let recipient = address.address.clone();
        let (pub_keys, recipient_type) = match client.get_public_keys(&recipient).await {
            Ok(keys) => keys,
            Err(error)
                if error.status() == Some(422)
                    && error.code().map(|code| code.0) == Some(ADDRESS_DOES_NOT_EXIST) =>
            {
                bail!("recipient address does not exist: {recipient}");
            }
            Err(error) => {
                return Err(anyhow!(error))
                    .with_context(|| format!("failed to get public key for {recipient}"));
            }
        };
        let contact_settings = get_contact_settings(client, user_kr, &recipient)
            .await
            .with_context(|| format!("failed to get contact settings for {recipient}"))?;
        // A card that did not verify but holds nothing for the recipient
        // does not stop the send; the user is told to check the contact.
        warnings.record(&recipient, contact_settings.card_unverified);
        let prefs = recipient_prefs(
            &recipient,
            keys,
            &contact_settings,
            settings,
            &pub_keys,
            &draft.mime_type,
            recipient_type == RecipientType::Internal,
        )?;
        recipients.insert(recipient, prefs);
    }
    Ok(recipients)
}

/// How to send to one recipient: Bridge's send preferences from the
/// contact card, kept to what Zmail remembers of earlier verified cards
/// (ADR 0004, "Contact cards that go missing").
///
/// Only a card that verified can pin keys or ask for encryption (a
/// missing card, and one that did not verify, read as no settings), so a
/// card that does either is noted in `keys`, before anything can stop the
/// send, for the caller to save.
fn recipient_prefs(
    recipient: &str,
    keys: &RecipientKeys,
    contact_settings: &ContactSettings,
    settings: &MailSettings,
    pub_keys: &[PublicKey],
    mime_type: &str,
    is_internal: bool,
) -> Result<SendPreferences> {
    let remembered = keys.pins_for(recipient);
    if let Some(updated) = RecipientPins::seen_on_card(
        recipient,
        contact_settings.keys.iter().map(|key| key.fingerprint()),
        contact_settings.encrypt == Some(true),
        remembered,
    ) {
        keys.note(updated);
    }
    build_send_prefs(
        &Recipient {
            address: recipient,
            trusted: &keys.trusted,
            remembered,
        },
        contact_settings,
        settings,
        pub_keys,
        mime_type,
        is_internal,
    )
}

/// What the user's contact card says about a recipient
/// (`getContactSettings`).
///
/// Addresses are compared without regard to case (Bridge compares them
/// exactly), and a card that may hold settings for the recipient but does
/// not verify stops the send with [`UnverifiedContactCard`] where Bridge
/// carries on as if there were no contact (ADR 0004).
async fn get_contact_settings(
    client: &Client,
    user_kr: &KeyRing,
    recipient: &str,
) -> Result<ContactSettings> {
    let mut contacts = client
        .get_all_contact_emails(recipient)
        .await
        .context("failed to get contact data")?;
    // The contact may be saved in lower case under an address typed with
    // capitals.
    let lowered = recipient.to_lowercase();
    if find_contact(&contacts, recipient).is_none() && lowered != recipient {
        contacts = client
            .get_all_contact_emails(&lowered)
            .await
            .context("failed to get contact data")?;
    }
    let Some(contact) = find_contact(&contacts, recipient) else {
        return Ok(ContactSettings::default());
    };
    let contact = client
        .get_contact(&contact.contact_id)
        .await
        .context("failed to get contact")?;
    contact
        .get_settings(user_kr, recipient, CardType::SIGNED)
        .map_err(|error| contact_settings_error(recipient, error))
}

/// The contact address that is `recipient`, whatever its case.
fn find_contact<'a>(contacts: &'a [ContactEmail], recipient: &str) -> Option<&'a ContactEmail> {
    contacts
        .iter()
        .find(|contact| same_address(&contact.email, recipient))
}

/// A send stopped because the recipient's contact card may hold send
/// settings or pinned keys but did not verify, so Zmail cannot tell what
/// the user asked for. Sending anyway could send unencrypted, or to a key
/// the user never pinned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnverifiedContactCard {
    /// The recipient's address.
    pub recipient: String,
    /// Why the card was not accepted (for logs; not shown).
    pub reason: String,
}

impl std::fmt::Display for UnverifiedContactCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Not sent: the Proton contact for {} has encryption settings Zmail could not verify. \
             Open that contact in the Proton Mail web app, check its keys and encryption \
             settings and save it, then send again.",
            self.recipient
        )
    }
}

impl std::error::Error for UnverifiedContactCard {}

fn contact_settings_error(recipient: &str, error: Error) -> anyhow::Error {
    match error {
        Error::ContactCardUnverified { reason, .. } => anyhow::Error::new(UnverifiedContactCard {
            recipient: recipient.to_owned(),
            reason,
        }),
        error => anyhow::Error::new(error),
    }
}

/// Puts an [`UnverifiedContactCard`] found anywhere in `error` at the
/// front, so the message the outbox shows says what to do rather than
/// "failed to send the message through Proton".
fn explain_unverified_card(error: anyhow::Error) -> anyhow::Error {
    let card = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<UnverifiedContactCard>())
        .cloned();
    match card {
        Some(card) => error.context(card),
        None => error,
    }
}

/// Each recipient's send preferences, by address (`recipients`).
type Recipients = BTreeMap<String, SendPreferences>;

/// The recipients with one of the schemes (`recipients.scheme`).
fn with_scheme(recipients: &Recipients, schemes: &[EncryptionScheme]) -> Recipients {
    recipients
        .iter()
        .filter(|(_, prefs)| schemes.contains(&prefs.encryption_scheme))
        .map(|(address, prefs)| (address.clone(), prefs.clone()))
        .collect()
}

/// The recipients with one of the formats (`recipients.content`).
fn with_content(recipients: &Recipients, mime_types: &[&str]) -> Recipients {
    recipients
        .iter()
        .filter(|(_, prefs)| mime_types.contains(&prefs.mime_type.as_str()))
        .map(|(address, prefs)| (address.clone(), prefs.clone()))
        .collect()
}

/// Builds the send packages (`createSendReq`).
fn create_send_req(
    key: &UnlockedKey,
    mime_body: &str,
    rich_body: &str,
    plain_body: &str,
    recipients: &Recipients,
    att_keys: &BTreeMap<String, SessionKey>,
) -> Result<SendDraftReq> {
    let mut req = SendDraftReq::default();

    let mime = with_scheme(
        recipients,
        &[EncryptionScheme::PGP_MIME, EncryptionScheme::CLEAR_MIME],
    );
    if !mime.is_empty() {
        req.add_mime_package(key, mime_body, &mime)?;
    }

    let text = with_scheme(
        recipients,
        &[
            EncryptionScheme::INTERNAL,
            EncryptionScheme::CLEAR,
            EncryptionScheme::PGP_INLINE,
        ],
    );
    if !text.is_empty() {
        let html = with_content(&text, &[TEXT_HTML]);
        if !html.is_empty() {
            req.add_text_package(key, rich_body, TEXT_HTML, &html, att_keys)?;
        }
        let plain = with_content(&text, &[TEXT_PLAIN]);
        if !plain.is_empty() {
            req.add_text_package(key, plain_body, TEXT_PLAIN, &plain, att_keys)?;
        }
        if !with_content(&text, &[MULTIPART_MIXED]).is_empty() {
            bail!("invalid MIME type for MIME package: {MULTIPART_MIXED}");
        }
    }

    Ok(req)
}

/// Keeps a `+suffix` of the header address on the account address
/// (`constructEmail`).
fn construct_email(header_email: &str, address_email: &str) -> String {
    let split_at_header: Vec<&str> = header_email.split('@').collect();
    if split_at_header.len() != 2 {
        return address_email.to_owned();
    }
    let split_plus: Vec<&str> = split_at_header[0].split('+').collect();
    if split_plus.len() != 2 {
        return address_email.to_owned();
    }
    let split_at_address: Vec<&str> = address_email.split('@').collect();
    if split_at_address.len() != 2 {
        return address_email.to_owned();
    }
    format!(
        "{}+{}@{}",
        split_at_address[0], split_plus[1], split_at_address[1]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
    use zmail_proton_api::{RecipientKey, SignatureType};

    use zmail_core::key_change::{EncryptionKeyMissing, KeyTrust, PinnedKeyChanged};

    use crate::send_prefs::tests::{KEY_A, KEY_B};

    #[test]
    fn finds_the_contact_whatever_the_case_of_the_address() {
        let contacts = vec![
            ContactEmail {
                email: "alice@example.com".to_owned(),
                contact_id: "alice".to_owned(),
                ..ContactEmail::default()
            },
            ContactEmail {
                email: "Bob@Example.com".to_owned(),
                contact_id: "bob".to_owned(),
                ..ContactEmail::default()
            },
        ];
        for typed in ["bob@example.com", "BOB@EXAMPLE.COM", "Bob@Example.com"] {
            assert_eq!(
                find_contact(&contacts, typed).map(|contact| contact.contact_id.as_str()),
                Some("bob"),
                "{typed}"
            );
        }
        assert!(find_contact(&contacts, "bobby@example.com").is_none());
    }

    /// Contacts whose card did not verify but stopped nothing are named
    /// once each for the user, until a later send finds them in order.
    #[test]
    fn contacts_with_an_unverifiable_card_are_named_once_for_the_user() {
        let warnings = ContactWarnings::default();
        assert!(warnings.message().is_none());

        warnings.record("Bob@Example.com", true);
        warnings.record("bob@example.com", true);
        let message = warnings.message().expect("a warning");
        assert_eq!(
            message,
            "Check the contact for bob@example.com in the Proton Mail web app: Zmail could not \
             verify its contact card when sending and ignored it"
        );

        warnings.record("alice@example.com", true);
        let message = warnings.message().expect("a warning");
        assert!(
            message.starts_with(
                "Check the contacts for alice@example.com and bob@example.com in the Proton Mail \
                 web app"
            ),
            "{message}"
        );
        for other in ["c@example.com", "d@example.com", "e@example.com"] {
            warnings.record(other, true);
        }
        let message = warnings.message().expect("a warning");
        assert!(
            message.contains("alice@example.com, bob@example.com, c@example.com and 2 more"),
            "{message}"
        );

        // A later send that finds the contact in order takes it off.
        for fixed in [
            "alice@example.com",
            "c@example.com",
            "d@example.com",
            "e@example.com",
        ] {
            warnings.record(fixed, false);
        }
        assert!(warnings.message().expect("bob").contains("bob@example.com"));
        warnings.record("BOB@example.com", false);
        assert!(warnings.message().is_none());
    }

    /// A card that did not verify stops the send with a message that says
    /// what to do, in front of the generic send failure, and stays
    /// findable in the chain.
    #[test]
    fn an_unverified_contact_card_explains_itself_in_the_send_error() {
        let error = contact_settings_error(
            "bob@example.com",
            Error::ContactCardUnverified {
                email: "bob@example.com".to_owned(),
                reason: "signature verification failed".to_owned(),
            },
        )
        .context("failed to get contact settings for bob@example.com")
        .context("failed to get recipients")
        .context("failed to send the message through Proton");
        let error = explain_unverified_card(error);
        let message = error.to_string();
        assert!(message.starts_with("Not sent: the Proton contact for bob@example.com"));
        assert!(message.contains("could not verify"), "{message}");
        assert!(message.contains("Proton Mail web app"), "{message}");
        let card = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<UnverifiedContactCard>())
            .expect("found in the chain");
        assert_eq!(card.reason, "signature verification failed");

        // Other failures keep their message.
        let other = explain_unverified_card(
            contact_settings_error("bob@example.com", Error::Key("bad boolean".to_owned()))
                .context("failed to send the message through Proton"),
        );
        assert_eq!(
            other.to_string(),
            "failed to send the message through Proton"
        );
    }

    #[test]
    fn replies_reply_and_everything_else_forwards() {
        let message = |in_reply_to: Option<&str>, action| OutgoingMessage {
            from_email: "zmail@proton.local".to_owned(),
            from_name: None,
            to: vec!["bob@example.com".to_owned()],
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: Vec::new(),
            subject: "Re: Hi".to_owned(),
            text_body: String::new(),
            attachments: Vec::new(),
            message_id: None,
            in_reply_to: in_reply_to.map(str::to_owned),
            references: Vec::new(),
            reply_action: action,
        };
        assert_eq!(
            draft_action(&message(Some("p@x"), Some(ReplyAction::Reply))),
            CreateDraftAction::Reply
        );
        assert_eq!(
            draft_action(&message(Some("p@x"), Some(ReplyAction::ReplyAll))),
            CreateDraftAction::ReplyAll
        );
        // An In-Reply-To from elsewhere still replies, as in Bridge.
        assert_eq!(
            draft_action(&message(Some("p@x"), None)),
            CreateDraftAction::Reply
        );
        assert_eq!(
            draft_action(&message(None, Some(ReplyAction::Forward))),
            CreateDraftAction::Forward
        );
        assert_eq!(
            draft_action(&message(None, None)),
            CreateDraftAction::Forward
        );
    }

    #[test]
    fn keeps_plus_suffixes_as_bridge_does() {
        assert_eq!(
            construct_email("alice+news@proton.me", "Alice@proton.me"),
            "Alice+news@proton.me"
        );
        assert_eq!(
            construct_email("alice@proton.me", "Alice@proton.me"),
            "Alice@proton.me"
        );
        assert_eq!(sanitize_email("alice+news@proton.me"), "alice@proton.me");
        assert_eq!(sanitize_email("not-an-address"), "not-an-address");
    }

    #[test]
    fn strips_name_parameters_from_attachment_types() {
        assert_eq!(
            without_name_params("text/csv; charset=utf-8; name=\"r.csv\""),
            "text/csv; charset=utf-8"
        );
        assert_eq!(
            without_name_params("application/pdf;FileName=x.pdf"),
            "application/pdf"
        );
        assert_eq!(without_name_params("image/png"), "image/png");
    }

    fn prefs(scheme: EncryptionScheme, mime: &str) -> SendPreferences {
        SendPreferences {
            encryption_scheme: scheme,
            mime_type: mime.to_owned(),
            ..SendPreferences::default()
        }
    }

    #[test]
    fn groups_recipients_by_scheme_and_format() {
        let recipients = Recipients::from([
            ("a".to_owned(), prefs(EncryptionScheme::CLEAR, TEXT_PLAIN)),
            ("b".to_owned(), prefs(EncryptionScheme::INTERNAL, TEXT_HTML)),
            (
                "c".to_owned(),
                prefs(EncryptionScheme::CLEAR_MIME, MULTIPART_MIXED),
            ),
        ]);
        let text = with_scheme(
            &recipients,
            &[EncryptionScheme::INTERNAL, EncryptionScheme::CLEAR],
        );
        assert_eq!(text.keys().collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(
            with_content(&text, &[TEXT_HTML]).keys().collect::<Vec<_>>(),
            ["b"]
        );
    }

    #[test]
    fn builds_one_package_per_format() {
        // A key of our own: the test user key, unlocked.
        let keyring = zmail_proton_api::Keys(vec![test_key()])
            .unlock(b"password", None)
            .expect("unlock");
        let key = keyring.first().expect("key");
        let internal = SendPreferences {
            encrypt: true,
            pub_key: Some(RecipientKey::from_armored(KEY_A).expect("key")),
            signature_type: SignatureType::DETACHED,
            ..prefs(EncryptionScheme::INTERNAL, TEXT_HTML)
        };
        // PGP/MIME to a key we hold, so the package can be opened here.
        let pgp_mime = SendPreferences {
            encrypt: true,
            pub_key: Some(key.recipient_key()),
            signature_type: SignatureType::DETACHED,
            ..prefs(EncryptionScheme::PGP_MIME, MULTIPART_MIXED)
        };
        let clear_mime = SendPreferences {
            signature_type: SignatureType::DETACHED,
            ..prefs(EncryptionScheme::CLEAR_MIME, MULTIPART_MIXED)
        };
        let recipients = Recipients::from([
            ("a".to_owned(), prefs(EncryptionScheme::CLEAR, TEXT_PLAIN)),
            ("b".to_owned(), internal),
            ("c".to_owned(), pgp_mime),
            ("d".to_owned(), clear_mime),
        ]);
        let req = create_send_req(
            key,
            "MIME-Version: 1.0\r\n\r\nhi",
            "<p>hi</p>",
            "hi",
            &recipients,
            &BTreeMap::new(),
        )
        .expect("packages");
        let types: Vec<&str> = req
            .packages
            .iter()
            .map(|package| package.mime_type.as_str())
            .collect();
        assert_eq!(types, [MULTIPART_MIXED, TEXT_HTML, TEXT_PLAIN]);

        // One MIME package serves both MIME schemes: a key packet for the
        // PGP/MIME recipient, the session key for the clear one.
        let mime = &req.packages[0];
        assert_eq!(mime.kind, EncryptionScheme(16 | 32));
        assert!(mime.body_key.is_some());
        assert!(mime.addresses["d"].body_key_packet.is_empty());
        let mut message = BASE64
            .decode(&mime.addresses["c"].body_key_packet)
            .expect("b64");
        message.extend(BASE64.decode(&mime.body).expect("b64"));
        assert_eq!(
            keyring
                .decrypt_binary(&message)
                .expect("decrypts")
                .as_slice(),
            b"MIME-Version: 1.0\r\n\r\nhi"
        );
    }

    fn test_key() -> zmail_proton_api::Key {
        serde_json::from_value(serde_json::json!({
            "ID": "k",
            "PrivateKey": include_str!("../../zmail-proton-api/src/testdata/keys/user-key-password.asc"),
            "Primary": 1,
            "Active": 1,
            "Flags": 3,
        }))
        .expect("key")
    }

    fn served(armored: &str) -> zmail_proton_api::PublicKey {
        zmail_proton_api::PublicKey {
            flags: zmail_proton_api::KeyFlags(
                zmail_proton_api::KeyFlags::TRUSTED | zmail_proton_api::KeyFlags::ACTIVE,
            ),
            public_key: armored.to_owned(),
        }
    }

    fn fingerprint(armored: &str) -> String {
        RecipientKey::from_armored(armored)
            .expect("key")
            .fingerprint()
            .to_ascii_uppercase()
    }

    /// The whole story of #463 for one recipient, with the record saved
    /// and read back between sends as the outbox does.
    #[test]
    fn a_card_that_goes_missing_stops_the_send_until_the_new_key_is_trusted() {
        let card = ContactSettings {
            keys: vec![RecipientKey::from_armored(KEY_B).expect("key")],
            encrypt: Some(true),
            ..ContactSettings::default()
        };
        let settings = MailSettings::default();
        let prefs = |keys: &RecipientKeys,
                     contact: &ContactSettings,
                     served: &[zmail_proton_api::PublicKey],
                     internal: bool| {
            recipient_prefs(
                "Bob@Example.org",
                keys,
                contact,
                &settings,
                served,
                TEXT_PLAIN,
                internal,
            )
        };

        // A send with the verified card remembers what it pins.
        let keys = RecipientKeys::default();
        let sent = prefs(&keys, &card, &[served(KEY_B)], true).expect("sent");
        assert_eq!(
            sent.pub_key
                .map(|key| key.fingerprint().to_ascii_uppercase()),
            Some(fingerprint(KEY_B))
        );
        let noted = keys.take_noted();
        assert_eq!(
            noted,
            [RecipientPins::new(
                "bob@example.org",
                [fingerprint(KEY_B)],
                true
            )]
        );

        // The card is gone and Proton serves another key: a key change.
        let keys = RecipientKeys::new(Vec::new(), noted.clone());
        for internal in [true, false] {
            let error = prefs(
                &keys,
                &ContactSettings::default(),
                &[served(KEY_A)],
                internal,
            )
            .expect_err("stops");
            let change = error
                .chain()
                .find_map(|cause| cause.downcast_ref::<PinnedKeyChanged>())
                .unwrap_or_else(|| panic!("not a key change: {error:#}"));
            assert_eq!(change.pinned_fingerprints, [fingerprint(KEY_B)]);
            assert_eq!(change.new_fingerprint(), Some(fingerprint(KEY_A).as_str()));
        }
        assert!(keys.take_noted().is_empty(), "nothing new was seen");

        // An external recipient with no key at all is not sent in clear.
        let error = prefs(&keys, &ContactSettings::default(), &[], false).expect_err("stops");
        assert!(
            error
                .chain()
                .any(|cause| cause.downcast_ref::<EncryptionKeyMissing>().is_some()),
            "{error:#}"
        );

        // The user trusts the new key: it goes.
        let keys = RecipientKeys::new(
            vec![KeyTrust {
                recipient: "bob@example.org".to_owned(),
                fingerprint: fingerprint(KEY_A),
            }],
            noted,
        );
        let sent =
            prefs(&keys, &ContactSettings::default(), &[served(KEY_A)], true).expect("trusted");
        assert!(sent.encrypt);
        assert_eq!(
            sent.pub_key
                .map(|key| key.fingerprint().to_ascii_uppercase()),
            Some(fingerprint(KEY_A))
        );
    }

    #[test]
    fn a_send_that_stops_still_remembers_the_verified_card() {
        let card = ContactSettings {
            keys: vec![RecipientKey::from_armored(KEY_B).expect("key")],
            ..ContactSettings::default()
        };
        let keys = RecipientKeys::default();
        assert!(
            recipient_prefs(
                "bob@example.org",
                &keys,
                &card,
                &MailSettings::default(),
                &[served(KEY_A)],
                TEXT_PLAIN,
                true,
            )
            .is_err()
        );
        assert_eq!(
            keys.take_noted(),
            [RecipientPins::new(
                "bob@example.org",
                [fingerprint(KEY_B)],
                false
            )]
        );
        // A card with nothing in it, or no card, is not remembered.
        for contact in [
            ContactSettings::default(),
            ContactSettings {
                sign: Some(true),
                card_unverified: true,
                ..ContactSettings::default()
            },
        ] {
            let _ = recipient_prefs(
                "bob@example.org",
                &keys,
                &contact,
                &MailSettings::default(),
                &[served(KEY_A)],
                TEXT_PLAIN,
                true,
            );
            assert!(keys.take_noted().is_empty());
        }
    }
}
