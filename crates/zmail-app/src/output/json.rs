//! `--json`: what the listing commands print for scripts (#468). One JSON
//! document a run: an array for a list, an object otherwise. It is on one
//! line when standard output is a pipe or a file, and indented when it is
//! a terminal, for a person reading it (#645).
//!
//! The documents are built from the structs here, not from the store's
//! types, so a field renamed in the store does not rename one here. Field
//! names are snake_case, ids are numbers, and a value that may be missing
//! is `null`, never left out.
//!
//! Strings are written as they are stored, not filtered as the text
//! output is: a script gets the subject the server sent. Every control
//! character, and every character a terminal hides text with, is written
//! as a `\u` escape, so the document is still safe to print to a terminal
//! (ADR 0007).

use std::io::{self, Write};

use serde::Serialize;
use serde_json::ser::{CompactFormatter, Formatter, PrettyFormatter};
use zmail_core::{
    AccountSummary, DraftAttachment, DraftDetail, DraftSummary, IdentitySummary, MailboxSummary,
    MessageRenderMode, OutboxJobSummary, PendingOp, ReceivedAttachment, SearchHit, ThreadMessage,
    ThreadView,
};
use zmail_security::terminal;
use zmail_sync::ServerSearchReport;

/// How a document is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layout {
    /// One line, for a pipe or a file.
    Compact,
    /// Indented by two spaces, for a person at a terminal.
    Pretty,
}

impl Layout {
    /// Pretty on a terminal, compact anywhere else.
    pub(crate) fn for_terminal(is_terminal: bool) -> Self {
        if is_terminal {
            Self::Pretty
        } else {
            Self::Compact
        }
    }
}

/// `list-accounts`: one object an account, each with its identities.
pub(crate) fn write_accounts(
    out: &mut dyn Write,
    accounts: &[(AccountSummary, Vec<IdentitySummary>)],
    layout: Layout,
) -> io::Result<()> {
    let accounts: Vec<_> = accounts
        .iter()
        .map(|(account, identities)| Account {
            id: account.id,
            display_name: &account.display_name,
            protocol: account.protocol.as_str(),
            endpoint: &account.endpoint,
            username: &account.username,
            identity_count: account.identity_count,
            identities: identities
                .iter()
                .map(|identity| Identity {
                    id: identity.id,
                    display_name: &identity.display_name,
                    email_address: &identity.email_address,
                    reply_to: non_empty(&identity.reply_to),
                    is_primary: identity.is_primary,
                })
                .collect(),
            sync: SyncStatus {
                phase: account.sync_status.phase.as_str(),
                detail: &account.sync_status.detail,
                last_attempt_at: account.sync_status.last_attempt_at.as_deref(),
                last_success_at: account.sync_status.last_success_at.as_deref(),
                last_error_at: account.sync_status.last_error_at.as_deref(),
                last_error_message: account.sync_status.last_error_message.as_deref(),
                failure_count: account.sync_status.failure_count,
            },
        })
        .collect();
    write(out, &accounts, layout)
}

/// `mailboxes ACCOUNT`.
pub(crate) fn write_mailboxes(
    out: &mut dyn Write,
    mailboxes: &[MailboxSummary],
    layout: Layout,
) -> io::Result<()> {
    let mailboxes: Vec<_> = mailboxes
        .iter()
        .map(|mailbox| Mailbox {
            id: mailbox.id,
            account_id: mailbox.account_id,
            name: &mailbox.name,
            role: mailbox.role.map(|role| role.as_str()),
            delimiter: mailbox.delimiter.as_deref(),
            parent: mailbox.parent.as_deref(),
            total_threads: mailbox.total_threads,
            unread_threads: mailbox.unread_threads,
        })
        .collect();
    write(out, &mailboxes, layout)
}

