# What Zmail has

Zmail is a Rust desktop email client focused on speed, standards compliance, security, and large-mailbox performance. The UI is built on GPUI, unchanged Zed theme files are supported through a thin local compatibility layer, and the local data path is designed so network activity never blocks mailbox browsing.

What is built so far (Zmail is beta, so expect gaps and rough edges):

- three-pane GPUI shell with local-first mailbox, thread, and preview browsing
- the reader beside the message list, below it, or off (Settings → Appearance → Reading pane: Beside the List, Below the List or Off); below the list, a divider you can drag sets the list's height, which is saved, and windows narrower than 760px show one pane at a time whichever you choose
- hydrated thread reader with safe HTML fallback rendering and remote-content blocking
- on macOS and Windows, HTML mail renders formatted in a locked-down web view inside the reader (`WKWebView`, or the system's WebView2 runtime on Windows; [ADR 0006](./adr/0006-html-email-renderer.md)): JavaScript off, every load blocked except Zmail's own, links confirmed in Zmail's dialog, Zmail's menus and dialogs drawn above it through GPUI's native window composition (Zed PR #62379); remote images load only when you allow them, and then Zmail fetches them itself (https only, never from private addresses, raster images only, at most 100 per message) so the web view never connects anywhere; each message's More menu switches to the Simple (text) view, Settings → Mail shows all HTML mail as plain text (see [below](#settings--mail)), and `ZMAIL_WEB_RENDERER=0` turns the web view off whatever Settings says. On Linux the same locked-down page renders in WebKitGTK 4.1 (the `libwebkit2gtk-4.1-0` package, which the `.deb` recommends; 2.52.0 or newer): live inside the reader on X11, and as a picture of the page with working links and selection on Wayland. Zmail loads WebKitGTK only when it shows a formatted message and never runs it without its bubblewrap sandbox: without the library, below the minimum version, inside a snap or Flatpak, or where the sandbox cannot start (Ubuntu 24.04 restricts the user namespaces it needs), messages show as text with the reason. Windows without the WebView2 runtime keeps the text view
- SQLite-backed local mirror, encrypted at rest with SQLCipher ([ADR 0005](./adr/0005-store-encryption.md)), with migrations, paging, and persisted sync state
- local mailbox operations for read or unread, flag, move, archive, delete, and full-text search
- snooze for IMAP and JMAP accounts, in the desktop app and the terminal UI: a conversation waits in the account's Snoozed folder on the server until a time you pick, then comes back to the Inbox, unread ([Snooze](#snooze), [ADR 0011](./adr/0011-snooze.md))
- follow-up reminders in the desktop app: "remind me if no reply" brings a conversation back to the Inbox, unread and marked No reply yet, if nobody has answered by a time you pick ([Follow-up reminders](#follow-up-reminders))
- real IMAP and JMAP account sync behind a dedicated Tokio background runtime
- mail watchers (IMAP IDLE and NOTIFY, JMAP push, Proton's event stream) that reconnect and catch up at once after the machine sleeps or the network comes back: a clock watchdog notices a sleep within about 5 s on every platform, on Linux Zmail also listens for the resume and network-up signals of systemd-logind and NetworkManager, and on macOS and Windows the desktop app reacts to the system's wake notification ([Platform notes](./install.md#platform-notes))
- account setup in the app itself (first-run onboarding, then the Add Account window), with provider presets (Gmail, Microsoft 365), background access-token refresh, and XOAUTH2 for IMAP sync, SMTP submission, and JMAP bearer authentication
- Gmail signs in with an app password by default; Zmail has no Google OAuth client of its own yet, so [`docs/gmail-oauth.md`](./gmail-oauth.md) (and the guide in the Add Account flow) walks through creating your own
- **experimental** native Proton Mail accounts (paid plans) that follow Proton Mail Bridge's behaviour without needing Bridge: sign-in with 2FA and human verification, sync (the newest mail first, older mail fetched in the background), live updates, actions and end-to-end encrypted sending ([ADR 0004](./adr/0004-proton-native.md)). Zmail is an independent client on Proton's private API and signs in with Proton Mail Bridge's app version, because Proton's sign-in accepts no other client, so Proton may change or block it; build with `--no-default-features` to leave it out
- received attachment download and save-as for IMAP and JMAP accounts
- full-text search with query operators ([Searching mail](./search.md)); IMAP message bodies, and JMAP bodies the disk budget evicted or the server left out, are fetched and indexed in the background, newest first, within the account's disk budget, pausing on battery power (Linux) unless Settings → Mail says to keep going
- compose, autosave, attachment handling, outbox retry, SMTP submission, and JMAP submission support
- templates (canned replies) kept on this device in the encrypted store: insert one in a message you are writing, save a message as one, and manage them in Settings → Templates; the terminal UI inserts them too ([Templates](#templates))
- Zmail as your mail app: a `mailto:` link from a browser or another app, or one in a message (after the link dialog), opens a new message in Zmail, filled from the link; while Zmail is open, the running app takes the link, and a link that comes before any account is set up waits for the first one. Starting Zmail again while it is open brings its window to the front ([Make Zmail your mail app](./install.md#make-zmail-your-mail-app))
- multiple identities from day one, with JMAP identity discovery and manual identity setup for generic accounts
- automatic replies ("out of office") for JMAP accounts whose server offers them, and IMAP accounts whose server offers ManageSieve, set in Settings → Accounts or the terminal UI's Change and sent by the server whether Zmail runs or not; the sidebar marks an account whose replies are on (see [below](#automatic-replies))
- OS keychain-backed credential storage
- an account's servers, port, security and user name changed in place (Settings → Accounts → Server Settings…, or Change in the terminal UI), tested before they are saved; a new port keeps the account's mail, a new server or user name downloads it again; Proton accounts and Gmail and Microsoft 365 OAuth accounts keep their servers, and an account on a custom OAuth service signs in through that service for the test instead of asking for a password
- per-account cache policy persisted with each configured account
- unchanged Zed theme file parsing and semantic theme mapping
- coalesced UI refresh polling so background sync and outbox jobs do not flood the GUI thread
- multi-platform GitHub Actions builds plus Release Please automation starting at `0.0.1`
- Tagged releases also attach a Linux screenshot captured from the live mail harness by the Release Please workflow chain
- pull requests that change the UI get a `ui-screenshots` CI artefact: every main UI state in light and dark plus narrow and wide windows, captured from seeded fixture data (see [Development](./development.md#ui-screenshots))
- release archives ship platform binaries plus a Linux `.deb`, a macOS DMG (Developer ID signed and notarised), and a Windows MSI installer, each with checksums and a build provenance attestation; the Windows and Linux downloads are not signed (see [Installing Zmail](./install.md))
- a terminal UI for reading, triaging and writing mail (with saving attachments, sender-safety warnings, a `:` command palette and a user keymap file), `zmail-app tui` ([ADR 0007](./adr/0007-terminal-ui.md); see [Terminal UI](./tui.md)): Pine/Alpine-style screens on the same encrypted store, every string from mail filtered for escape sequences before it reaches the terminal; delete, archive, save to a folder, flag and mark read with undo, sharing the desktop app's mail actions; Pico-style compose, reply and forward with drafts, attachments, undo-send and an Outbox, and a `mailto:` link in a message opening there rather than in another mail app; and Setup → Accounts to add (with autodiscovery, a connection test, OAuth through the browser, and Proton sign-in in builds with Proton), change and delete accounts, through the same account setup code as the desktop app (`zmail-setup`)
- screen-reader roles, names and announcements through AccessKit (VoiceOver, UI Automation, AT-SPI), Windows contrast themes and macOS Increase Contrast, reduced motion, text size up to 200% and 24px pointer targets; not yet checked with a real screen reader (see [`docs/phase5-hardening.md`](./phase5-hardening.md#accessibility))
- unsubscribing from a mailing list from the reader, always after asking: RFC 8058's one-click request when the list offers it and your mail server confirmed the sender, otherwise an email to the list for you to send, or the list's web page to copy; Zmail never opens a browser for it ([Unsubscribing](#unsubscribing))
- sending later: Send Later… beside Send holds a message in the Outbox until a time you pick (tomorrow morning, tomorrow afternoon, Monday morning, or a date and time of your own), and it goes only while Zmail is open ([Sending later](#sending-later))
- privacy mode, for reading mail in a public place or while sharing the screen: only the selected conversation shows its sender, subject and preview, in the desktop app and the terminal UI ([Privacy mode](#privacy-mode), [ADR 0010](./adr/0010-privacy-mode.md))
- Phase 5 hardening and release policy documentation

## Settings → Mail

The desktop app's Settings window has a Mail section. Each choice is saved and applied as soon as it changes:

- **HTML mail:** Formatted shows a message's HTML in the locked-down web view above, with remote content blocked until you allow it; As Plain Text shows only its text, without pictures or layout, for every message. Applies at once. When `ZMAIL_WEB_RENDERER=0` is set, or the build has no web renderer, HTML mail is always plain text: the row says why and its picker is disabled. A message's More menu still switches one message between the two views.
- **New mail notifications:** On (the default) or Off. A system notification tells you when new mail arrives while Zmail is not the window in front ([notification policy](./phase5-hardening.md#new-mail-notification-policy)). Applies from the next new mail.
  - **Notification content:** Sender and subject (the default) or Only 'New mail'. Only 'New mail' leaves the sender and subject out, for a lock screen or a shared screen: a notification then says only "New mail" (or how many messages) and the account. Applies from the next new mail; the picker is disabled while notifications are off.
- **Background indexing:** downloads the messages you have not opened, newest first and within each account's cache budget, so [search](./search.md) can find words in them (IMAP accounts, and the JMAP messages whose bodies the cache budget evicted or the server left out; JMAP and Proton accounts otherwise download whole messages as they sync). Opening a message whose body is not on this computer downloads it at once, whatever the account. Turning it off stops after the current batch; turning it on resumes after the next sync.
  - **On battery power:** Pause (the default) or Keep Indexing. Zmail can tell it runs on battery only on Linux so far; elsewhere indexing never pauses for this.
  - **On metered connections:** Pause (the default) or Keep Indexing. Zmail cannot tell yet when a connection is metered, so for now this changes nothing.

## Automatic replies

Each account in Settings → Accounts has an **Automatic replies** line: Off, On, On until a day, or From one day (to another) when they are scheduled. While they are on, or scheduled, a small reply icon beside the account's name in the sidebar says so, with the dates in its tooltip.

**Change…** opens a dialog with:

- **Send automatic replies**, the switch;
- **First day** and **Last day**, both optional, as `YYYY-MM-DD` in your time zone: replies start at the beginning of the first day and stop at the end of the last. Leave them empty to start now and carry on until you switch them off;
- **Subject**, optional: without one the server uses its own;
- **Message**, plain text.

Save sends only what you changed to the account's server and shows what the server then holds; a form with no changes sends nothing. The server does the replying, so replies go out whether Zmail is running or not, and each sync picks up changes made in another app. Zmail writes plain text only: when the reply also has a formatted version set in another app, the dialog says so, and a new message replaces that version.

On a JMAP account automatic replies are the server's `VacationResponse` (RFC 8621 section 8). On an IMAP account they are a Sieve script (RFC 5230) of Zmail's own, named `zmail-vacation`, on the account's ManageSieve server (RFC 5804) ([ADR 0012](./adr/0012-managesieve-automatic-replies.md)):

- Zmail looks for ManageSieve on the IMAP server's host, port 4190, and always connects with STARTTLS; it never sends anything there unencrypted. After a sync it checks now and then (every 30 minutes, or every 6 hours when it found none), so the line can take a while to appear for a new account. There is no setting for another host or port.
- Switching replies on uploads Zmail's script and makes it the active one. Switching them off deactivates it and keeps it, with its message, for next time.
- Zmail never changes, deactivates or deletes a script of yours. A ManageSieve server runs one script at a time, so if your own mail filters are the active script, the line says "Your server already runs its own mail filters, and Zmail won't change them", with no Change button: set automatic replies where you manage those filters, such as your provider's webmail. Zmail reads back only its own script.
- A server whose Sieve has no `date` extension can't keep replies to set days: leave the days empty, and switch them off when you are back. The dialog says so if you give one.

The line says plainly when an account can't have them: a server that doesn't offer them (no `VacationResponse`, no ManageSieve on port 4190, or no Sieve `vacation`), and Proton accounts (Proton keeps its own, set in Proton's apps for now). The terminal UI has the same form under Setup → Accounts → Change ([Terminal UI](./tui.md#accounts)).

## Snooze

Snooze hides a conversation until a time you pick, then puts it back in the Inbox, unread ([ADR 0011](./adr/0011-snooze.md)):

- **Snooze…** is in the conversation's action bar, the list's right-click menu, the Message menu and the command palette, and on Secondary+Shift+H (`b` in the Gmail keymap). It offers Later today, Tomorrow morning (08:00), This weekend (Saturday 09:00, Monday to Friday) and Next week (Monday 08:00; left out on a Sunday, when it is Tomorrow morning), each with its time, or a date and time you type (`2026-12-05 09:00`, or a date alone for 08:00), all in your time zone. Undo puts the conversation back.
- The conversation moves to the account's **Snoozed folder** on the server: the server's own (`\Snoozed`, or the `snoozed` role on JMAP) or a folder named Snoozed. An account without one gets a `Snoozed` folder the first time you snooze in it, which needs a connection. Other mail apps see the folder and the mail in it.
- The **Snoozed** view in the sidebar lists snoozed conversations in every account with the time each comes back. **Unsnooze** (its right-click menu, the Message menu, the palette) puts a conversation back in the Inbox now, as it is.
- The time a conversation comes back is kept on this device only. Zmail wakes it while it runs, at the start of each sync and within a minute of its time (at once after the computer wakes from sleep), or when it next starts. On another device the conversation shows in the Snoozed view with "Other device" where the time would be, and waits there until the device that snoozed it wakes it, or you unsnooze it.
- The terminal UI snoozes too: `B` offers the same times, and its Snoozed folder and view say when each conversation comes back ([Snoozing in the terminal UI](./tui.md#snoozing)). Whichever of the two holds the sync lock wakes snoozed conversations.
- Not yet: Proton Mail accounts ("Snooze isn't available for Proton Mail accounts yet.").

## Follow-up reminders

A follow-up reminder brings a conversation back if nobody answers it ([ADR 0011](./adr/0011-snooze.md#follow-up-reminders)):

- **Remind Me If No Reply…** is in the conversation's action bar, the list's right-click menu, the Message menu and the command palette. It has no key of its own. It offers In 2 days and In a week (08:00 that day), each with its time, or a date and time you type, as Snooze… does. The conversation stays where it is, and Undo takes the reminder off.
- A **reply** is a message in the conversation, in any folder but Junk and Drafts, from an address that isn't one of the account's own, newer than the newest message the conversation had when you set the reminder. A reply cancels the reminder without a word, even one that was already on the server but hadn't synced yet.
- When the time comes with no reply, the conversation comes back: its Inbox copy is marked unread, or an archived conversation moves back to the Inbox, unread, as a snoozed one wakes. A conversation that is only in Sent (or another folder) stays where it is. Either way its rows say **No reply yet**, and so does a banner over it in the reader, until a reply arrives or you dismiss it. The conversation keeps its place by date in the list; it does not jump to the top.
- Zmail checks for a reply before it reminds you: a reminder that is due waits until the account has synced since its time, so it fires within a minute of its time while Zmail runs and is online, or after the first sync when Zmail next starts.
- The **Reminders** view in the sidebar (while there are any) lists every conversation with a reminder in every account, waiting ones with the time they come due. **Cancel Reminder** (the right-click menu, the Message menu, the palette, and the reader's banner, where it says Dismiss once one came due) takes a reminder off.
- Reminders are kept on this device only, like a snooze's time: another device knows nothing of them. They work for IMAP, JMAP and Proton Mail accounts. The terminal UI has no reminders yet.

## Privacy mode

For reading mail in a public place or while sharing the screen, privacy mode shows the details of the selected conversation only ([ADR 0010](./adr/0010-privacy-mode.md)):

- **Every other row** of the message list, search results, Drafts and the Outbox shows grey bars instead of its sender, subject and preview, and a plain circle instead of the sender's avatar. Its unread, flag and attachment markers, a failed message's alert, the account's colour and the date stay, so the list can still be read and moved through. The bars' lengths come from the row, not its text, and the text is never drawn underneath them.
- **Only selection reveals a row.** Moving the selection shows the new conversation and hides the one left behind; hovering shows nothing. In a selection of several conversations, only the one the selection moved to last shows.
- **Screen readers** hear a hidden row as "Hidden message", then only its state and date ("Hidden message, unread, flagged, 10:42, has attachments").
- **Notifications** say only "New mail" (or how many messages) and the account, whatever Settings → Mail says; a compose window's title is "New Message" rather than its subject; and new messages suggest no addresses.
- **Turning it on and off:** Ctrl+Shift+P (Cmd+Shift+P on macOS), View → Privacy Mode On/Off and the command palette, the toolbar's switch, or Settings → Privacy → On a shared screen. While it is on, the toolbar shows a highlighted Privacy Mode button.
- **It is remembered:** Zmail starts in privacy mode when it was on when Zmail quit. Settings → Privacy → When Zmail starts → Always On starts in it every time.
- **In the terminal UI** `H` turns it on and off (on every screen but Compose and the account forms), the title bar says PRIVACY, hidden rows show `▒` bars (`#` in ASCII mode), Tab and `Ctrl-T` in Compose offer no addresses, and Setup has "Start in privacy mode" ([Terminal UI](./tui.md#screens-and-keys)). The two frontends share the setting.

The sidebar's folder and label names and the account names are not hidden; hide the sidebar (Ctrl+B, Cmd+B on macOS) as well when they would say too much.

## Sender checks

When your mail server accepts a message, it usually checks the sender with SPF, DKIM and DMARC and writes what it found into the message as an `Authentication-Results` header field (RFC 8601). Zmail reads that field to tell you more about who sent a message (#139):

- **A failed DMARC check** shows a Caution banner, "Sender check failed": your mail server could not confirm that the message is from the domain in its From address. It shows at both sender-warning levels.
- **The checks are evidence.** Whenever a sender-safety banner shows, Show details lists the server's results ("SPF pass, DKIM pass, DMARC fail") and the server that checked. A pass never shows a banner of its own and never hides a warning: a look-alike domain can pass its own checks.
- **Always for this sender** (remote content) applies only to mail your mail server confirms is from that sender's domain: a DMARC pass for it, or, when the domain publishes no DMARC policy, an SPF or DKIM pass for it or a parent domain. Other mail from that address asks each time, and its notice says the sender isn't confirmed. A message has to be confirmed before Always for this sender is offered on it.

Which field Zmail trusts, and why:

- **Only the topmost one.** Your server adds its field at the top of the message when it accepts it. A sender can write fields of their own, but they sit lower down, so Zmail keeps only the topmost field (IMAP and JMAP) and never reads another, even when the topmost one cannot be read.
- **Nothing raises trust without a result.** A missing field, one that does not parse (comments, quoted strings and folded lines are read; anything else unusual rejects the whole field), one longer than 16 KiB or with an unknown version gives no result: no checks are shown and the sender is not confirmed.
- **When the topmost could be the sender's.** A server that adds no field of its own leaves the sender's on top. A forged pass then confirms the sender for Always for this sender, which before sender checks applied to every message from the address anyway; a forged fail only warns about the forger's own mail.
- **Proton Mail** shows no sender checks: its header does not say which results Proton's own servers added, so none is shown rather than one that may not be theirs. Mail synced before this release has none either.
- **Microsoft 365 and Outlook.com** write their field without the server name RFC 8601 requires. Zmail reads it anyway, because which field it trusts depends on its position, not its name; those messages show no "Checked by".

## Trackers

Many newsletters and sales emails carry trackers: remote images whose only job is to be fetched, so the sender learns that you opened the message, when, and from which network. Remote content is blocked until you allow it, so an unloaded tracker tells the sender nothing. When some of a message's remote images look like trackers, its remote-content notice in the reader says how many ("Remote content is blocked in this message to protect your privacy, including 2 images that look like trackers"); it says nothing extra when there are none (#139).

Zmail judges this from the message's HTML alone and never loads anything to decide. An image with a remote address counts when:

- **it is tiny:** every side it gives is at most 2 pixels (in its `width` and `height` or its inline style), or a side is 0. A 600 by 1 divider line or a 1 by 40 spacer is not counted;
- **it is hidden** by its own markup: `display:none` or `visibility:hidden` in its inline style, or the `hidden` attribute;
- **its address is a well-known open-tracking address** of an email service: Mailchimp, Twilio SendGrid, Salesforce Marketing Cloud, Constant Contact, Amazon SES, Mailtrack, Streak or Yesware. Only the address each uses for opens counts, never the same services' ordinary images or links.

Each address counts once, and the rules lean towards missing a tracker rather than accusing an ordinary image. Load remote content still loads every allowed image, trackers included, and the notice then says how many of them looked like trackers. The terminal UI never shows remote images, so it shows no count.

## Unsubscribing

A message from a mailing list usually names a way to leave it in its `List-Unsubscribe` header field (RFC 2369), and many add `List-Unsubscribe-Post` for a one-click request (RFC 8058). When a message has them, the reader shows **Unsubscribe** beside the sender, its More menu has Unsubscribe…, and so do the Message menu and the command palette (for the newest such message of the conversation). In the terminal UI, Message Text says "Mailing list: … (: Unsubscribe)" under the headers, and the `:` palette has Unsubscribe (#138).

Nothing happens until you confirm. The confirmation names the list by its sender's domain, says how the request goes, and shows the address in full:

- **A one-click request** is offered only when the message has `List-Unsubscribe-Post: List-Unsubscribe=One-Click`, an `https:` address, and your mail server confirmed the message is from its sender's domain ([Sender checks](#sender-checks)). RFC 8058 asks for a DKIM signature covering both fields; Zmail does not check DKIM itself and needs the confirmed sender instead. Unsubscribe sends one `POST` of `List-Unsubscribe=One-Click` and shows what the list answered.
- **Otherwise an email:** when the list gives a `mailto:` address, Write Email opens a new message to it (one address, with the subject and body the list asked for, never a Cc or Bcc) from the address the list wrote to. It is sent only when you send it.
- **Otherwise the web page** is shown with Copy Link and the reason no request is sent. Zmail never opens it.
- **A sender your server didn't confirm** gets a caution: unsubscribing from spam tells its sender your address is read, so deleting it may be safer.
- **What is not offered:** `http:` addresses, addresses with a user name or password in them, and a message with two `List-Unsubscribe` or two `List-Unsubscribe-Post` fields (one may have been added by someone else), or a field Zmail can't read whole. Mail synced before this release has no stored list fields, so it offers nothing.
- **Proton Mail** keeps the list's fields, but Zmail has no sender check for Proton mail, so it never sends the one-click request there: it offers the email, or the web page to copy.

The one-click request carries nothing about you beyond what the list's address already holds: no cookies, no credentials, no `Referer`, and the User-Agent `Zmail`, the same for everyone. It goes over HTTPS only, checked with your operating system's certificate store, within 20 seconds, and reads at most 64 KiB of the answer, which is never shown. It never follows a redirect (RFC 8058 says a list must not send one), and it is never sent to an address on your own network: the list's name is looked up once, and when any of its addresses is a loopback, private, link-local or otherwise non-public one, nothing is sent; the connection then goes to the checked addresses only. Zmail does not archive or delete the message afterwards.

When a proxy is set in the environment Zmail runs in (`HTTPS_PROXY` or `ALL_PROXY`, and not for the hosts in `NO_PROXY`), the request goes through it, as Zmail's other connections do, so a network that only lets traffic out through a proxy can still unsubscribe. The proxy then looks the list's name up and connects itself. Zmail still refuses a name that this computer finds on your own network, but it can't see where the proxy connects, so through a proxy the check covers this computer's lookup only. A name this computer can't look up is sent only through a proxy, never directly.

## Sending later

**Send Later…** sits beside Send in the compose window (`Ctrl-Shift-Enter`, `Cmd-Shift-Enter` on macOS; also in the Message menu and the command palette). It asks when the message goes: tomorrow morning (08:00), tomorrow afternoon (13:00), Monday morning (08:00), or a date and time you type (`2026-12-05 09:00`, or a date alone for 08:00 that day), all in your time zone. Then Send's own checks run: a recipient that isn't an address stops it, and a missing subject or attachment asks (#138).

**The message waits on this device, not on your mail server.** It sits in the Outbox, and Zmail sends it at the time you chose only if Zmail is open then. If Zmail is closed (or the computer is off or asleep), the message goes the next time you open Zmail, as soon as it starts. The picker, the Outbox and the confirmation all say so. Whichever Zmail holds the store's sync lock sends it: the desktop app, or `zmail-app tui`.

In the Outbox a scheduled message says when it goes, and offers:

- **Send Now**: it goes as Send sends a message, after the undo-send delay, with Undo.
- **Change Time…**: the same choices, for a new time.
- **Edit**: it comes back as a draft in a compose window, and is not sent.
- **Move to Drafts**: it is not sent, and stays in Drafts.
- **Delete…**: after asking, it is deleted.

Once it has started sending it is an ordinary send, with the Outbox's retries, and can no longer be changed. Undo on the confirmation takes it back as Undo Send does.

Every account type schedules this way, Proton Mail included. Zmail does not yet hand a scheduled message to the server to hold: SMTP `FUTURERELEASE` (RFC 4865) and JMAP's delayed send (`sendAt`, RFC 8621) are left for later, as is Proton's own scheduled send.

In the terminal UI, answer `l` at Send's question (`Ctrl-X`), then pick a preset by number or type a date and time; the Outbox shows when it goes and `D` takes it back ([Terminal UI](./tui.md)). The command line's `outbox` lists its time as `scheduled for`, and `--json` as `send_at`.

## Your own keys in the desktop app

The desktop app reads a keymap file of your own, `keymap.json` in the store's folder, beside the terminal UI's `tui-keymap.json` (see [Where Zmail keeps its data](./install.md#where-zmail-keeps-its-data): `~/.local/share/zmail/keymap.json` on Linux, `~/Library/Application Support/zmail/keymap.json` on macOS, `%APPDATA%\zmail\keymap.json` on Windows, or in `ZMAIL_DATA_DIR`). Zmail reads it when it starts, so restart Zmail after changing it; Settings → Keyboard shows where it is, how many shortcuts it adds and removes, or why it isn't used. The format is the one of the keymaps Zmail ships (`crates/zmail-ui/keymaps/default.json` in the source, Zed's format): a JSON array of sections, each with an optional `context` and `bindings` from keys to actions:

```json
[
  {
    "context": "MessageList || Reader",
    "bindings": { "secondary-r": "zmail::Forward", "secondary-shift-y": "zmail::Reply" }
  },
  { "context": "MessageList && !TextInput", "bindings": { "x": "zmail::Archive" } },
  { "context": "MessageList || Reader", "bindings": { "delete": null, "backspace": null } },
  { "context": "Workspace", "bindings": { "secondary-alt-n": "zmail::NewMessage" } }
]
```

- It is bound after Zmail's own keymaps (and the Gmail keys, if you chose them), so a key you bind in a context wins over Zmail's there. Zmail's other keys keep working.
- Keys as Zed writes them: `secondary-` is Cmd on macOS and Ctrl elsewhere; then `ctrl-`, `alt-`, `shift-`, and a key: a character such as `x` or `/`, `enter`, `escape`, `tab`, `space`, `backspace`, `delete`, `up`, `pageup`, `home`, `f1` to `f24`. `g i` is two keys in turn.
- Actions are Zmail's (`zmail::Archive`; Settings → Keyboard lists what each key does, and `default.json` names them all), and contexts the window's parts: `Workspace` (the whole window), `Sidebar`, `MessageList`, `Reader`, `OutboxDetail`, `ComposeWindow`, `Compose`, `RecipientField`, `AccountSetup`, `CommandPalette`, `SettingsWindow`, `SettingsNav`, `Menu`, `Select`, `Modal` and `TextInput` (any text field), combined with `&&`, `||` and `!`.
- A key without `secondary-`, `ctrl-` or `alt-` (other than Tab, Esc and the function keys) would fire while you type, so it needs `&& !TextInput` in its context, and a pane (`MessageList`, `Reader`, `Sidebar`, …) rather than the whole window, as the Gmail keys have. It can only go to an action that already has a key, so the menus keep showing a chord.
- `null` (or Zed's `zed::NoAction`) removes a key: the example's third section stops Delete and Backspace deleting in the list and the reader, and Delete keeps Ctrl+Backspace (Cmd+Backspace on a Mac). It removes Zmail's binding of that key in the section's context or a narrower one (`MessageList || Reader` covers `(MessageList || Reader) && !TextInput`, the Gmail keys' context, and a section without a context covers them all), and the file's own bindings of it further up; a binding further down the file can give the key to another action. A `null` that removes nothing there is a mistake, and the file isn't used.
- The keys of Quit, Settings… and the command palette stay theirs: you can add other keys for them, but not bind theirs to anything else or remove them. Esc always closes whatever is on top: the file can give Cancel (`zmail::Cancel`) other keys, but can't bind or remove Esc anywhere.
- Every command keeps a key: a file that takes or removes an action's only key (or its only one with `secondary-`, `ctrl-` or `alt-`) must give it another. Otherwise the file isn't used, and the window and Settings → Keyboard say which key and which action, such as "it removes ctrl-r, the only key of zmail::Reply; bind zmail::Reply to another key in the file too".
- The menus and the command palette show your key for an action, and the keyboard shortcut cheat sheet and Settings → Keyboard list it. A key you removed is gone from all of them.
- A file that isn't valid JSON, names an unknown action, context or key, or breaks one of the rules above is ignored as a whole (nothing of it applies): the window says why when it opens, and so does Settings → Keyboard. Zmail always starts.

## Templates

A template is a name, an optional subject and some plain text, the same plain text Zmail composes (#138). Templates are kept in Zmail's encrypted store on this device only: nothing sends them to your mail server, so another computer has its own.

- **Inserting one:** in a message you are writing (new, reply or forward), the Templates button (beside Attach, or the template icon in a compose window's title bar), Message → Insert Template… or Ctrl+Shift+I (Cmd+Shift+I on a Mac) opens a list of them to search by name; Enter or a click inserts one. The command palette also lists each one as "Insert Template: …" while a message in the main window has focus. The text goes in at the cursor, over any selected text, or in place of the message's text when it is empty; the subject is used only when the message has none, so a reply keeps its `Re:` subject. It is one edit, which Undo takes back, and it autosaves like typing.
- **Saving one:** Message → Save as Template…, or Save as Template… at the bottom of the list, asks for a name and a subject (both start as the message's subject without `Re:` or `Fwd:`) and saves the message's text without the message it quotes or forwards and without your signature.
- **Managing them:** Settings → Templates lists them with New Template…, Edit… (the name, which renames it, the subject and the text) and Delete…, which asks first. Two templates can't share a name, whatever the case.
- **No placeholders:** a template's text goes in exactly as written; Zmail fills in nothing, such as the recipient's name.
- **In the terminal UI,** Ctrl-T in the message text lists them and Enter inserts one the same way ([Terminal UI](./tui.md#writing-mail)). Templates are made and changed in the desktop app only.
