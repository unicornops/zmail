// The metadata pass is ported from proton-bridge
// `internal/services/syncservice/stage_metadata.go` (`metadataIterator`,
// `MetadataPageSize`) at v3.27.2 (3e9f85aa3c676a573b64b1d90829970ded26dbfa,
// https://github.com/ProtonMail/proton-bridge).
// Copyright (c) 2026 Proton AG. Proton Mail Bridge is free software under the
// GNU General Public License, version 3 or (at your option) any later
// version; this file is part of Zmail and is used under GPL-3.0-only.
// Modified by UnicornOps on 2026-10-21: rewritten in Rust as one sequential
// pass that builds Zmail mailbox snapshots instead of Bridge's download
// pipeline; the snapshot building is Zmail's own. Modified on 2026-10-23:
// the pass stops after a number of pages and resumes later from its cursor,
// so a first sync shows the newest mail and the rest arrives in chunks.
// Modified on 2026-11-27 (#462): listing a label's mail stops at
// `MAX_LABEL_MESSAGES` instead of following the server without end.
// Modified on 2026-11-30 (#641): a label over that limit is a typed error,
// `LabelTooLarge`, so the events can carry on without its mail.

//! Read sync: labels to mailboxes and message metadata into the store.
//!
//! The metadata pass follows Bridge's sync service
//! (`internal/services/syncservice/stage_metadata.go`): newest first, 128
//! messages a page, each page continuing from the last message ID of the
//! one before. Only metadata is fetched; bodies stay encrypted on the
//! server until a message is opened (hydration).
//!
//! Unlike Bridge, Zmail does not list the whole mailbox before showing it.
//! A first sync lists the newest [`FIRST_SYNC_PAGES`] pages and writes
//! them; each later sync lists up to [`BACKFILL_PAGES_PER_RUN`] older pages
//! from the stored cursor and adds them to the mirror, until a page comes
//! back empty.

use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
};

use anyhow::Result;
use zmail_core::{MailboxSnapshot, MessageHeaders, MessageSnapshot, ThreadSnapshot};
use zmail_proton_api::{Client, EmailAddress, Label, LabelType, MessageFilter, MessageMetadata};

use crate::mailbox::{DELIMITER, ProtonMailbox, mailboxes_for};

/// Bridge's `MetadataPageSize`.
pub(crate) const METADATA_PAGE_SIZE: usize = 128;

/// Pages a first sync lists before the account is shown: the newest 512
/// messages.
pub(crate) const FIRST_SYNC_PAGES: usize = 4;

/// Older pages each later sync lists while the history is still arriving:
/// 1,024 messages a run, with event polling, write-back and sending in
/// between runs.
pub(crate) const BACKFILL_PAGES_PER_RUN: usize = 8;

/// The most messages listing a label's mail reads (5 million, as
/// [`zmail_proton_api::MAX_PAGED_ITEMS`]), rather than keep the listing
/// going for as long as the server answers. A label with more is
/// [`LabelTooLarge`]: its mailbox is added without the mail already in it.
pub(crate) const MAX_LABEL_MESSAGES: usize = zmail_proton_api::MAX_PAGED_ITEMS;

/// A label holds more messages than Zmail lists ([`MAX_LABEL_MESSAGES`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LabelTooLarge {
    /// The most messages Zmail lists for a label.
    pub(crate) limit: usize,
}

impl std::fmt::Display for LabelTooLarge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the Proton label holds more than {} messages, more than Zmail lists",
            self.limit
        )
    }
}

impl std::error::Error for LabelTooLarge {}

/// Every label type Bridge mirrors.
pub(crate) const LABEL_TYPES: [LabelType; 3] =
    [LabelType::System, LabelType::Folder, LabelType::Label];

/// How much of the message listing one sync does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncPaging {
    /// Messages a page (Bridge's `MetadataPageSize`).
    pub page_size: usize,
    /// Pages a first sync lists before it writes the mirror.
    pub first_sync_pages: usize,
    /// Older pages each later sync lists until the history is complete.
    pub backfill_pages_per_run: usize,
}

