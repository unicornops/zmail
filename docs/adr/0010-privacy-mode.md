# ADR 0010: Privacy Mode

## Status

Proposed on November 29, 2026 (#501). Built in both frontends with the most conservative choice wherever #501 left a decision open, because Rob was not available to decide; each of those choices is listed under "Questions for Rob" below and can change without changing the design.

## Context

The message list shows the sender, subject and preview of every conversation on screen. Opening Zmail in a meeting, on a train or while sharing the screen shows a page of other people's names and subjects to anyone looking. #501 asks for a mode that hides the details of every message except the selected one, in the desktop app and the terminal UI, that is quick to turn on and off and says when it is on.

What has to stay hidden is more than the list's rows: search results, the Outbox, tooltips, notifications, the window title, recipient suggestions while composing, what a screen reader announces and what Copy or Select All can take. #501 is about what is visible on screen, not access control: the store's encryption (ADR 0005) and the operating system's lock screen cover someone at the unlocked computer.

## Decision

Privacy mode is one switch, `UiPreferences::privacy` (`zmail_core::preferences::PrivacyPreferences`: `on`, and `start_on` to start every session in it), shared by both frontends through the store. While it is on, every conversation but the selected one is drawn hidden.

### What a hidden row keeps and drops

A hidden row keeps its place in the list, so the list can still be navigated, and its state markers: unread, flagged, has attachments, a failed Outbox message's alert, the account's colour in a list that spans accounts, and the date. Everything textual is dropped: the sender (or participants, or recipients), the avatar's initials and colour (both come from the sender), the subject, the preview, the thread count, a search hit's folder label, the account's name and the search highlights. An Outbox row's date tooltip, which is the server's error and can name a recipient, becomes the date.

### Placeholders, not blur

The desktop app draws solid bars where the text was (`message_list/row.rs`, `MessageRow::hidden`), in the loading skeleton's colour, and a plain circle for the avatar. The row's text fields are emptied before anything is drawn, so no text is laid out under the bars for a screenshot, a recording or the accessibility tree to recover. A blur was not used: a weak blur can be read or reversed from a capture, and it shows the text's length.

The bars' lengths are picked from a few fixed buckets by the row's id (`zmail_core::privacy::placeholder_length`), never by the text, so the list does not look uniform and says nothing about how long a subject or a name is. The terminal UI draws the same bars with `▒` (`#` in ASCII mode), with lengths from the same function.

### What reveals a row

Only selection reveals. Hovering a hidden row shows the quick actions in the date's place, as without privacy mode, and nothing else: a stray pointer during a screen share shows nothing. In a multi-row selection only the conversation the selection moved to last (the one the reader would open) is revealed. In the terminal UI the row under the cursor is the selected one; `;` selections stay hidden.

The reader, the preview pane, the Outbox's detail pane and Message Text show the selected conversation as normal.

### Everything else that shows mail

- **Search results, Drafts and the Outbox** use the same rows, so they follow the same rule. The terminal UI's Outbox and postponed messages hide their recipients and subject (and an Outbox error, which can name a recipient) on every row but the cursor's.
- **Screen readers** hear a hidden row as "Hidden message", then only what it still shows ("Hidden message, unread, flagged, 10:42, has attachments"); its description is the date.
- **Copy and Select All**: Select All in the list selects conversations, not text, and the list has no text copy. The terminal UI's copy takes what is drawn, which is the bars.
- **Notifications** say only "New mail" (or how many messages) and the account, the path Settings → Mail's "Only 'New mail'" takes (`NewMailNotifier::set_show_content`), whatever that setting is, for as long as privacy mode is on; turning it off puts the saved choice back. The terminal UI's new-mail status line leaves the subject out. Zmail sets no dock or taskbar badge.
- **The window title** of the main window is always "Zmail". A compose window's title follows its subject; in privacy mode it is "New Message", since the taskbar, the window switcher and a screen-share picker show it whatever is in front. The compose window's own fields still show the draft being written.
- **Recipient suggestions** are not offered at all while composing (desktop) and Tab and `^T` offer no addresses (terminal UI), with the status line saying why.
- **Drag previews** show only a count already; **tooltips** on a hidden row are the date.

### Turning it on and off

- Desktop: `zmail::TogglePrivacyMode`, bound to Secondary+Shift+P (Ctrl+Shift+P, Cmd+Shift+P on macOS) in the `Workspace` context, so it works from the search field but is not a plain key in any text field; View → Privacy Mode On/Off, which also puts it in the command palette; the toolbar's switch, an icon button while the mode is off and a highlighted "Privacy Mode" button while it is on; and Settings → Privacy → On a shared screen, with "Privacy mode" (Off, On) and "When Zmail starts" (As You Left It, Always On). Turning it on or off is announced to screen readers.
- Terminal UI: `H` on every screen but Compose and the account forms (whose keys are text), `Privacy` in the keymap file, the command bar and the `:` palette; the title bar says PRIVACY while it is on; Setup has "Start in privacy mode".

### Persistence

The mode is remembered: turning it on or off saves `privacy.on`, and the next start of either frontend starts in it when it was on. With `start_on`, every start is in privacy mode, and that is saved as on, so a later change elsewhere in Settings does not turn it off again. Two frontends running at once do not tell each other: each reads the store when it starts and when its own Settings change.

### Not in scope

- Switching on automatically when the screen is shared or recorded: platform-specific and not reliably detectable everywhere; a later step.
- The sidebar's folder and label names and unread counts, and account names and addresses (the sidebar, compose's From, Settings): left alone (see the questions). Hiding the sidebar (Secondary+B) is the workaround for now.

