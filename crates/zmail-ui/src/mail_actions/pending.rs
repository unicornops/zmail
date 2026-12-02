//! The window's conversation changes not yet written (#629).
//!
//! A change the user makes to conversations (archive, move, Spam,
//! delete, flag, read) shows in the frame it is made in, and the store
//! write runs on a background writer after it ([`super::MailActions`]).
//! Until it lands, what the window reads from the store does not have it:
//! a refresh, a page of rows read as the list scrolls, a count. Each such
//! read is patched with the changes still queued here, so the window
//! never shows the old state again while it waits, and the patch is
//! dropped once the write has landed and the store has it.
//!
//! A queued change is kept as each conversation's place and marks before
//! and after it ([`PendingThread`]). The store still has the first
//! change's "before" until the writes land, so a count read from it moves
//! by the difference to the last change's "after"; a row is given the
//! last "after", or left out when that takes it out of the list.
//!
//! What the marks cannot tell is left for the read after the write: which
//! conversations the Reminders view lists, whether a conversation moved
//! into a list has attachments, and where in the list a conversation
//! moved into it goes (it shows once the write lands).

use std::collections::HashMap;

use zmail_core::{
    MailboxRole, MailboxSelection, MailboxSummary, SearchHit, ThreadCounts, ThreadFilter,
    ThreadMarks, ThreadSummary, ThreadView, VirtualMailbox,
};

/// A conversation's place and marks, as the store has them or as a
/// queued change leaves them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Marks {
    pub(crate) account_id: i64,
    /// Its mailbox, or `None` once it is deleted for good.
    pub(crate) mailbox_id: Option<i64>,
    pub(crate) flagged: bool,
    pub(crate) unread: bool,
}

impl From<&ThreadMarks> for Marks {
    fn from(marks: &ThreadMarks) -> Self {
        Self {
            account_id: marks.account_id,
            mailbox_id: Some(marks.mailbox_id),
            flagged: marks.is_flagged,
            unread: marks.is_unread,
        }
    }
}

/// What a queued change does to one conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PendingThread {
    pub(crate) thread_id: i64,
    pub(crate) before: Marks,
    pub(crate) after: Marks,
}

/// One queued change: the conversations it changes, as the window shows
/// them while it waits to be written. An undo, whose result the window
/// learns when it lands, changes none here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PendingWrite {
    pub(crate) seq: u64,
    pub(crate) threads: Vec<PendingThread>,
}

impl PendingWrite {
    /// Moves `mailboxes`' counts by what this change does, for counts
    /// already showing the changes queued before it.
    pub(crate) fn patch_mailboxes(&self, mailboxes: &mut [MailboxSummary]) {
        patch_mailboxes(
            self.threads
                .iter()
                .map(|thread| (thread.before, thread.after)),
            mailboxes,
        );
    }

    /// Moves `counts`, the counts of `selection`'s list with `filter`, by
    /// what this change does.
    pub(crate) fn patch_counts(
        &self,
        selection: &MailboxSelection,
        filter: ThreadFilter,
        counts: &mut ThreadCounts,
        mailboxes: &[MailboxSummary],
    ) {
        patch_counts(
            self.threads
                .iter()
                .map(|thread| (thread.before, thread.after)),
            selection,
            filter,
            counts,
            mailboxes,
        );
    }
}

/// The changes queued and not yet written, oldest first.
#[derive(Debug, Default)]
pub(crate) struct Pending {
    writes: Vec<PendingWrite>,
}

impl Pending {
    /// Whether no change is waiting to be written.
    pub(crate) fn is_empty(&self) -> bool {
        self.writes.is_empty()
    }

    pub(crate) fn push(&mut self, write: PendingWrite) {
        self.writes.push(write);
    }

    /// Drops change `seq`, once it has landed (or failed).
    pub(crate) fn remove(&mut self, seq: u64) -> Option<PendingWrite> {
        let index = self.writes.iter().position(|write| write.seq == seq)?;
        Some(self.writes.remove(index))
    }