impl Default for SyncPaging {
    fn default() -> Self {
        Self {
            page_size: METADATA_PAGE_SIZE,
            first_sync_pages: FIRST_SYNC_PAGES,
            backfill_pages_per_run: BACKFILL_PAGES_PER_RUN,
        }
    }
}

/// One stretch of the message listing.
#[derive(Debug, Default)]
pub(crate) struct MetadataPages {
    /// The messages listed, newest first.
    pub(crate) messages: Vec<MessageMetadata>,
    /// The oldest message listed, to carry on from, when the listing
    /// stopped at its page limit; `None` when it reached the oldest
    /// message.
    pub(crate) next_end_id: Option<String>,
}

/// Lists up to `pages` pages of metadata, newest first, from the message
/// `end_id` (or the newest message when it is empty), the way Bridge's
/// `metadataIterator` does: each page ends at the last ID of the page
/// before, which the server returns again first and is dropped. The
/// listing is complete when a page comes back with nothing new. `listed`
/// is called after each page with the number listed so far.
pub(crate) async fn fetch_metadata_pages(
    client: &Client,
    end_id: &str,
    pages: usize,
    page_size: usize,
    listed: &(dyn Fn(usize) + Send + Sync),
) -> Result<MetadataPages> {
    list_pages(
        |filter| async move {
            client
                .get_message_metadata_page(0, page_size, &filter)
                .await
                .map_err(anyhow::Error::from)
        },
        end_id,
        pages,
        listed,
    )
    .await
}

/// Lists the metadata of every message with the label, newest first: the
/// mail of a mailbox a label change adds. A label of more than
/// `max_messages` ([`MAX_LABEL_MESSAGES`]) messages is [`LabelTooLarge`].
pub(crate) async fn fetch_label_messages(
    client: &Client,
    label_id: &str,
    page_size: usize,
    max_messages: usize,
) -> Result<Vec<MessageMetadata>> {
    list_label(
        |mut filter| async move {
            filter.label_id = label_id.to_owned();
            client
                .get_message_metadata_page(0, page_size, &filter)
                .await
                .map_err(anyhow::Error::from)
        },
        page_size,
        max_messages,
    )
    .await
}

/// The listing of [`fetch_label_messages`], over any page source, stopped
/// after enough pages for `max_messages`.
async fn list_label<F, Fut>(
    fetch: F,
    page_size: usize,
    max_messages: usize,
) -> Result<Vec<MessageMetadata>>
where
    F: FnMut(MessageFilter) -> Fut,
    Fut: Future<Output = Result<Vec<MessageMetadata>>>,
{
    // Each page after the first repeats the cursor message, and only an
    // empty page ends the listing: enough pages for `max_messages`, and one.
    let pages = max_messages.div_ceil(page_size.saturating_sub(1).max(1)) + 1;
    let listed = list_pages(fetch, "", pages, &|_| {}).await?;
    if listed.next_end_id.is_some() || listed.messages.len() > max_messages {
        return Err(LabelTooLarge {
            limit: max_messages,
        }
        .into());
    }
    Ok(listed.messages)
}

/// The cursor walk of [`fetch_metadata_pages`], over any page source.
async fn list_pages<F, Fut>(
    mut fetch: F,
    end_id: &str,
    pages: usize,
    listed: &(dyn Fn(usize) + Send + Sync),
) -> Result<MetadataPages>
where
    F: FnMut(MessageFilter) -> Fut,
    Fut: Future<Output = Result<Vec<MessageMetadata>>>,
{
    let mut all = Vec::new();
    let mut last_id = end_id.to_owned();
    for _ in 0..pages.max(1) {
        let mut page = fetch(MessageFilter {
            end_id: last_id.clone(),
            desc: true,
            ..MessageFilter::default()
        })
        .await?;
        // The cursor message comes back first when it still exists.
        if !last_id.is_empty() && page.first().is_some_and(|meta| meta.id == last_id) {
            page.remove(0);
        }
        let Some(last) = page.last() else {
            return Ok(MetadataPages {
                messages: all,
                next_end_id: None,
            });
        };
        last_id = last.id.clone();
        all.extend(page);
        listed(all.len());
    }
    Ok(MetadataPages {
        messages: all,
        next_end_id: Some(last_id),
    })
}