## Tests

- `zmail-core`: `PrivacyPreferences`' defaults, lenient loading and `starts_on` (`preferences.rs`), and the placeholder lengths (`tests/privacy.rs`).
- `zmail-ui`: `MessageRow::hidden` drops every text and keeps the markers (`message_list/row.rs`); the view tests (`view_tests/privacy.rs`) cover the shortcut, the selection moving, a multi-row selection, hovering, search results and the Outbox, the accessible names, the toolbar switch and palette entry, starting in it and Settings → Privacy, notifications, and compose windows' title and suggestions.
- `zmail-tui`: `tests/privacy.rs` with the `message-index-privacy-80x24`, `message-index-privacy-160x48` and `outbox-privacy-80x24` snapshots, the copy of the index, new mail, address completion and Setup.
- The UI screenshot matrix has a `privacy-mode` state (dark and light): the reader on the seeded inbox with privacy mode on (`crates/zmail-app/src/ui_fixture.rs`, `scripts/capture-release-screenshot.sh`).

## Questions for Rob

Each was decided the conservative way for now:

1. **Placeholder or blur?** Solid bars of bucketed length, with the text never laid out. A blur would look nicer but can leak.
2. **What a hidden row keeps.** Unread, flag, attachment and failed markers, the date and the account's colour; the thread count is hidden with the text. Should the thread count, or the account's colour, go too, or the count stay?
3. **The sidebar.** Folder and label names and unread counts are left alone. Should privacy mode hide custom folder and label names (keeping Inbox, Sent and the like), collapse the sidebar, or leave it as it is?
4. **Account names and addresses** in the sidebar, compose's From and Settings are left alone. Hide them too?
5. **Multi-selection.** Only the conversation the selection moved to last is revealed. Reveal every selected row instead?
6. **Recipient suggestions.** None at all in privacy mode. Offer them once the typed text matches only one address, or after a few letters?
7. **Notifications.** Always "New mail" and the account in privacy mode, whatever Settings → Mail says. Should privacy mode also turn notifications off, or leave the account name out?
8. **The compose window's title** is "New Message" in privacy mode. Keep it, or show "Re:" or "Fwd:" without the subject?
9. **Persistence.** One switch shared by the desktop app and the terminal UI, remembered across restarts, with "start in privacy mode". Should each frontend keep its own?
10. **The shortcut.** Secondary+Shift+P on the desktop, `H` in the terminal UI. Other keys?
11. **Automatic switching** while the screen is shared or recorded: left for later. Worth an issue of its own?