    /// Change `seq`, while it waits.
    pub(crate) fn write(&self, seq: u64) -> Option<&PendingWrite> {
        self.writes.iter().find(|write| write.seq == seq)
    }

    /// How the queued changes leave `thread_id`, if one touches it.
    pub(crate) fn after(&self, thread_id: i64) -> Option<Marks> {
        self.writes.iter().rev().find_map(|write| {
            write
                .threads
                .iter()
                .find(|thread| thread.thread_id == thread_id)
                .map(|thread| thread.after)
        })
    }

    /// Whether `selection`'s list with `filter` still lists `thread_id`
    /// once the queued changes have landed, if one touches it and the
    /// marks can tell.
    pub(crate) fn lists(
        &self,
        selection: &MailboxSelection,
        filter: ThreadFilter,
        thread_id: i64,
        mailboxes: &[MailboxSummary],
    ) -> Option<bool> {
        let after = self.after(thread_id)?;
        listed(selection, filter, &after, None, mailboxes)
    }

    /// Each conversation a queued change touches: as the store has it
    /// (the first change's "before") and as the last change leaves it.
    fn net(&self) -> HashMap<i64, (Marks, Marks)> {
        let mut net: HashMap<i64, (Marks, Marks)> = HashMap::new();
        for thread in self.writes.iter().flat_map(|write| &write.threads) {
            net.entry(thread.thread_id)
                .and_modify(|(_, after)| *after = thread.after)
                .or_insert((thread.before, thread.after));
        }
        net
    }

    /// Patches rows read from the store for `selection`'s list with
    /// `filter`: each row a queued change touches shows as it leaves it,
    /// or is left out when it takes it out of the list. Returns whether a
    /// row changed.
    pub(crate) fn patch_rows(
        &self,
        selection: &MailboxSelection,
        filter: ThreadFilter,
        rows: &mut Vec<ThreadSummary>,
        mailboxes: &[MailboxSummary],
    ) -> bool {
        if self.writes.is_empty() {
            return false;
        }
        let net = self.net();
        let mut changed = false;
        rows.retain_mut(|row| {
            let Some((_, after)) = net.get(&row.id) else {
                return true;
            };
            if listed(
                selection,
                filter,
                after,
                Some(row.has_attachments),
                mailboxes,
            ) == Some(false)
            {
                changed = true;
                return false;
            }
            let patched = ThreadSummary {
                mailbox_id: after.mailbox_id.unwrap_or(row.mailbox_id),
                is_flagged: after.flagged,
                unread_count: unread_count(after.unread, row.unread_count, row.message_count),
                ..row.clone()
            };
            if patched != *row {
                *row = patched;
                changed = true;
            }
            true
        });
        changed
    }

    /// How many conversations the store still lists in `selection`'s
    /// list with `filter` that queued changes take out of it: a page read
    /// from the store while they wait reads that many rows more, so it is
    /// still full once they are left out.
    pub(crate) fn removed_from(
        &self,
        selection: &MailboxSelection,
        filter: ThreadFilter,
        mailboxes: &[MailboxSummary],
    ) -> usize {
        if self.writes.is_empty() {
            return 0;
        }
        self.net()
            .values()
            .filter(|(before, after)| {
                listed(selection, filter, before, None, mailboxes) != Some(false)
                    && listed(selection, filter, after, None, mailboxes) == Some(false)
            })
            .count()
    }

    /// Moves counts read from the store for every mailbox by what the
    /// queued changes do.
    pub(crate) fn patch_mailboxes(&self, mailboxes: &mut [MailboxSummary]) {
        if !self.writes.is_empty() {
            patch_mailboxes(self.net().into_values(), mailboxes);
        }
    }