/// `search ACCOUNT QUERY...`: the hits, and whether the server was or
/// should be asked. `needs_server` is whether the local index alone may
/// miss mail for the query; `server` is the server search's report, when
/// one ran.
pub(crate) fn write_search(
    out: &mut dyn Write,
    account_id: i64,
    query: &str,
    needs_server: bool,
    server: Option<ServerSearchReport>,
    hits: &[SearchHit],
    layout: Layout,
) -> io::Result<()> {
    write(
        out,
        &Search {
            account_id,
            query,
            needs_server,
            server_search: server
                .filter(|report| report.searched)
                .map(|report| ServerSearch {
                    hits: report.hits,
                    fetched_by_sync: report.fetched_by_sync,
                    unresolved: report.unresolved,
                }),
            hits: hits
                .iter()
                .map(|hit| Hit {
                    thread_id: hit.thread_id,
                    account_id: hit.account_id,
                    mailbox_id: hit.mailbox_id,
                    mailbox_name: &hit.mailbox_name,
                    subject: &hit.subject,
                    latest_sender: &hit.latest_sender,
                    participants: &hit.participants,
                    preview: &hit.preview,
                    unread_count: hit.unread_count,
                    is_flagged: hit.is_flagged,
                    has_attachments: hit.has_attachments,
                    latest_message_at: &hit.latest_message_at,
                    from_server: hit.from_server,
                })
                .collect(),
        },
        layout,
    )
}

/// `read THREAD`: the conversation, each message with its body,
/// threading headers, links and attachments.
pub(crate) fn write_thread(
    out: &mut dyn Write,
    thread: &ThreadView,
    layout: Layout,
) -> io::Result<()> {
    write(
        out,
        &Thread {
            id: thread.id,
            mailbox_id: thread.mailbox_id,
            mailbox_name: &thread.mailbox_name,
            subject: &thread.subject,
            participants: &thread.participants,
            message_count: thread.message_count,
            unread_count: thread.unread_count,
            is_flagged: thread.is_flagged,
            has_attachments: thread.has_attachments,
            has_remote_content: thread.has_remote_content,
            messages: thread.messages.iter().map(Message::new).collect(),
        },
        layout,
    )
}

/// `attachments THREAD`: every message's attachments, in one list.
pub(crate) fn write_attachments(
    out: &mut dyn Write,
    thread: &ThreadView,
    layout: Layout,
) -> io::Result<()> {
    let attachments: Vec<_> = thread
        .messages
        .iter()
        .flat_map(|message| {
            message
                .attachments
                .iter()
                .map(|attachment| ThreadAttachment {
                    id: attachment.id,
                    message_id: message.id,
                    filename: &attachment.filename,
                    content_type: &attachment.content_type,
                    size_bytes: attachment.size_bytes,
                })
        })
        .collect();
    write(out, &attachments, layout)
}

/// `drafts [ACCOUNT]`.
pub(crate) fn write_drafts(
    out: &mut dyn Write,
    drafts: &[DraftSummary],
    layout: Layout,
) -> io::Result<()> {
    let drafts: Vec<_> = drafts
        .iter()
        .map(|draft| DraftRow {
            id: draft.id,
            account_id: draft.account_id,
            identity_id: draft.identity_id,
            identity_name: &draft.identity_name,
            state: draft.state.as_str(),
            subject: &draft.subject,
            recipient_summary: &draft.recipient_summary,
            attachment_count: draft.attachment_count,
            updated_at: &draft.updated_at,
        })
        .collect();
    write(out, &drafts, layout)
}

/// `draft DRAFT`: its headers, body, what it answers and attachments.
pub(crate) fn write_draft(
    out: &mut dyn Write,
    draft: &DraftDetail,
    layout: Layout,
) -> io::Result<()> {
    write(
        out,
        &Draft {
            id: draft.id,
            account_id: draft.account_id,
            identity_id: draft.identity_id,
            identity_name: &draft.identity_name,
            identity_email: &draft.identity_email,
            identity_reply_to: non_empty(&draft.identity_reply_to),
            state: draft.state.as_str(),
            to: &draft.to,
            cc: &draft.cc,
            bcc: &draft.bcc,
            subject: &draft.subject,
            body: &draft.body,
            updated_at: &draft.updated_at,
            queued_at: draft.queued_at.as_deref(),
            sent_at: draft.sent_at.as_deref(),
            last_error_message: draft.last_error_message.as_deref(),
            message_id: draft.message_id.as_deref(),
            reply_action: draft.threading.action.map(|action| action.as_str()),
            in_reply_to: draft.threading.in_reply_to.as_deref(),
            references: &draft.threading.references,
            attachments: draft.attachments.iter().map(Attachment::of_draft).collect(),
        },
        layout,
    )
}