/// A message and where it goes: its labels and conversation.
#[derive(Debug, Clone)]
pub(crate) struct PlacedMessage {
    pub(crate) snapshot: MessageSnapshot,
    pub(crate) label_ids: Vec<String>,
    pub(crate) thread_id: String,
    pub(crate) has_attachments: bool,
}

impl PlacedMessage {
    /// Places a message from its metadata.
    pub(crate) fn from_metadata(meta: &MessageMetadata, identity_email: &str) -> Self {
        Self {
            snapshot: message_snapshot(meta, identity_email),
            label_ids: meta.label_ids.clone(),
            thread_id: if meta.conversation_id.is_empty() {
                meta.id.clone()
            } else {
                meta.conversation_id.clone()
            },
            has_attachments: meta.num_attachments > 0,
        }
    }
}

/// Builds the mailbox snapshots from the labels and message metadata.
///
/// A message appears in every mailbox of its labels (Proton labels, like
/// JMAP mailboxes, can overlap); Starred sets the flagged state instead.
/// Messages group into threads by Proton conversation, or stand alone when
/// the API gives none.
pub(crate) fn build_mailboxes(
    labels: &[Label],
    metadata: &[MessageMetadata],
    identity_for_address: &HashMap<String, String>,
    fallback_identity: &str,
) -> Vec<MailboxSnapshot> {
    place_messages(
        labels,
        metadata.iter().map(|meta| {
            let identity = identity_for_address
                .get(&meta.address_id)
                .map(String::as_str)
                .unwrap_or(fallback_identity);
            PlacedMessage::from_metadata(meta, identity)
        }),
    )
}

/// Builds the mailbox snapshots from placed messages.
pub(crate) fn place_messages(
    labels: &[Label],
    messages: impl IntoIterator<Item = PlacedMessage>,
) -> Vec<MailboxSnapshot> {
    let (mailboxes, index) = mailboxes_for(labels);
    let mut threads: Vec<BTreeMap<String, ThreadAccumulator>> =
        vec![BTreeMap::new(); mailboxes.len()];
    for placed in messages {
        for label_id in &placed.label_ids {
            if let Some(&position) = index.get(label_id) {
                threads[position]
                    .entry(placed.thread_id.clone())
                    .or_insert_with(|| ThreadAccumulator::new(&placed.thread_id))
                    .push(placed.snapshot.clone(), placed.has_attachments);
            }
        }
    }
    mailboxes
        .into_iter()
        .zip(threads)
        .map(|(mailbox, threads)| mailbox_snapshot(mailbox, threads))
        .collect()
}

fn mailbox_snapshot(
    mailbox: ProtonMailbox,
    threads: BTreeMap<String, ThreadAccumulator>,
) -> MailboxSnapshot {
    let mut threads: Vec<ThreadSnapshot> = threads
        .into_values()
        .map(ThreadAccumulator::into_snapshot)
        .collect();
    threads.sort_by(|left, right| right.latest_message_at.cmp(&left.latest_message_at));
    MailboxSnapshot {
        name: mailbox.name,
        role: mailbox.role.map(str::to_owned),
        delimiter: Some(DELIMITER.to_owned()),
        parent: mailbox.parent,
        threads,
    }
}