    /// Moves counts read from the store for `selection`'s list with
    /// `filter` by what the queued changes do.
    pub(crate) fn patch_counts(
        &self,
        selection: &MailboxSelection,
        filter: ThreadFilter,
        counts: &mut ThreadCounts,
        mailboxes: &[MailboxSummary],
    ) {
        if !self.writes.is_empty() {
            patch_counts(
                self.net().into_values(),
                selection,
                filter,
                counts,
                mailboxes,
            );
        }
    }

    /// Shows the open conversation as the queued changes leave it.
    pub(crate) fn patch_thread_view(&self, thread: &mut ThreadView) {
        let Some(after) = self.after(thread.id) else {
            return;
        };
        if let Some(mailbox_id) = after.mailbox_id {
            thread.mailbox_id = mailbox_id;
        }
        if thread.is_flagged != after.flagged {
            thread.is_flagged = after.flagged;
            for message in &mut thread.messages {
                message.is_flagged = after.flagged;
            }
        }
        if (thread.unread_count > 0) != after.unread {
            thread.unread_count = unread_count(after.unread, 0, thread.message_count);
            for message in &mut thread.messages {
                message.is_read = !after.unread;
            }
        }
    }

    /// Patches the marks of a multi-row selection read from the store:
    /// a conversation a queued change takes out of `shown` (the list's
    /// mailbox, if it shows one) is left out.
    pub(crate) fn patch_marks(
        &self,
        marks: &mut Vec<ThreadMarks>,
        shown: Option<&MailboxSelection>,
        mailboxes: &[MailboxSummary],
    ) {
        if self.writes.is_empty() {
            return;
        }
        let net = self.net();
        marks.retain_mut(|mark| {
            let Some((_, after)) = net.get(&mark.id) else {
                return true;
            };
            let Some(mailbox_id) = after.mailbox_id else {
                return false;
            };
            if let Some(shown) = shown
                && listed(shown, ThreadFilter::All, after, None, mailboxes) == Some(false)
            {
                return false;
            }
            mark.mailbox_id = mailbox_id;
            mark.is_flagged = after.flagged;
            mark.is_unread = after.unread;
            true
        });
    }

    /// Patches search results read from the store: a result deleted for
    /// good is left out, the others show their new place and marks.
    pub(crate) fn patch_search_hits(&self, hits: &mut Vec<SearchHit>) {
        if self.writes.is_empty() {
            return;
        }
        let net = self.net();
        hits.retain_mut(|hit| {
            let Some((_, after)) = net.get(&hit.thread_id) else {
                return true;
            };
            let Some(mailbox_id) = after.mailbox_id else {
                return false;
            };
            hit.mailbox_id = mailbox_id;
            hit.is_flagged = after.flagged;
            hit.unread_count = unread_count(after.unread, hit.unread_count, 1);
            true
        });
    }
}

/// A conversation's unread count once it is marked `unread` (every
/// message, as the store marks them) or read; `was` when it already was.
fn unread_count(unread: bool, was: usize, messages: usize) -> usize {
    match (unread, was > 0) {
        (false, _) => 0,
        (true, true) => was,
        (true, false) => messages.max(1),
    }
}

/// Whether a conversation with `marks` is in `selection`'s list with
/// `filter`, or `None` when the marks cannot tell: the Reminders view,
/// and attachments the caller does not know of. As the store's selection
/// filters decide, except that the Unified views take every mailbox with
/// the role, and Flagged lists each flagged copy, where the store lists
/// one copy of a conversation filed in several mailboxes.
fn listed(
    selection: &MailboxSelection,
    filter: ThreadFilter,
    marks: &Marks,
    has_attachments: Option<bool>,
    mailboxes: &[MailboxSummary],
) -> Option<bool> {
    let Some(mailbox_id) = marks.mailbox_id else {
        return Some(false);
    };
    let role = || {
        mailboxes
            .iter()
            .find(|mailbox| mailbox.id == mailbox_id)
            .and_then(|mailbox| mailbox.role)
    };
    let member = match selection {
        MailboxSelection::Mailbox {
            mailbox_id: shown, ..
        } => mailbox_id == *shown,
        MailboxSelection::Virtual(VirtualMailbox::Unified(shown)) => role() == Some(*shown),
        MailboxSelection::Virtual(VirtualMailbox::Flagged) => {
            marks.flagged && !matches!(role(), Some(MailboxRole::Trash | MailboxRole::Junk))
        }
        MailboxSelection::Virtual(VirtualMailbox::Reminders) => return None,
    };
    if !member {
        return Some(false);
    }
    match filter {
        ThreadFilter::All => Some(true),
        ThreadFilter::Unread => Some(marks.unread),
        ThreadFilter::Flagged => Some(marks.flagged),
        ThreadFilter::HasAttachments => has_attachments,
    }
}