/// `outbox [ACCOUNT]`.
pub(crate) fn write_outbox(
    out: &mut dyn Write,
    jobs: &[OutboxJobSummary],
    layout: Layout,
) -> io::Result<()> {
    let jobs: Vec<_> = jobs
        .iter()
        .map(|job| OutboxJob {
            id: job.id,
            draft_id: job.draft_id,
            account_id: job.account_id,
            state: job.state.as_str(),
            attempt_count: job.attempt_count,
            next_attempt_at: job.next_attempt_at.as_deref(),
            last_error_message: job.last_error_message.as_deref(),
            send_at: job.scheduled_for().and(job.send_at.as_deref()),
        })
        .collect();
    write(out, &jobs, layout)
}

/// `dead-ops [ACCOUNT]`.
pub(crate) fn write_dead_ops(
    out: &mut dyn Write,
    ops: &[PendingOp],
    layout: Layout,
) -> io::Result<()> {
    let ops: Vec<_> = ops
        .iter()
        .map(|op| DeadOp {
            id: op.id,
            account_id: op.account_id,
            kind: op.kind.as_str(),
            remote_id: &op.remote_id,
            source_mailbox: &op.source_mailbox,
            target_mailbox: op.target_mailbox.as_deref(),
            attempts: op.attempts,
            last_error: op.last_error.as_deref(),
        })
        .collect();
    write(out, &ops, layout)
}

/// A failed command: `{"error": "…"}`, the error's chain on one line.
pub(crate) fn write_error(
    out: &mut dyn Write,
    error: &anyhow::Error,
    layout: Layout,
) -> io::Result<()> {
    write(
        out,
        &Error {
            error: &format!("{error:#}"),
        },
        layout,
    )
}

/// `None` for an empty string: a value that is not there.
fn non_empty(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}

/// Writes `value` as JSON laid out as `layout` says, and a newline.
fn write(out: &mut dyn Write, value: &impl Serialize, layout: Layout) -> io::Result<()> {
    match layout {
        Layout::Compact => {
            let formatter = TerminalSafe(CompactFormatter);
            value.serialize(&mut serde_json::Serializer::with_formatter(
                &mut *out, formatter,
            ))?;
        }
        Layout::Pretty => {
            let formatter = TerminalSafe(PrettyFormatter::new());
            value.serialize(&mut serde_json::Serializer::with_formatter(
                &mut *out, formatter,
            ))?;
        }
    }
    writeln!(out)
}

/// JSON, laid out by the formatter it wraps, that writes every character
/// [`terminal::is_unsafe`] names as a `\u` escape. `serde_json` escapes C0
/// controls itself; this adds DEL, the C1 controls (an 8-bit CSI is one)
/// and the invisible format characters, such as a right-to-left override.
struct TerminalSafe<F>(F);

impl<F: Formatter> Formatter for TerminalSafe<F> {
    // The layout: what `PrettyFormatter` writes differently from
    // `CompactFormatter`, passed on.
    fn begin_array<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + Write,
    {
        self.0.begin_array(writer)
    }

    fn end_array<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + Write,
    {
        self.0.end_array(writer)
    }

    fn begin_array_value<W>(&mut self, writer: &mut W, first: bool) -> io::Result<()>
    where
        W: ?Sized + Write,
    {
        self.0.begin_array_value(writer, first)
    }

    fn end_array_value<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + Write,
    {
        self.0.end_array_value(writer)
    }

    fn begin_object<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + Write,
    {
        self.0.begin_object(writer)
    }

    fn end_object<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + Write,
    {
        self.0.end_object(writer)
    }

    fn begin_object_key<W>(&mut self, writer: &mut W, first: bool) -> io::Result<()>
    where
        W: ?Sized + Write,
    {
        self.0.begin_object_key(writer, first)
    }

    fn begin_object_value<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + Write,
    {
        self.0.begin_object_value(writer)
    }

    fn end_object_value<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + Write,
    {
        self.0.end_object_value(writer)
    }

    // The escapes.
    fn write_string_fragment<W>(&mut self, writer: &mut W, fragment: &str) -> io::Result<()>
    where
        W: ?Sized + Write,
    {
        let mut start = 0;
        for (index, ch) in fragment.char_indices() {
            if !terminal::is_unsafe(ch) {
                continue;
            }
            writer.write_all(&fragment.as_bytes()[start..index])?;
            let mut units = [0; 2];
            for unit in ch.encode_utf16(&mut units) {
                write!(writer, "\\u{unit:04x}")?;
            }
            start = index + ch.len_utf8();
        }
        writer.write_all(&fragment.as_bytes()[start..])
    }
}

