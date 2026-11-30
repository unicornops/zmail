# ADR 0011: Snooze

## Status

Proposed on November 29, 2026 (#138). The first slice is built: snooze, wake and unsnooze for IMAP and JMAP accounts in the desktop app, then in the terminal UI (`B`, with the same presets, parser and actions). Proton accounts are a follow-up. Where #138 left a choice open the conservative one was taken; those choices are listed under "Questions for Rob".

Extended on November 30, 2026 with follow-up reminders ("remind me if no reply", #138), which keep their time on the device the same way and share the snooze timer: see "Follow-up reminders".

## Context

Snoozing hides a conversation until a time the user picks, then puts it back in the Inbox, unread. #138 asks for the snooze to be stored on the server, so it carries across devices, with a local timer.

There is no standard for it. RFC 9979 (2026) registers a `\Snoozed` mailbox attribute for IMAP, which JMAP uses as the `snoozed` mailbox role (RFC 8621's roles come from the same registry), and a `$new` keyword "typically set by servers when a previously snoozed message awakens". It says nothing of where the wake time is kept or who wakes the message: on a server that snoozes (Fastmail, on Cyrus) the server moves the message back itself, at a time it keeps in a property of its own (`snoozed` in Cyrus's JMAP extension, an annotation over IMAP). Gmail's snooze is not reachable over IMAP. Other clients keep the time on the device.

Whatever Zmail does, the mail must stay safe: putting a conversation in a Snoozed folder must never lose it, waking it must put it back in the Inbox unread, and someone who opens the account in another client must still find the mail.

## Decision

### On the server: a Snoozed folder

A snoozed conversation is moved to its account's Snoozed folder, and woken by moving it back to the Inbox. Both are ordinary moves through the write-back queue (IMAP `UID MOVE`, or `UID COPY` then `\Deleted` without an expunge; JMAP's `mailboxIds` patch), the same as Archive, so the mail is on the server in one folder or the other at every step and nothing is ever deleted. Any other client shows the folder and the mail in it.

The Snoozed folder is the mailbox with `\Snoozed` (IMAP) or the `snoozed` role (JMAP). Failing that, it is a folder named "Snoozed" (any case): at the top for JMAP, and for IMAP at the top or directly under INBOX. A folder the user happens to call "Snoozed" does not compete with a server's own `\Snoozed` mailbox, as with the other roles.

An account with no such folder gets one the first time the user snoozes in it: `Snoozed` at the top, or `INBOX.Snoozed` on IMAP servers that keep their folders under INBOX, subscribed on IMAP; JMAP's `Mailbox/set` names it without asking for a role, which not every server lets a client set. Making it needs a connection, so that first snooze fails offline with a message; later ones work offline like any other change.

### The wake time: on this device

The wake time has no portable place on the server, so it is kept in the local store only (`snoozes`, migration 0042), by the conversation's account and remote thread id, which stay the same when the conversation moves between folders and is synced again.

The options weighed:

- **A keyword holding the time** (`$zmail-wake-20261203T0800Z`): it would carry across Zmail installs, but IMAP servers keep every keyword ever used in a mailbox's `PERMANENTFLAGS` for good, many limit how many there can be or keep none (Exchange), and other clients show unknown keywords as tags. Rejected.
- **Per-message annotations** (IMAP ANNOTATE, RFC 5257): almost no server has them. Rejected.
- **A settings message on the server** holding the times as JSON: workable, but every device would have to merge edits to one message, and a message in a mailbox that other clients show. Not now.
- **The server's own snooze** (Cyrus's `snoozed` property over JMAP, where the server wakes the message even with Zmail closed): the best where it exists, and a later step for servers that advertise it. Not in this slice.

So on a second device the conversation is in the Snoozed folder with no wake time known there. Zmail there lists it in the Snoozed view as on another device ("Other device" where the time would be) and never wakes it itself; the device that snoozed it wakes it when it is due, and the move reaches every device with the next sync. Either device can unsnooze it by hand. A conversation the user moves out of the Snoozed folder (by hand, in any client) is left where it is when its time comes, and its snooze is forgotten.

### Waking

The process that holds the store's sync lock (ADR 0007) wakes the conversations that are due:

- at the start of each account's sync, before its queued changes are written back, so the wake reaches the server in the same sync;
- on a timer of its own while it runs, which sleeps until the next wake time but never longer than a minute, and looks again at once when the machine wakes from sleep (the wake signal of `zmail-sync`'s clock watchdog and the operating system's wake events, #171);
- a snooze that came due while Zmail was closed wakes at the first look after it starts.

Waking marks the conversation's newest message unread, then moves it to the Inbox, both queued for the server; the read change is addressed where the server has the message, before the move. It does not set `$new`: RFC 9979 asks clients that honour `$new` to clear it when the user interacts with the message, which Zmail does not do yet, and leaving one set would be worse than not setting it.

### Undo and unsnooze

Snooze and Unsnooze are changes of `zmail-actions`, with Undo like Archive: undoing a snooze puts the conversation back where it was (cancelling the queued move if it had not synced) and forgets the time; undoing an unsnooze snoozes it again until the same time. Unsnooze moves the conversation to the Inbox as it is, read or not. Waking is not a change of the user's and is not on the undo stack.

### Proton

Proton Mail has a snooze of its own, which Proton Mail Bridge and go-proton-api do not reach, and moving mail into Proton's Snoozed label without its time would leave it there. Proton accounts say "Snooze isn't available for Proton Mail accounts yet." until that is ported.

## Follow-up reminders

"Remind me if no reply in N days" has no server representation either, so it follows the snooze's wake time: the reminder is kept in the local store only (`follow_up_reminders`, migration 0044), by the conversation's account and remote thread id. That key is shared by every copy of the conversation (its Inbox copy and the Sent copy of the user's answer, which IMAP threads by the `References` root and JMAP by `threadId`), so a reminder set on either shows on both. Setting one changes nothing on the server and moves nothing.

### What counts as a reply

A reply is a message in the conversation, in any folder but Junk and Drafts, whose sender is not one of the account's identities, newer than the newest message the conversation had when the reminder was set (the reminder's `since`). Measuring from that message rather than from the moment the reminder was set means a reply that was already on the server, but had not synced yet, still counts when it arrives. A reply cancels the reminder silently: no notice, no change to the mail.

### Firing

The process that holds the sync lock settles reminders after each account's sync and on the snooze timer, which now also sleeps no longer than the next reminder's time. A reminder whose conversation has a reply is forgotten. A due one fires only once its account has synced at or after its time, so the reply check runs on fresh mail: when one comes due the timer asks for that sync, and the sync settles it. While offline it waits; at the next start it fires after the first sync. Firing:

- marks the newest message of the conversation's Inbox copy unread, or, when it has none, moves an archived copy back to the Inbox with its newest message unread, as a snooze wakes, both through the write-back queue (and asks for a sync to write them back);
- leaves a conversation with neither (only in Sent, say, or in a folder of the user's own) where it is: moving the user's own sent message out of Sent to get it into the Inbox would change their mail more than a reminder should;
- forgets the reminder of a conversation with no copy left outside the Trash;
- records when it fired, so every copy of the conversation says "No reply yet" (its list rows and a banner in the reader) until a reply arrives or the user dismisses it with Cancel Reminder.

The conversation keeps its place by date: the list is ordered by each conversation's newest message (and its paging index is built on that), so it is not raised to the top of the Inbox. The Reminders view (`VirtualMailbox::Reminders`, one copy of each conversation, preferring its Inbox copy) lists every conversation with a reminder, waiting or come due.

Setting, changing and cancelling a reminder are changes of `zmail-actions` with Undo; firing is not the user's change and is not on the undo stack.

### Across devices, and Proton

As with a snooze, another device knows nothing of a reminder: it neither fires nor shows there, and a device that is never opened again never fires its reminders. What firing changes (an unread mark, a move back from the Archive) does reach every device with the next sync. Because a reminder moves nothing into a special folder, Proton Mail accounts have them too: their write-back queue marks unread and moves out of the Archive like any other.

The terminal UI has no snooze yet, so it has no reminders either; a conversation that came due shows there as unread, without the marker.

## Consequences

- Snoozed mail is always on the server and visible to every client; only the wake time is local.
- A conversation wakes only while the Zmail that snoozed it runs (or at its next start). A device that is never opened again leaves its snoozed conversations in the Snoozed folder for the user to find.
- Two Zmail installs do not know each other's wake times.
- A new message in a snoozed conversation arrives in the Inbox as a conversation of its own; the snoozed part still waits for its time.

## Questions for Rob

- Should a reply that arrives in a snoozed conversation wake it early, as Gmail does?
- Should a server's own snooze (Cyrus's `snoozed`, Fastmail) be used where it is offered, so the server wakes mail with Zmail closed?
- Should Zmail set `$new` on waking, and clear it when the conversation is opened?
- The presets: "Later today" is the next whole hour at least three hours on, while it is still today; "Tomorrow morning" and "Next week" are 08:00; "This weekend" is Saturday 09:00, offered Monday to Friday. Are those the right times?
- The keys: Secondary+Shift+H for Snooze in the default keymap, `b` in the Gmail keymap and `B` in the terminal UI (Alpine's Bounce key, which Zmail does not have); Unsnooze has none in either frontend.
- The Snoozed view in the sidebar shows only once an account has a Snoozed folder. Should it always show?

Follow-up reminders:

- The presets are In 2 days and In a week, at 08:00 that day in the user's time zone, plus a typed time read as a snooze's. Should they keep the time of day instead (Monday 15:00 to Wednesday 15:00), or be in working days?
- Should a reminder that comes due raise the conversation to the top of the Inbox, as Gmail's nudges do? That needs a sort key of the store's own beside each conversation's newest message, and the list's paging index built on it.
- Should a conversation that is only in Sent be brought into the Inbox when its reminder fires (a copy of the sent message, or a move), rather than left in Sent with its marker and the Reminders view?
- Should firing post a desktop notification, or stay quiet as now?
- Remind Me If No Reply… and Cancel Reminder have no keys. Which, if any?
- A "remind me if no reply" switch in compose, at send, was left out so as not to clash with send later (#615), which was changing compose and the outbox at the same time. Should it be added now?
- Should "No reply yet" go away on its own after a while, or when the user replies again?

## Tests

- `zmail-core`: the presets and a typed time in the user's time zone, a daylight-saving gap, and how a wake time is written (`snooze.rs`, `time.rs`).
- `zmail-store`: snoozing, waking before and after the move synced, a conversation moved out by hand, snoozed on another device, unsnoozing, restoring for undo, one account at a time, and removing the account (`snoozes_tests.rs`).
- `zmail-actions`: snooze and unsnooze with their events and undo, snoozing again, and when an account cannot snooze (`tests.rs`).
- `zmail-imap` and `zmail-jmap`: finding the folder by attribute, role or name, where a new one goes, and the `Mailbox/set` that makes it (pinned in `request_shapes/requests.txt`).
- `zmail-sync`: the timer's delay, a stored folder found without the server, Proton refused (`snooze.rs`).
- `zmail-tui`: the picker's presets and typed times in the user's time zone (the terminal UI's clock is the system time zone, not today's offset), the refusals, Undo, Apply, the Snoozed folder and view with their wake times and Unsnooze, the keymap commands, and the snooze timer running in a terminal UI that holds the sync lock (`tests/snooze.rs`).
- `zmail-ui`: the dialog, the Snoozed view's rows, Unsnooze and Undo (`view_tests/snooze.rs`, `message_list/row.rs`).
- The live harness (CI): snooze into a folder Zmail makes and wake back to the Inbox unread on Dovecot (`live_mail_harness.rs`) and James (`live_jmap_harness.rs`).
- Follow-up reminders: the presets (`zmail-core`'s `follow_up.rs`); setting, a reply cancelling (one not yet synced too), the user's own addresses, waiting for a sync, firing on the Inbox copy, an archived copy, a Sent-only conversation, the marker until a reply, a conversation thrown away, undo, the Reminders view and removing the account (`zmail-store`'s `follow_ups_tests.rs`); set, change and cancel with Undo (`zmail-actions`); the timer's earliest wake (`zmail-sync`'s `snooze.rs`); the dialog, a typed time, the context menu, the row's marker and the reader's banner (`zmail-ui`'s `view_tests/reminders.rs`, `message_list/row.rs`, `reader/banners.rs`).