/// Moves each mailbox's counts by the conversations `changes` take out
/// of it and put into it.
fn patch_mailboxes(
    changes: impl IntoIterator<Item = (Marks, Marks)>,
    mailboxes: &mut [MailboxSummary],
) {
    for (before, after) in changes {
        if before == after {
            continue;
        }
        for (marks, sign) in [(before, -1), (after, 1)] {
            let Some(mailbox) = marks
                .mailbox_id
                .and_then(|id| mailboxes.iter_mut().find(|mailbox| mailbox.id == id))
            else {
                continue;
            };
            mailbox.total_threads = mailbox.total_threads.saturating_add_signed(sign);
            if marks.unread {
                mailbox.unread_threads = mailbox.unread_threads.saturating_add_signed(sign);
            }
        }
    }
}

/// Moves `counts`, of `selection`'s list with `filter`, by the
/// conversations `changes` take out of it and put into it.
fn patch_counts(
    changes: impl IntoIterator<Item = (Marks, Marks)>,
    selection: &MailboxSelection,
    filter: ThreadFilter,
    counts: &mut ThreadCounts,
    mailboxes: &[MailboxSummary],
) {
    for (before, after) in changes {
        let (Some(was), Some(is)) = (
            listed(selection, filter, &before, None, mailboxes),
            listed(selection, filter, &after, None, mailboxes),
        ) else {
            continue;
        };
        let total = isize::from(is) - isize::from(was);
        let unread = isize::from(is && after.unread) - isize::from(was && before.unread);
        counts.total_threads = counts.total_threads.saturating_add_signed(total);
        counts.unread_threads = counts.unread_threads.saturating_add_signed(unread);
    }
}

#[cfg(test)]
mod tests {
    use zmail_core::{
        MailboxRole, MailboxSelection, MailboxSummary, ThreadCounts, ThreadFilter, ThreadSummary,
        VirtualMailbox,
    };

    use super::{Marks, Pending, PendingThread, PendingWrite};

    const INBOX: i64 = 1;
    const ARCHIVE: i64 = 2;
    const JUNK: i64 = 3;

    fn mailboxes() -> Vec<MailboxSummary> {
        [
            (INBOX, "Inbox", MailboxRole::Inbox, 3, 2),
            (ARCHIVE, "Archive", MailboxRole::Archive, 1, 0),
            (JUNK, "Spam", MailboxRole::Junk, 0, 0),
        ]
        .into_iter()
        .map(|(id, name, role, total, unread)| MailboxSummary {
            id,
            account_id: 7,
            name: name.to_owned(),
            role: Some(role),
            delimiter: None,
            parent: None,
            total_threads: total,
            unread_threads: unread,
        })
        .collect()
    }

    fn marks(mailbox_id: Option<i64>, flagged: bool, unread: bool) -> Marks {
        Marks {
            account_id: 7,
            mailbox_id,
            flagged,
            unread,
        }
    }

    fn row(id: i64, unread: usize, flagged: bool) -> ThreadSummary {
        ThreadSummary {
            id,
            mailbox_id: INBOX,
            account_id: 7,
            subject: format!("Conversation {id}"),
            latest_sender: String::new(),
            participants: String::new(),
            preview: String::new(),
            message_count: 2,
            unread_count: unread,
            is_flagged: flagged,
            has_attachments: false,
            latest_message_at: String::new(),
        }
    }