/// The reply headers the metadata gives: the Message-ID (Bridge's, an
/// internal one when the message has no external ID), the Cc recipients
/// and the address the message belongs to. In-Reply-To and References
/// are only in the message itself, so they come with hydration and the
/// headers are not `captured` yet.
fn metadata_headers(meta: &MessageMetadata, identity_email: &str) -> MessageHeaders {
    MessageHeaders {
        captured: false,
        message_id: Some(if meta.external_id.trim().is_empty() {
            format!("{}@{}", meta.id, crate::message::INTERNAL_ID_DOMAIN)
        } else {
            meta.external_id
                .trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_owned()
        }),
        in_reply_to: Vec::new(),
        references: Vec::new(),
        cc: format_addresses(&meta.cc_list),
        delivered_to: vec![identity_email.to_owned()],
        // Proton mail has no result from a server the user's account
        // names (see `hydrate::settle_headers`).
        authentication_results: None,
        // The metadata has no header; the full message's fills them in.
        list_unsubscribe: None,
        list_unsubscribe_post: None,
    }
}

/// A headers-only message snapshot: the body is filled in by hydration.
fn message_snapshot(meta: &MessageMetadata, identity_email: &str) -> MessageSnapshot {
    let subject = if meta.subject.trim().is_empty() {
        "(no subject)".to_owned()
    } else {
        meta.subject.clone()
    };
    let recipients = format_addresses(&meta.to_list);
    MessageSnapshot {
        remote_id: meta.id.clone(),
        identity_email: identity_email.to_owned(),
        sender: meta
            .sender
            .as_ref()
            .map(format_address)
            .filter(|sender| !sender.is_empty())
            .unwrap_or_else(|| "Unknown sender".to_owned()),
        reply_to: meta.reply_tos.first().map(format_address),
        recipients: if recipients.is_empty() {
            identity_email.to_owned()
        } else {
            recipients
        },
        subject,
        body_preview: String::new(),
        body_text: None,
        sanitized_html: None,
        raw_html: None,
        has_remote_content: false,
        is_read: meta.seen(),
        is_flagged: meta.starred(),
        received_at: timestamp(meta.time),
        attachments: Vec::new(),
        headers: metadata_headers(meta, identity_email),
    }
}

fn format_address(address: &EmailAddress) -> String {
    if address.name.trim().is_empty() {
        address.address.clone()
    } else {
        format!("{} <{}>", address.name, address.address)
    }
}

