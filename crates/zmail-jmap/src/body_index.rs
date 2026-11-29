//! Fetching bodies for background indexing (#156, #170).
//!
//! A JMAP sync delivers every email with its body, so an account is
//! missing only the bodies its disk budget evicted or the server left out.
//! `zmail-sync`'s indexer fetches those here, the way the IMAP adapter's
//! `BodyIndexSession` does: one connection for a pass, sizes first so
//! emails over the cap never download in the background, then the bodies,
//! read into the stored fields exactly as a sync reads them.

use anyhow::{Context, Result, bail};
use jmap_wire::{
    Get,
    mail::{Email, EmailProperty},
};
use zmail_core::{BlobStore, HydratedBody, ProtocolKind, SyncTarget};

use crate::{
    Connection, batches::GetBatches, connect_client, download_attachments, email_headers,
    emails_get, extract_renderable_bodies, raw_html_body,
};

/// Bodies fetched for background indexing.
#[derive(Debug, Default)]
pub struct IndexedBodies {
    /// Bodies by email id, in the order the server listed them. An email
    /// with no text part has neither text nor HTML.
    pub bodies: Vec<(String, HydratedBody)>,
    /// Emails skipped because they are larger than the size cap; they stay
    /// without a body until opened and are found by server search.
    pub oversized: Vec<String>,
}

/// One JMAP connection reused across the batches of a background indexing
/// pass, so a pass discovers the session once.
pub struct BodyIndexSession {
    client: Connection,
    blobs: BlobStore,
}

impl std::fmt::Debug for BodyIndexSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BodyIndexSession")
            .finish_non_exhaustive()
    }
}

impl BodyIndexSession {
    /// Connects and signs in for background body indexing.
    pub async fn connect(target: &SyncTarget, secret: &str) -> Result<Self> {
        if target.protocol != ProtocolKind::Jmap {
            bail!("JMAP adapter received a non-JMAP sync target");
        }
        let client =
            connect_client(&target.endpoint, &target.username, secret, target.auth).await?;
        Ok(Self {
            client,
            blobs: target.blobs.clone(),
        })
    }

    /// Fetches the bodies of the emails `ids`, skipping emails whose
    /// `size` exceeds `max_message_bytes`.
    ///
    /// Sizes are fetched first (`Email/get` of `id` and `size`), so large
    /// emails never download; an email whose server gives no size is
    /// fetched. The bodies come with the properties a sync asks for and
    /// their attachments download as a sync's do. Reading an email changes
    /// nothing on the server. Emails the server does not have appear in
    /// neither list.
    pub async fn fetch(&mut self, ids: &[String], max_message_bytes: u32) -> Result<IndexedBodies> {
        let mut result = IndexedBodies::default();
        if ids.is_empty() {
            return Ok(result);
        }
        let client = &self.client;
        let account_id = client.account_id();

        let mut within = Vec::new();
        let mut batches = GetBatches::new(client, "email's size");
        let mut pending = ids;
        while !pending.is_empty() {
            let response = batches
                .next(&mut pending, |batch| {
                    client.call(
                        Get::<Email>::new(account_id)
                            .ids(batch)
                            .properties([EmailProperty::Id, EmailProperty::Size]),
                    )
                })
                .await
                .context("failed to fetch JMAP email sizes for indexing")?;
            for email in response.list {
                let Some(id) = email.id else { continue };
                if !ids.contains(&id) || within.contains(&id) || result.oversized.contains(&id) {
                    continue;
                }
                match email.size {
                    Some(size) if size > u64::from(max_message_bytes) => result.oversized.push(id),
                    _ => within.push(id),
                }
            }
        }

        let mut batches = GetBatches::new(client, "email with its body");
        let mut pending = within.as_slice();
        while !pending.is_empty() {
            let response = batches
                .next(&mut pending, |batch| {
                    client.call(emails_get(account_id, batch))
                })
                .await
                .context("failed to fetch JMAP email bodies for indexing")?;
            for email in response.list {
                let Some(id) = email.id.clone() else { continue };
                if !within.contains(&id) {
                    continue;
                }
                let (body_text, sanitized_html, has_remote_content, preview) =
                    extract_renderable_bodies(&email);
                let attachments = download_attachments(client, &email, &id, &self.blobs).await;
                let body = HydratedBody {
                    body_text,
                    sanitized_html,
                    raw_html: raw_html_body(&email),
                    has_remote_content,
                    body_preview: preview
                        .or_else(|| email.preview.clone())
                        .unwrap_or_else(|| "No preview available.".to_owned()),
                    attachments,
                    headers: email_headers(&email),
                };
                result.bodies.push((id, body));
            }
        }
        Ok(result)
    }
}