    fn write(seq: u64, threads: &[(i64, Marks, Marks)]) -> PendingWrite {
        PendingWrite {
            seq,
            threads: threads
                .iter()
                .map(|&(thread_id, before, after)| PendingThread {
                    thread_id,
                    before,
                    after,
                })
                .collect(),
        }
    }

    const INBOX_LIST: MailboxSelection = MailboxSelection::Mailbox {
        account_id: 7,
        mailbox_id: INBOX,
    };

    /// Two changes queued on one conversation (flagged, then moved to
    /// Spam) and one on another (marked read): rows read from the store
    /// show the last state, a row moved out is left out, and counts move
    /// from the store's state to the last one, once.
    #[test]
    fn reads_show_the_last_queued_state_of_each_conversation() {
        let mut pending = Pending::default();
        pending.push(write(
            1,
            &[(
                10,
                marks(Some(INBOX), false, true),
                marks(Some(INBOX), true, true),
            )],
        ));
        pending.push(write(
            2,
            &[
                (
                    10,
                    marks(Some(INBOX), true, true),
                    marks(Some(JUNK), true, true),
                ),
                (
                    11,
                    marks(Some(INBOX), false, true),
                    marks(Some(INBOX), false, false),
                ),
            ],
        ));

        let mut rows = vec![row(10, 1, false), row(11, 2, false), row(12, 0, true)];
        assert!(pending.patch_rows(&INBOX_LIST, ThreadFilter::All, &mut rows, &mailboxes()));
        assert_eq!(
            rows.iter()
                .map(|row| (row.id, row.unread_count, row.is_flagged))
                .collect::<Vec<_>>(),
            [(11, 0, false), (12, 0, true)]
        );
        assert_eq!(
            pending.removed_from(&INBOX_LIST, ThreadFilter::All, &mailboxes()),
            1
        );

        let mut counted = mailboxes();
        pending.patch_mailboxes(&mut counted);
        let counts: Vec<_> = counted
            .iter()
            .map(|mailbox| (mailbox.total_threads, mailbox.unread_threads))
            .collect();
        assert_eq!(counts, [(2, 0), (1, 0), (1, 1)]);

        // Flagged lists nothing in Spam: the newly flagged conversation
        // went there.
        let mut flagged = ThreadCounts::default();
        pending.patch_counts(
            &MailboxSelection::Virtual(VirtualMailbox::Flagged),
            ThreadFilter::All,
            &mut flagged,
            &mailboxes(),
        );
        assert_eq!(flagged, ThreadCounts::default());

        // Once the first change has landed, the second's "before" is what
        // the store has.
        pending.remove(1);
        let mut rows = vec![row(10, 1, true)];
        pending.patch_rows(&INBOX_LIST, ThreadFilter::All, &mut rows, &mailboxes());
        assert!(rows.is_empty());
        assert!(pending.remove(2).is_some());
        assert!(pending.is_empty());
    }

    /// A filtered list leaves out a row a change takes out of the filter,
    /// and its count moves.
    #[test]
    fn a_filter_follows_the_queued_marks() {
        let mut pending = Pending::default();
        pending.push(write(
            1,
            &[(
                10,
                marks(Some(INBOX), false, true),
                marks(Some(INBOX), false, false),
            )],
        ));
        let mut rows = vec![row(10, 1, false)];
        pending.patch_rows(&INBOX_LIST, ThreadFilter::Unread, &mut rows, &mailboxes());
        assert!(rows.is_empty());
        let mut counts = ThreadCounts {
            total_threads: 4,
            unread_threads: 4,
        };
        pending.patch_counts(&INBOX_LIST, ThreadFilter::Unread, &mut counts, &mailboxes());
        assert_eq!(counts.total_threads, 3);
    }
}