fn format_addresses(addresses: &[EmailAddress]) -> String {
    addresses
        .iter()
        .map(format_address)
        .filter(|value| !value.trim().is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

fn timestamp(seconds: i64) -> String {
    zmail_core::time::Stamp::from_seconds(seconds)
        .map(zmail_core::time::Stamp::format_rfc3339_utc)
        .unwrap_or_else(|| "1970-01-01T00:00:00+00:00".to_owned())
}

/// Collects one conversation's messages within a mailbox.
#[derive(Debug, Clone)]
struct ThreadAccumulator {
    remote_thread_id: String,
    subject: String,
    participants: Vec<String>,
    is_flagged: bool,
    has_attachments: bool,
    unread_count: usize,
    latest_message_at: String,
    messages: Vec<MessageSnapshot>,
}

impl ThreadAccumulator {
    fn new(remote_thread_id: &str) -> Self {
        Self {
            remote_thread_id: remote_thread_id.to_owned(),
            subject: String::new(),
            participants: Vec::new(),
            is_flagged: false,
            has_attachments: false,
            unread_count: 0,
            latest_message_at: String::new(),
            messages: Vec::new(),
        }
    }

    fn push(&mut self, message: MessageSnapshot, has_attachments: bool) {
        if message.received_at >= self.latest_message_at {
            self.latest_message_at = message.received_at.clone();
            self.subject = message.subject.clone();
        }
        if !self.participants.contains(&message.sender) {
            self.participants.push(message.sender.clone());
        }
        self.is_flagged |= message.is_flagged;
        self.has_attachments |= has_attachments;
        self.unread_count += usize::from(!message.is_read);
        self.messages.push(message);
    }

    fn into_snapshot(mut self) -> ThreadSnapshot {
        self.messages
            .sort_by(|left, right| left.received_at.cmp(&right.received_at));
        ThreadSnapshot {
            remote_thread_id: self.remote_thread_id,
            subject: self.subject,
            participants: self.participants.join(", "),
            preview: String::new(),
            is_flagged: self.is_flagged,
            has_attachments: self.has_attachments,
            unread_count: self.unread_count,
            latest_message_at: self.latest_message_at,
            messages: self.messages,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mailbox::tests::label;

    // Characterisation (issue #489): `received_at` as it was written before
    // the workspace moved off chrono.
    #[test]
    fn message_times_are_written_as_before() {
        let cases: &[(i64, &str)] = &[
            (0, "1970-01-01T00:00:00+00:00"),
            (1, "1970-01-01T00:00:01+00:00"),
            (-1, "1969-12-31T23:59:59+00:00"),
            (59, "1970-01-01T00:00:59+00:00"),
            (951_782_400, "2000-02-29T00:00:00+00:00"),
            (1_792_490_400, "2026-10-20T10:00:00+00:00"),
            (253_402_207_199, "9999-12-30T21:59:59+00:00"),
            (-62_167_219_200, "0000-01-01T00:00:00+00:00"),
            (i64::MAX, "1970-01-01T00:00:00+00:00"),
            (i64::MIN, "1970-01-01T00:00:00+00:00"),
            (253_402_207_200, "9999-12-30T22:00:00+00:00"),
            (253_402_300_800, "+10000-01-01T00:00:00+00:00"),
            (-62_167_219_201, "-0001-12-31T23:59:59+00:00"),
            (8_210_266_876_799, "+262142-12-31T23:59:59+00:00"),
            (8_210_266_876_800, "1970-01-01T00:00:00+00:00"),
        ];
        for (seconds, expected) in cases {
            assert_eq!(timestamp(*seconds), *expected, "{seconds}");
        }
    }

    fn meta(
        id: &str,
        conversation: &str,
        labels: &[&str],
        time: i64,
        unread: bool,
    ) -> MessageMetadata {
        serde_json::from_value(serde_json::json!({
            "ID": id,
            "AddressID": "addr-1",
            "ConversationID": conversation,
            "LabelIDs": labels,
            "Subject": format!("Subject {id}"),
            "Sender": {"Name": "Alice", "Address": "alice@example.com"},
            "ToList": [{"Name": "", "Address": "zmail@proton.local"}],
            "Flags": 1,
            "Time": time,
            "Unread": i64::from(unread),
            "NumAttachments": 0,
        }))
        .expect("metadata")
    }

    /// A listing that pages like Proton's: newest first, `EndID`
    /// inclusive, `page_size` at a time.
    fn listing(
        messages: &[MessageMetadata],
        page_size: usize,
        requests: &std::sync::Mutex<usize>,
        filter: MessageFilter,
    ) -> Result<Vec<MessageMetadata>> {
        *requests.lock().expect("requests") += 1;
        assert!(filter.desc);
        let start = if filter.end_id.is_empty() {
            0
        } else {
            messages
                .iter()
                .position(|meta| meta.id == filter.end_id)
                .expect("the cursor message exists")
        };
        Ok(messages
            .iter()
            .skip(start)
            .take(page_size)
            .cloned()
            .collect())
    }

    fn ids(messages: &[MessageMetadata]) -> Vec<String> {
        messages.iter().map(|meta| meta.id.clone()).collect()
    }

    fn newest_first(count: usize) -> Vec<MessageMetadata> {
        (0..count)
            .map(|index| {
                let id = format!("m{:03}", count - index);
                meta(&id, "", &["5"], 1_700_000_000 - index as i64, false)
            })
            .collect()
    }

    #[tokio::test]
    async fn pages_resume_from_the_cursor_without_duplicates() {
        let messages = newest_first(10);
        let requests = std::sync::Mutex::new(0);
        let fetch = |filter| std::future::ready(listing(&messages, 4, &requests, filter));
        let counts = std::sync::Mutex::new(Vec::new());
        let listed = |count| counts.lock().expect("counts").push(count);

        // The first stretch stops at its page limit with a cursor.
        let first = list_pages(fetch, "", 2, &listed).await.expect("first");
        assert_eq!(ids(&first.messages), ids(&messages[..7]));
        assert_eq!(first.next_end_id.as_deref(), Some("m004"));
        assert_eq!(*counts.lock().expect("counts"), [4, 7]);

        // The next carries on after the cursor and finds the end.
        let end_id = first.next_end_id.expect("cursor");
        let rest = list_pages(fetch, &end_id, 8, &|_| {}).await.expect("rest");
        assert_eq!(ids(&rest.messages), ids(&messages[7..]));
        assert_eq!(rest.next_end_id, None, "an empty page ends the listing");
        // Two pages, then one more that held only the cursor message.
        assert_eq!(*requests.lock().expect("requests"), 2 + 2);
    }

    #[tokio::test]
    async fn a_short_history_completes_in_the_first_stretch() {
        let messages = newest_first(5);
        let requests = std::sync::Mutex::new(0);
        let fetch = |filter| std::future::ready(listing(&messages, 4, &requests, filter));
        let all = list_pages(fetch, "", 4, &|_| {}).await.expect("listing");
        assert_eq!(ids(&all.messages), ids(&messages));
        assert_eq!(all.next_end_id, None);

        let empty: Vec<MessageMetadata> = Vec::new();
        let fetch = |filter| std::future::ready(listing(&empty, 4, &requests, filter));
        let none = list_pages(fetch, "", 4, &|_| {}).await.expect("listing");
        assert!(none.messages.is_empty() && none.next_end_id.is_none());
    }

    #[tokio::test]
    async fn a_stretch_ending_exactly_at_the_oldest_message_finishes_next_time() {
        // 4 + 3 messages fill exactly two pages; only the next request
        // can tell that nothing older exists.
        let messages = newest_first(7);
        let requests = std::sync::Mutex::new(0);
        let fetch = |filter| std::future::ready(listing(&messages, 4, &requests, filter));
        let first = list_pages(fetch, "", 2, &|_| {}).await.expect("first");
        assert_eq!(first.messages.len(), 7);
        let end_id = first.next_end_id.expect("cursor");
        let rest = list_pages(fetch, &end_id, 8, &|_| {}).await.expect("rest");
        assert!(rest.messages.is_empty() && rest.next_end_id.is_none());
    }

    #[tokio::test]
    async fn a_label_listing_stops_at_its_limit() {
        let messages = newest_first(12);
        let requests = std::sync::Mutex::new(0);
        let fetch = |filter| std::future::ready(listing(&messages, 4, &requests, filter));
        let all = list_label(fetch, 4, 12).await.expect("12 fit");
        assert_eq!(ids(&all), ids(&messages));

        let error = list_label(fetch, 4, 11)
            .await
            .expect_err("12 do not fit 11");
        assert!(error.to_string().contains("more than 11"), "{error:#}");
        assert_eq!(
            error.downcast_ref::<LabelTooLarge>(),
            Some(&LabelTooLarge { limit: 11 }),
            "the events tell it from a failed request (#641)"
        );

        // A server whose pages never run out: new IDs on every page.
        let pages = std::sync::Mutex::new(0usize);
        let endless = |_filter: MessageFilter| {
            let mut page = pages.lock().expect("pages");
            *page += 1;
            let start = *page * 4;
            std::future::ready(Ok((start..start + 4)
                .map(|index| meta(&format!("x{index}"), "", &["l"], 0, false))
                .collect()))
        };
        let error = list_label(endless, 4, 100).await.expect_err("endless");
        assert!(error.to_string().contains("more than 100"), "{error:#}");
        assert_eq!(
            *pages.lock().expect("pages"),
            35,
            "enough pages for 100 at 3 new a page, and one"
        );
    }

    #[test]
    fn metadata_gives_the_message_id_cc_and_address_but_not_the_references() {
        let mut external = meta("m1", "c1", &["0"], 1_700_000_100, false);
        external.external_id = "<ext-1@example.com>".to_owned();
        external.cc_list = vec![EmailAddress {
            name: "Ada".to_owned(),
            address: "ada@example.com".to_owned(),
        }];
        let headers = message_snapshot(&external, "zmail.alias@proton.local").headers;
        assert!(
            !headers.captured,
            "In-Reply-To and References come with hydration"
        );
        assert_eq!(headers.message_id.as_deref(), Some("ext-1@example.com"));
        assert_eq!(headers.cc, "Ada <ada@example.com>");
        assert_eq!(headers.delivered_to, ["zmail.alias@proton.local"]);

        // Between Proton users there is no external ID: Bridge's internal one.
        let internal = meta("m2", "c1", &["0"], 1_700_000_000, false);
        assert_eq!(
            message_snapshot(&internal, "zmail@proton.local")
                .headers
                .message_id
                .as_deref(),
            Some("m2@protonmail.internalid")
        );
    }

    #[test]
    fn places_messages_in_every_labelled_mailbox() {
        let labels = [
            label("0", "Inbox", "Inbox", 4),
            label("5", "All Mail", "All Mail", 4),
            label("10", "Starred", "Starred", 4),
            label("l", "Family", "Family", 1),
            label("f", "Work", "Work", 3),
        ];
        let metadata = [
            meta("m1", "c1", &["0", "5", "l", "10"], 1_700_000_100, true),
            meta("m2", "c1", &["0", "5"], 1_700_000_000, false),
            meta("m3", "", &["f", "5"], 1_700_000_200, false),
        ];
        let identities = HashMap::from([("addr-1".to_owned(), "zmail@proton.local".to_owned())]);
        let mailboxes = build_mailboxes(&labels, &metadata, &identities, "fallback@proton.local");

        let by_name: HashMap<&str, &MailboxSnapshot> =
            mailboxes.iter().map(|m| (m.name.as_str(), m)).collect();
        assert_eq!(
            mailboxes
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>(),
            ["INBOX", "All Mail", "Labels/Family", "Folders/Work"]
        );
        let inbox = by_name["INBOX"];
        assert_eq!(inbox.role.as_deref(), Some("inbox"));
        assert_eq!(inbox.threads.len(), 1, "m1 and m2 share conversation c1");
        let thread = &inbox.threads[0];
        assert_eq!(thread.remote_thread_id, "c1");
        assert_eq!(thread.messages.len(), 2);
        assert_eq!(thread.unread_count, 1);
        assert!(thread.is_flagged, "m1 is starred");
        assert_eq!(
            thread.subject, "Subject m1",
            "the latest message names the thread"
        );
        let m1 = thread
            .messages
            .iter()
            .find(|m| m.remote_id == "m1")
            .expect("m1");
        assert!(m1.is_flagged && !m1.is_read);
        assert_eq!(m1.sender, "Alice <alice@example.com>");
        assert_eq!(m1.recipients, "zmail@proton.local");
        assert_eq!(m1.identity_email, "zmail@proton.local");
        assert!(m1.body_text.is_none(), "bodies come from hydration");

        assert_eq!(by_name["All Mail"].threads.len(), 2);
        assert_eq!(by_name["Labels/Family"].threads.len(), 1);
        let work = by_name["Folders/Work"];
        assert_eq!(work.parent.as_deref(), Some("Folders"));
        assert_eq!(
            work.threads[0].remote_thread_id, "m3",
            "no conversation: one per message"
        );
        assert!(!by_name.contains_key("Starred"));
    }
}