#[derive(Serialize)]
struct Account<'a> {
    id: i64,
    display_name: &'a str,
    /// `imap`, `jmap` or `proton`.
    protocol: &'static str,
    endpoint: &'a str,
    username: &'a str,
    identity_count: usize,
    /// The ids `compose ACCOUNT IDENTITY` takes, the primary one marked.
    identities: Vec<Identity<'a>>,
    sync: SyncStatus<'a>,
}

#[derive(Serialize)]
struct Identity<'a> {
    id: i64,
    display_name: &'a str,
    email_address: &'a str,
    /// The `Reply-To` mail from it carries, or `null`.
    reply_to: Option<&'a str>,
    is_primary: bool,
}

#[derive(Serialize)]
struct SyncStatus<'a> {
    /// `idle`, `connecting`, `discovering`, `syncing`, `backoff` or
    /// `failed`.
    phase: &'static str,
    detail: &'a str,
    last_attempt_at: Option<&'a str>,
    last_success_at: Option<&'a str>,
    last_error_at: Option<&'a str>,
    last_error_message: Option<&'a str>,
    failure_count: usize,
}

#[derive(Serialize)]
struct Mailbox<'a> {
    id: i64,
    account_id: i64,
    /// The full path, as `move` takes it.
    name: &'a str,
    /// `inbox`, `drafts`, `sent`, `archive`, `junk`, `trash` or `null`.
    role: Option<&'static str>,
    /// The hierarchy delimiter, or `null` for a flat namespace.
    delimiter: Option<&'a str>,
    /// The parent's full path, or `null` at the top.
    parent: Option<&'a str>,
    total_threads: usize,
    unread_threads: usize,
}

#[derive(Serialize)]
struct Search<'a> {
    account_id: i64,
    query: &'a str,
    needs_server: bool,
    server_search: Option<ServerSearch>,
    hits: Vec<Hit<'a>>,
}

#[derive(Serialize)]
struct ServerSearch {
    hits: usize,
    fetched_by_sync: usize,
    unresolved: usize,
}

#[derive(Serialize)]
struct Hit<'a> {
    thread_id: i64,
    account_id: i64,
    mailbox_id: i64,
    mailbox_name: &'a str,
    subject: &'a str,
    latest_sender: &'a str,
    participants: &'a str,
    preview: &'a str,
    unread_count: usize,
    is_flagged: bool,
    has_attachments: bool,
    latest_message_at: &'a str,
    from_server: bool,
}

#[derive(Serialize)]
struct Thread<'a> {
    id: i64,
    mailbox_id: i64,
    mailbox_name: &'a str,
    subject: &'a str,
    participants: &'a str,
    message_count: usize,
    unread_count: usize,
    is_flagged: bool,
    has_attachments: bool,
    has_remote_content: bool,
    messages: Vec<Message<'a>>,
}

#[derive(Serialize)]
struct Message<'a> {
    id: i64,
    sender: &'a str,
    reply_to: Option<&'a str>,
    recipients: &'a str,
    /// The Cc recipients, written like `recipients`; empty for none.
    cc: &'a str,
    subject: &'a str,
    received_at: &'a str,
    is_read: bool,
    is_flagged: bool,
    has_remote_content: bool,
    /// `plain_text`, `sanitized_html` or `preview_only`.
    render_mode: &'static str,
    /// The text `read` prints: the plain-text body, text made from the
    /// sanitised HTML, or the preview.
    body: &'a str,
    /// Where each run of link text in an HTML body's `body` points.
    links: Vec<Link<'a>>,
    headers: Headers<'a>,
    attachments: Vec<Attachment<'a>>,
}

/// The headers a script threads or files a message by. Not the
/// `Authentication-Results` or `List-Unsubscribe` values: only Zmail's own
/// checks read those (`zmail_security`).
#[derive(Serialize)]
struct Headers<'a> {
    /// Whether they were read from the message itself; `false` for mail
    /// stored before Zmail kept them, until it is fetched again.
    captured: bool,
    message_id: Option<&'a str>,
    in_reply_to: &'a [String],
    references: &'a [String],
    delivered_to: &'a [String],
}

#[derive(Serialize)]
struct Link<'a> {
    text: &'a str,
    target: &'a str,
}

impl<'a> Message<'a> {
    fn new(message: &'a ThreadMessage) -> Self {
        Self {
            id: message.id,
            sender: &message.sender,
            reply_to: message.reply_to.as_deref(),
            recipients: &message.recipients,
            cc: &message.headers.cc,
            subject: &message.subject,
            received_at: &message.received_at,
            is_read: message.is_read,
            is_flagged: message.is_flagged,
            has_remote_content: message.has_remote_content,
            render_mode: match message.render_mode {
                MessageRenderMode::PlainText => "plain_text",
                MessageRenderMode::SanitizedHtml => "sanitized_html",
                MessageRenderMode::PreviewOnly => "preview_only",
            },
            body: &message.rendered_body,
            links: message
                .body_links
                .iter()
                .map(|link| Link {
                    text: message
                        .rendered_body
                        .get(link.range.clone())
                        .unwrap_or_default(),
                    target: &link.target,
                })
                .collect(),
            headers: Headers {
                captured: message.headers.captured,
                message_id: message.headers.message_id.as_deref(),
                in_reply_to: &message.headers.in_reply_to,
                references: &message.headers.references,
                delivered_to: &message.headers.delivered_to,
            },
            attachments: message
                .attachments
                .iter()
                .map(Attachment::received)
                .collect(),
        }
    }
}

#[derive(Serialize)]
struct Attachment<'a> {
    id: i64,
    filename: &'a str,
    content_type: &'a str,
    size_bytes: u64,
}

impl<'a> Attachment<'a> {
    fn received(attachment: &'a ReceivedAttachment) -> Self {
        Self {
            id: attachment.id,
            filename: &attachment.filename,
            content_type: &attachment.content_type,
            size_bytes: attachment.size_bytes,
        }
    }

    fn of_draft(attachment: &'a DraftAttachment) -> Self {
        Self {
            id: attachment.id,
            filename: &attachment.filename,
            content_type: &attachment.content_type,
            size_bytes: attachment.size_bytes,
        }
    }
}

/// An attachment in `attachments THREAD`'s list, with its message.
#[derive(Serialize)]
struct ThreadAttachment<'a> {
    id: i64,
    message_id: i64,
    filename: &'a str,
    content_type: &'a str,
    size_bytes: u64,
}

#[derive(Serialize)]
struct DraftRow<'a> {
    id: i64,
    account_id: i64,
    identity_id: i64,
    identity_name: &'a str,
    /// `editing`, `queued`, `sending`, `sent` or `failed`.
    state: &'static str,
    subject: &'a str,
    recipient_summary: &'a str,
    attachment_count: usize,
    updated_at: &'a str,
}

#[derive(Serialize)]
struct Draft<'a> {
    id: i64,
    account_id: i64,
    identity_id: i64,
    identity_name: &'a str,
    identity_email: &'a str,
    /// The identity's `Reply-To`, as the draft keeps it, or `null`.
    identity_reply_to: Option<&'a str>,
    state: &'static str,
    to: &'a [String],
    cc: &'a [String],
    bcc: &'a [String],
    subject: &'a str,
    body: &'a str,
    updated_at: &'a str,
    queued_at: Option<&'a str>,
    sent_at: Option<&'a str>,
    last_error_message: Option<&'a str>,
    /// The Message-ID it is sent with, once its first send gave it one.
    message_id: Option<&'a str>,
    /// `reply`, `reply_all`, `forward`, or `null` for a new message.
    reply_action: Option<&'static str>,
    in_reply_to: Option<&'a str>,
    references: &'a [String],
    attachments: Vec<Attachment<'a>>,
}

#[derive(Serialize)]
struct OutboxJob<'a> {
    id: i64,
    draft_id: i64,
    account_id: i64,
    /// `queued`, `sending`, `retrying`, `sent` or `failed`.
    state: &'static str,
    attempt_count: usize,
    next_attempt_at: Option<&'a str>,
    last_error_message: Option<&'a str>,
    /// When Send Later scheduled it to go, while it waits for that time.
    send_at: Option<&'a str>,
}

#[derive(Serialize)]
struct DeadOp<'a> {
    id: i64,
    account_id: i64,
    /// `mark_read`, `mark_unread`, `set_flagged`, `clear_flagged`, `move`
    /// or `destroy`.
    kind: &'static str,
    remote_id: &'a str,
    source_mailbox: &'a str,
    target_mailbox: Option<&'a str>,
    attempts: i64,
    last_error: Option<&'a str>,
}

#[derive(Serialize)]
struct Error<'a> {
    error: &'a str,
}
