# AGENTS.md

Shared instructions for human and AI contributors working in this repository.

## What This Repo Is

Zmail is a Rust desktop email client focused on:

- fast local-first mailbox browsing
- standards-compliant IMAP, SMTP, and JMAP support
- a GPUI-based cross-platform desktop shell for macOS, Linux, and Windows
- security-first rendering and message handling
- large-mailbox performance

The app is organised as a Rust workspace with separate crates for UI, store, sync, protocol adapters, theming, security, and test support.

## Important Files

- `README.md`: project status, downloads and how to check them (checksums and `gh attestation verify`), screenshots, Settings → Mail and the command line in brief, linking to the docs below
- `docs/install.md`: installing, checking downloads, first run, upgrading, SSH and headless use, data directory, runtime platform notes
- `docs/features.md`, `docs/cli.md`, `docs/tui.md` and `docs/search.md`: the feature list and Settings → Mail, the command line, the terminal UI and the search language
- `docs/development.md`: building from source, the live mail harness, build platform notes and the design documents
- `docs/site.md`: the documentation site built from these files with mdBook (`scripts/docs-site/`); a new page must be added to `docs/SUMMARY.md`, its table of contents
- `PLAN.md`: product phases and scope
- `docs/phase5-hardening.md`: current hardening and packaging status
- `docs/upstream/zed.md`: pinned upstream GPUI and Zed context
- `docs/adr/0001-jmap-client-strategy.md`: the first JMAP implementation decision (`jmap-client` behind `zmail-jmap`), superseded by ADR 0008
- `docs/adr/0004-proton-native.md` and `docs/upstream/proton.md`: native Proton Mail decision, upstream pins and ported files
- `docs/upstream/git-pins.md` and `docs/upstream/git-pins.toml`: the git-pinned forks (GPUI, rPGP, proton-srp), what each follows upstream and when it can be dropped
- `docs/adr/0005-store-encryption.md`: encryption of the local store at rest (SQLCipher, encrypted attachment files, the store key in the OS keychain)
- `docs/adr/0006-html-email-renderer.md`: rendering HTML mail (OS web engines behind a renderer boundary, the shared sanitiser and remote-content policy); tracked in #294
- `docs/adr/0007-terminal-ui.md`: a terminal UI as a second frontend (`zmail-tui`, `zmail-app tui`), terminal escape-sequence filtering, one syncing process; Pine/Alpine-style screens, Zellij-style copy and paste
- `docs/adr/0008-own-jmap-client-library.md`: Zmail's own JMAP client library (`crates/jmap-wire`), the four steps that moved `zmail-jmap` onto it from `jmap-client` (finished: `jmap-client` is gone), and what making the library a project of its own still needs; tracked in #132
- `docs/adr/0009-one-tls-trust-policy.md`: one TLS trust policy for every mail connection (IMAP, SMTP, JMAP over HTTPS and WebSocket, OAuth, discovery): the operating system's verifier, in one shared configuration (`zmail_security::tls::client_config`); Proton keeps its pinned one, and `webpki-roots` remains only for remote images and `jmap-wire`'s default; tracked in #471
- `docs/adr/0010-privacy-mode.md`: privacy mode (#501), shared by both frontends: every conversation but the selected one drawn as placeholder bars with no text laid out, announced as hidden, notifications without content, no recipient suggestions; the conservative choices made and the questions left for Rob
- `docs/adr/0012-managesieve-automatic-replies.md`: automatic replies on IMAP accounts (#138) through ManageSieve and a Sieve `vacation` script of Zmail's own: why Zmail writes its own client rather than using `io-managesieve`, the server (IMAP host, port 4190, STARTTLS), the one-script safety rules, the escaping, days, when it is read, and the questions left for Rob
- `docs/adr/0011-snooze.md`: snooze (#138): the conversation moves to the account's Snoozed folder (RFC 9979's `\Snoozed`/`snoozed`, else one named Snoozed, made on the first snooze) through the write-back queue and back to the Inbox, unread, when it wakes; the wake time is kept on the device only (`zmail-store`'s `snoozes`, by remote thread id), woken by the sync lock holder at each sync and on a timer (`zmail-sync`'s `snooze.rs`); why no keyword or server copy of the time; Proton and the terminal UI not yet; follow-up reminders ("remind me if no reply", `zmail-store`'s `follow_ups.rs`, migration 0044), kept on the device the same way, cancelled by a reply from anyone but the account's identities, fired by the same timer once the account has synced since their time: the Inbox copy unread or an archived one back in the Inbox, "No reply yet" on every copy, the Reminders view; the questions left for Rob

## Workspace Overview

- `crates/zmail-app`: app entry point and CLI (the command table and parser in `src/cli.rs`, the text printers in `src/output.rs`, every mail string through `zmail_security::terminal`, and `--json`'s documents in `src/output/json.rs`: their own serde structs, strings as stored with `terminal::is_unsafe` characters as `\u` escapes, #468); `single_instance` hands a second launch's `mailto:` link to the window already open on the same store, and a second launch with no link asks it to come to the front (#457, #640: a Unix domain socket in a private runtime directory with a peer-user check, or a Windows named pipe; one line, a `mailto:` link or `focus`, which an older Zmail refuses, so the launch opens its own window), and the MSI (`wix/main.wxs`) registers Zmail for `mailto:` and in Default apps, checked on pull requests by `scripts/check-windows-msi.ps1`; `wake_events` calls `SyncService::signal_wake` when the operating system says the machine resumed or the network came back, for the window and the terminal UI (#171; Linux only so far: logind's `PrepareForSleep(false)` and NetworkManager's `StateChanged` reaching connected-global on the system bus, through zbus, debounced, on the background runtime; without a system bus, logind or NetworkManager it stops quietly and `zmail-sync`'s clock watchdog remains; `ZMAIL_WAKE_DEBUG=1` logs to stderr; on macOS and Windows the window raises it from GPUI's `App::on_system_wake` instead, `zmail-ui`'s `signal_wake_on_system_wake`, and network changes there would need FFI, which `unsafe_code = "forbid"` rules out)
- `crates/zmail-actions`: the undoable mail actions both frontends use (ADR 0007, section 8): archive, move, delete, flag, read, snooze and unsnooze, and setting and cancelling follow-up reminders (ADR 0011) with an undo stack, plus draft and outbox changes, each a store write with its queued write-back, reporting `MailEvent`s to a plain callback; and `reply`, what a reply, reply-all or forward draft starts with (recipients, following `Reply-To`, and a reply to the user's own message going to its recipients; the identity the message was addressed to; `Re:`/`Fwd:` subject; quoted or forwarded body; `In-Reply-To`/`References`; a forward's attachments), which `MailActions::create_started_draft` turns into a draft; and `templates` (#138), what inserting a template changes in a draft (at the cursor, or in place of an empty body, and the subject only when the draft has none), what Save as Template keeps of one (no quote, no signature, no `Re:`), the form's fields, checks and wording. No GPUI: `zmail-ui`'s `mail_actions.rs` wraps it in an entity whose callback is `cx.emit`, and `zmail-tui` keeps one for the session (triage and undo across screens)
- `crates/zmail-ui`: GPUI shell and views; `open_urls`: `mailto:` links from the system's open-URL event (`Application::on_open_urls`, registered before the app runs) and from `single_instance`, held until the store is unlocked and, with no account yet, until the first account is added and its setup finished (#640, in memory only, `WorkspaceView::mailto_waits`), then a filled compose window each (`WorkspaceView::compose_mailto`, which a `mailto:` link confirmed in the reader uses too); a second launch with no link brings the main window (or the unlock window) to the front with GPUI's `App::activate` and `Window::activate_window`
- `crates/zmail-setup`: adding accounts, shared by both frontends (ADR 0007, section 8): the form's fields, validation and building `NewAccount` with its secret (`form`), provider presets and app password help (`providers`), autodiscovery driven step by step (`discovery`), the connection test before saving (`check`, through `check_sign_in` in `zmail-imap`, `zmail-smtp` and `zmail-jmap`), the OAuth2 browser sign-in step by step with the SSH note (`oauth`), the bring-your-own Google client guide as data (`google`), storing, removing and signing in again (`accounts`), editing a stored account's server settings (`servers`, #469: the manual form filled from the account, tested before saving; the store's `update_account_servers` writes them in one transaction and, for a new host or user name, resets what was synced from the old server, `zmail_store::same_mailbox`), how a JMAP identity that differs from its server is worded and the choices offered (`identities`), automatic replies (`auto_reply`, #138: which accounts can have them, the form's whole days in the user's time zone, validation, the change a save sends, which keeps a day left as it was at the server's exact time and clears a formatted version when the message changes, and the wording of the account's line, the sidebar's notice and the messages; IMAP accounts through their ManageSieve server, `Availability::Undated` for a Sieve server without days and `Availability::OwnFilters` while the user's own Sieve filters are active, `validate_with`), the identity editor's fields, validation, each account kind's rules (a linked JMAP identity's or a Proton address's address is fixed; Proton adds none; JMAP can create, update and delete on the server) and wording (`identity_editor`, #366), and the Proton sign-in state machine with the seam both frontends reach Proton through, the sync service or a test's fake (`proton`: `ProtonSide`, `ProtonSteps`, behind its `proton` feature). No GPUI; `zmail-ui`'s onboarding and Settings → Accounts draw it. Zmail ships no OAuth client ID or secret
- `crates/zmail-store`: local SQLite-backed store, with message templates (`templates.rs`, #138: name, subject and plain-text body, on this device only, names unique without regard to case), identities kept in step with a JMAP server's (`identities.rs`: each identity's server id and the server's values as last seen, so a sync adds new server identities, takes server-only changes, and keeps local edits marked as differing, `zmail_core::identity_sync`; the editor's writes: add, readdress, make primary, the removal rules; a server identity removed from Zmail only is hidden from later syncs until brought back (`hidden_identities`, matched by server id, else address); a Proton resync keeps the user's edits; a draft keeps the identity values it started with), and its advisory locks (`lock.rs`): `<database>.lock` (shared by every open store, exclusive for encrypting and key rotation) and `<database>.sync.lock` (`SyncLock`, ADR 0007: only its holder syncs)
- `crates/zmail-sync`: background runtime and account sync orchestration. Frontends build `SyncService::with_sync_lock`, which syncs only while it holds the store's sync lock, otherwise leaves sync to the holder (`runs_sync()` is false) and takes over when the holder quits. The CLI's commands that sync or send build `SyncService::for_command`, which holds the lock while the command runs or, when another process holds it, never takes it over: `sync`, `index` and `process-outbox` then stop with an error, and `send`, `retry-outbox`, `compose`, `add-imap`/`add-jmap` and `empty-trash` do their store or server part and leave syncing and sending to the holder, unless `--force` (then `SyncService::new`, which always syncs); commands that only read the store never touch the lock. Every sender renews its claim on an outbox job while the send runs (`LocalStore::renew_outbox_claim`), and the sync lock holder settles jobs left in `Sending` whose claim went silent, as a crash or a killed command leaves them (`src/interrupted.rs`, #403): from what the server shows for Proton (the draft's ExternalID) and JMAP (the Sent copy's `$submitpending`/`$submitted` keywords), and at most once for SMTP (failed with `zmail_core::INTERRUPTED_SEND_MESSAGE`, which asks the user to check Sent before retrying). A send that failed without proving the server refused it (a timeout, a dropped connection, a 5xx or 429 on Proton's `SendDraft`) is marked `zmail_core::UnconfirmedSend` and its job `send_unconfirmed` for good, so every later attempt makes the same lookup before sending anything (#405). A send that failed without proving the server refused it (a timeout, a dropped connection, a 5xx or 429 on Proton's `SendDraft`) is marked `zmail_core::UnconfirmedSend` and its job `send_unconfirmed` for good, so every later attempt makes the same lookup before sending anything (#405). Its `unsubscribe` module sends the one-click unsubscribe request (#138, `SyncService::unsubscribe_one_click_and_wait`): a bare `POST` with no cookies, credentials, `Referer` or proxy and a generic User-Agent, over the shared TLS configuration, never following a redirect, with time limits and a capped read of the answer; the host's addresses are looked up once and must all pass `zmail_security::unsubscribe::is_public_address`, and the connection goes to them only. `OneClickOptions` is the test seam (resolver and address rule)
- `crates/zmail-imap`: IMAP adapter, and automatic replies on IMAP accounts (`sieve`, #138, ADR 0012): its own small ManageSieve client (`sieve/managesieve.rs`, RFC 5804: always STARTTLS on the IMAP host's port 4190 with the shared TLS configuration, `PLAIN`, `OAUTHBEARER` or `XOAUTH2`, the script commands with literals both ways), Zmail's one Sieve script `zmail-vacation` (`sieve/script.rs`: a `vacation` action with the subject and message escaped, `currentdate` tests for days, a marker on its first line, and only a script with it read back; fuzzed by `fuzz/fuzz_targets/sieve_vacation.rs`), and the rules (`sieve.rs`: upload and activate only when no script or Zmail's is active, deactivate only Zmail's, never touch the user's own filters, `SieveUpdate::OwnFilters`; no days without `date` and `relational`)
- `crates/jmap-wire`: a JMAP client library (RFC 8620, RFC 8621, RFC 8887) that Zmail is the first user of, not a Zmail crate (ADR 0008): it must not depend on any `zmail-*` crate or name Zmail in its API, and must build and test alone (`cargo test -p jmap-wire`, with `--no-default-features`, and with each feature alone). Layers: the protocol core (`Request` with `using` worked out from its own method calls, `Response`, result references typed by the data type whose ids they resolve to and checked before sending, `Session`, `ProblemDetails`, `MethodError`, `SetError`), typed calls (`Get`, `Set` with `SetOutcome` for what became of each record, `CopyMethod`, `Changes`, `Query` with `Filter` and `Comparator`, `QueryChanges`, `PatchObject`, and `mail`: `Mailbox` with `Mailbox/set`, `Thread`, `Email` with header fields in every parsed form and the body, `NewEmail` and `NewBodyPart` to create one, `EmailUpdate`, the typed patch for keywords and mailboxes that clears with `null` and has no way to write `false`, `EmailImport`, `Identity`, `EmailSubmission`, `VacationResponse` with `VacationResponseUpdate`, its singleton read and updated, never created, `NotCreatable`) beside calls by name (`Request::call_raw`), and `Client` over the `HttpTransport` trait with `Credentials`, a `RedirectPolicy`, a timeout, a response size limit counted after decompression, gzip (the `gzip` feature), `IdBatches` for long id lists, and blob upload and download as whole bodies under a size limit and a timeout of their own (`src/blob.rs`: credentials go to the session's upload and download URLs, redirects from them obey the policy) (`ReqwestTransport` behind the default `reqwest` feature). Push (RFC 8620 section 7, RFC 8887): `StateChange`; the event source (`src/event_source.rs`: `EventStreamParser`, a server-sent events parser that bounds lines and events, `EventSource` for `types`, `closeafter`, `ping` and `Last-Event-ID`, and `Client::event_source`, whose `EventStream` fails when the server is silent for longer than its pings allow; reconnecting is the caller's) over `StreamingTransport`, an optional second trait of a transport that hands a response over as it arrives, with a time for the response to begin and an idle time instead of a total timeout and a size limit (`Client::download_stream` reads a blob the same way); and JMAP over WebSocket (`src/websocket.rs`: the messages as text, the `WebSocketTransport` and `WebSocket` traits, `Client::connect_websocket`, which refuses an unencrypted URL when the session came over HTTPS and never follows a redirect, and `WebSocketConnection`), with `TungsteniteTransport` on `tokio-tungstenite` behind the `tungstenite` feature (off by default; `zmail-jmap` turns it on). `Session::primary_account` is how an account is chosen, per capability; every call takes its account id outright. Records a server returns are lenient (`src/record.rs`): every property optional, a value of another type than the RFC's read as none and kept as JSON, so no object fails to decode. `tests/fixtures/<server>` holds recorded answers (the RFCs' examples, captures from the harness's James, hand-written shapes, and for push StateChange objects, WebSocket messages and an event stream); a new server is a new directory. Written from the RFCs: do not copy code from other JMAP crates into it, as it is to become a project of its own under another licence. Not published (`publish = false`)
- `crates/zmail-jmap`: JMAP adapter and submission support (a send imports its Sent copy marked `$submitpending`, which a successful `EmailSubmission/set` swaps for `$submitted`; a refused submission, `SubmissionRefused`, destroys the copy, and one that cannot be destroyed is left to the next sync's write-back; a retry first settles an earlier attempt by its copies' keywords, `resubmit_outgoing_message`, #406), and identities (`identities.rs`: `Identity/get` for the sync and submission, `Identity/set` update, create and destroy when the user sends an identity up or removes it there), and automatic replies (`auto_reply.rs`, #138: `VacationResponse/get` with each sync, only when the session offers the vacation response capability, and `VacationResponse/set` of what the user changed followed by a `/get` in the same request; `SyncService::set_auto_reply_and_wait` sends one and the store keeps the server's in `account_auto_replies`, `LocalStore::auto_reply`; for IMAP accounts it goes to `zmail_imap::sieve`, which a sync also reads at most every 30 minutes, and the store keeps what the Sieve server allows beside it, `LocalStore::auto_reply_limits`, migration 0045). It is built on `jmap-wire` alone (ADR 0008, #132; `jmap-client` is gone): a sign-in is a `Connection`, a `jmap-wire` client connected through `discovery::session_url` and `ClientBuilder::connect_with` with redirects kept to the session's host, and the account everything happens in, the session's primary account for mail (`mail_account`: sending too, since an `EmailSubmission` names its email and identity by ids of its own account; a session that names no primary account for mail falls back to an account that holds mail, and one with none fails the sign-in). Every JMAP call and every blob goes through it (identities, `EmailSubmission/set`, the reads, `Email/set` updates and destroy, the Sent copy's upload and `Email/import`, attachment downloads), and so does push (`push.rs`: the event source first, with its redirects kept to its own host, then WebSocket push when the event source cannot be opened and the server offers it; `watch_mail_changes` reports `PushEvent`s and how the session ended, and reconnecting, backoff and the wake signal stay in `zmail-sync`). The write-back queue's keyword changes clear with `null` (`EmailUpdate::clear_keyword`), and a move patches the two mailboxes it names, so an email keeps its other mailboxes (labels); deleting to the trash or junk replaces the whole set (RFC 8621 section 4.6), and a server that refuses the patch is sent the same change as the whole set (`move_update`, `move_email`). Text files pin what goes on the wire and what is reported, written while `jmap-client` was still in the tree and kept across the move: `request_shape_tests.rs` every request Zmail builds (`src/request_shapes`), `read_characterisation_tests.rs` what a sync stores for the recorded answers of `crates/jmap-wire/tests/fixtures`, `write_characterisation_tests.rs` what the write-back queue, a send's upload and import and attachment downloads send and report, `push_characterisation_tests.rs` what both push transports send and report against a scripted server, and `sign_in_characterisation_tests.rs` what a failed sign-in says and which account is chosen (`ZMAIL_UPDATE_SNAPSHOTS=1` rewrites the `src/*_characterisation` and `src/request_shapes` files; review the diff). `wording.rs` keeps a server's refusal worded as it always was. `batches.rs`: each `Email/get` asks for at most the session's `maxObjectsInGet` ids (250 at most) and halves the batch on `requestTooLarge` or an answer over the size limit, for limits a server does not advertise (Apache James returns at most 5 emails with their bodies per call, #389)
- `crates/zmail-proton-api`: Proton Mail API client (go-proton-api port; used by `zmail-proton`, which is in the default build)
- `crates/zmail-proton`: Proton Mail sync adapter (Bridge services port), built only with `zmail-sync`'s `proton` feature. `zmail-ui` and `zmail-app` have a `proton` feature too (the Proton Mail provider in onboarding); `zmail-app`'s `proton` feature is on by default (`default = ["proton", "tui"]`, since the store is encrypted at rest, ADR 0005), so release builds include Proton, labelled experimental in onboarding; `--no-default-features` builds without it. CI also builds without it
- `crates/zmail-smtp`: SMTP submission
- `crates/zmail-security`: the TLS client configuration every mail connection shares (`tls::client_config`, ADR 0009: the operating system's verifier through `rustls-platform-verifier`, built once; a reqwest client takes it through `use_preconfigured_tls`, and one built without it would use reqwest's bundled roots), with a throwaway CA for tests behind the dev-only `test-ca` feature (`tls::test_ca`: loopback servers with its certificate, trusted once a test calls `test_ca::trust()`), keychain (account secrets named by their store, `keychain::StoreSecrets`, which the app gets from `LocalStore::account_secrets`; ADR 0005 §3) and rendering safety helpers, including the HTML mail sanitiser (`html`: ammonia allowlist, CSS pass, caps, link side table, remote-content policing, and which remote images look like trackers for the reader's remote-content notice, #139: tiny, hidden by their own markup or at a well-known open-tracking address, judged from the markup in the pre-pass, `html/trackers.rs`, `RemoteResource::tracker`; fuzzed by `fuzz/fuzz_targets/html_trackers.rs`) and its hostile-corpus tests (`tests/hostile_corpus.rs`, fixtures in `tests/fixtures/hostile`), what a sender-safety warning says for both frontends (`sender_warning`: tier, title, sentence, evidence, the Fewer Warnings level; the GUI's reader banner and the TUI draw it), reading `Authentication-Results` (`authentication_results`, RFC 8601, #139: only the topmost field, the receiving server's, is kept by the IMAP and JMAP adapters and none for Proton; Microsoft's field without an authserv-id is read, and never matches a known one; a DMARC fail raises the banner to Caution, a pass only shows as evidence and is what "Always load remote content for this sender" needs; a missing or unreadable field never raises trust; fuzzed by `fuzz/fuzz_targets/authentication_results.rs`), the link rules both frontends' link dialogs share (`links`: which targets open, a `mailto:` keeping only `to`, `cc`, `bcc`, `subject` and `body`, the addresses written in text, and link text that shows another site than its target), `mailto` (`parse_mailto`, RFC 6068 links to draft fields, refusing control characters in addresses; every way a link reaches the composer goes through it), `unsubscribe` (#138: the RFC 2369 `List-Unsubscribe` parser, refusing a value it cannot read whole; what is offered, a one-click request (RFC 8058) only with the exact `List-Unsubscribe-Post`, an `https:` address without credentials and a sender `authentication_results::sender_confirmed`, else an email to one address with no Cc or Bcc, else the web page to copy; the wording both frontends use; and `is_public_address`, which addresses a request may go to; fuzzed by `fuzz/fuzz_targets/list_unsubscribe.rs`; the store keeps the two fields only when a message has one of each, `zmail_core::threading::single_list_header`), and the terminal filter every string from mail goes through before a terminal draws it (`terminal::sanitize`, ADR 0007: controls, ESC and C1 sequences, bidi and zero-width characters) with its own corpus (`tests/terminal_corpus.rs`)
- `crates/zmail-render`: the renderer boundary of ADR 0006: `PreparedMessage` (sanitised HTML or why there is none, text, link table, `cid:` parts, remote content and the user's decision, theme) and `MessageRenderer`
- `crates/zmail-render-web`: the HTML mail web renderer (ADR 0006): a hardened web view per message. macOS: `WKWebView`, embedded through GPUI's native window composition. Windows: a WebView2 composition controller (a DirectComposition visual, with mouse input forwarded from GPUI); without the WebView2 runtime, the text view. Linux: WebKitGTK 4.1, loaded at runtime (`libloading`, never linked; missing, older than 2.52.0 or unable to start its bubblewrap sandbox means the text view, with the reason), on an engine thread of its own; a live GTK window in a native surface per message on X11, pictures of the page with a link map on Wayland. The platform FFI modules `src/platform/macos.rs`, `src/platform/windows.rs` and `src/platform/linux.rs` are the only modules in the workspace allowed `unsafe` (every block justified); every other crate keeps `unsafe_code = "forbid"`. `tests/canary.rs` (the macOS and Windows web renderer CI jobs) and `tests/canary_linux.rs` (Linux CI job: Xvfb and a headless weston on Ubuntu 26.04, the refusal on 24.04) render a hostile corpus and fail on any network request
- `crates/zmail-tui`: the terminal UI of ADR 0007, `zmail-app tui` behind `zmail-app`'s `tui` feature (on by default): Pine/Alpine screens on ratatui and crossterm, Zellij-style copy and paste, triage through `zmail-actions` (`src/triage.rs`; snooze with the GUI's presets, parser and Snoozed view in `src/snooze.rs`), Pico-style compose on `ratatui-textarea` (`src/compose.rs`: drafts, reply and forward through `zmail_actions::reply`, a `mailto:` link chosen in Message Text through `zmail_security::mailto` (`compose_mailto`, #640: never handed to the system's mail app), attachments with `src/paths.rs`, send with undo-send through `SyncService::queue_draft_and_send_after`; the opt-in external editor in `src/editor.rs`, off by default, its temporary file in a fresh 0700 folder overwritten and removed when the editor exits) and the Outbox and postponed messages (`src/outbox.rs`), the user keymap file (`src/keymap.rs`: `tui-keymap.json` in the data directory, the GUI keymap's JSON format with a `context` per screen, `null` to unbind, ignored whole and reported when invalid; the bar, Main Menu, Help and palette show the user's keys), the `:` command palette over the screen's command-bar entries (`src/palette.rs`, matched with `zmail_core::fuzzy`, the GUI palette's matcher), sender-safety warnings in Message Text with the GUI's wording (`zmail_security::sender_warning`) and `X` Looks safe (`src/warnings.rs`), Unsubscribe in Message Text (`src/unsubscribe.rs`, #138: in the palette, no key of its own; asks with the GUI's words, then the one-click request through the sync service, the email on the Compose screen, or a web page's address copied), saving attachments from Message Text (`src/attachments.rs`: the Attachment Index on `V`, save one with Tab completion, asked before replacing a file, or all into a folder, through `AttachmentBlob::save_to`; never opened or launched), and Setup → Accounts (`src/accounts.rs`, drawn in `src/view/accounts.rs`: the accounts list, with the sync details of the account under the cursor (status, the last report, last synced and tried, failures, the last error, and for Proton how much older mail is still to fetch and, while it arrives, what the last stretch of it cost: time, write, download rate, requests, rate limiting and retry waits, from the checkpoint's `StretchCost`, counted by `zmail_proton_api::tally`, #478; `zmail_setup::accounts::backfill`), and Add, Change (with its server settings, Add's servers step on the account through `zmail_setup::servers`; and the account's identities: update the server or use the server's for one that differs from its JMAP server; and the identity editor of `src/identities.rs`, drawn in `src/view/identities.rs`: edit, add, remove after asking and make primary, a labelled form with `^X` to save and the signature in `ratatui-textarea`, through `zmail_setup::identity_editor`; and Automatic replies, the form of `src/auto_reply.rs` drawn in `src/view/auto_reply.rs`, through `zmail_setup::auto_reply`, #138) and Delete, Add step by step through `zmail-setup`, with discovery progress, the connection test, OAuth through the browser with the SSH note, and Proton's sign-in, to add an account or, from Change, to sign in to one again in place of its old session through `zmail_setup::proton::ProtonSide`, behind `zmail-tui`'s `proton` feature, which `zmail-app`'s turns on). It never depends on GPUI, `zmail-ui` or `zmail-render-web`; every string from mail goes through `zmail_security::terminal::sanitize`. `ratatui` `TestBackend` snapshots of each screen at 80x24 and 160x48 live in `src/snapshots` (`ZMAIL_UPDATE_SNAPSHOTS=1 cargo test -p zmail-tui` rewrites them; review the diff), the documentation's colour screenshots of some of those screens are rendered from the same test terminal by `scripts/capture-tui-screenshots.sh` (`src/tests/screenshot.rs`, docs/site.md), and `zmail-app launch-tui-fixture [VIEW]` runs it on the GUI fixture's synthetic mail
- `crates/zmail-theme`: Zed theme compatibility layer
- `crates/zmail-test-support`: synthetic data, the live mail harness and the Proton API harness

## Repo Expectations For Agents

- Keep the local-first design intact. The UI should read local state, not remote state.
- Preserve the modular boundary between UI, store, sync, and protocol crates.
- Treat IMAP and JMAP as first-class supported protocols.
- Keep security defaults strict. Do not weaken TLS, remote-content blocking, or message sanitization casually.
- Release packaging ships platform archives plus native installers (Linux `.deb`, macOS DMG, Windows MSI); macOS releases are Developer ID signed and notarised when the org-wide Apple credentials (`APPLE_CERTIFICATE_BASE64` and friends, shared with the other UnicornOps macOS apps) are present, otherwise ad-hoc signed. Do not describe Windows code signing or `.deb` signing as complete.

## Commands

Core verification:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

UI view tests use GPUI's test platform (`#[gpui::test]` with `TestAppContext` /
`VisualTestContext`, from the `test-support` feature in `zmail-ui`'s
dev-dependencies). They run headless with no display server; on Linux they only
need the build packages below. `crates/zmail-ui/src/view_tests.rs` opens the real
`WorkspaceView` over an ephemeral store, and
`crates/zmail-ui/src/components/text_input/tests.rs` drives a single component.

Release build:

```bash
cargo build -p zmail-app --release --locked
```

Live protocol harness:

```bash
scripts/mail-harness.sh up
cargo test -p zmail-test-support --test live_mail_harness -- --ignored --nocapture
cargo test -p zmail-test-support --test live_jmap_harness -- --ignored --nocapture
cargo test -p zmail-test-support --test live_tui_send -- --ignored --nocapture
cargo test -p zmail-test-support --test live_tui_setup -- --ignored --nocapture
scripts/mail-harness.sh down
```

Proton API harness (go-proton-api's fake server, `docker/proton-harness`):

```bash
scripts/proton-harness.sh up      # build, start, wait, seed; state in target/proton-harness
cargo test -p zmail-test-support --test live_proton_harness -- --ignored --nocapture
cargo test -p zmail-test-support --test live_proton_api -- --ignored --nocapture
cargo test -p zmail-test-support --test live_proton_sync -- --ignored --nocapture
scripts/proton-harness.sh down
```

The live tests start the harness themselves through
`zmail_test_support::ProtonHarness`, which runs the script; `up` is only needed
to poke the API by hand (`scripts/proton-harness.sh env` prints
`PROTON_HARNESS_URL`, `PROTON_HARNESS_CA_PEM` and the seeded account). It
serves the API on `https://127.0.0.1:18443` with a certificate from a throwaway
CA made on every `up`; clients trust that CA only through `zmail-proton-api`'s
test-only `test-harness` feature, never in release builds. The image is built
locally from the pinned go-proton-api commit (CI builds it in the quality job);
where Docker is unavailable, `PROTON_HARNESS_MODE=native` builds and runs the
same pin with a local Go 1.26 toolchain. A front in the same binary adds a
control API on `http://127.0.0.1:18081` (`ProtonHarness::create_user`,
`sent`, `arm_fault`): users with TOTP, two-password mode or human
verification, the packages each send carried, and injected errors or dropped
connections. See `docker/proton-harness/README.md`.

Harness image pulls: the script pre-pulls the three Docker Hub images with
retries, and logs in with `DOCKERHUB_USERNAME`/`DOCKERHUB_TOKEN` when those
environment variables (repository secrets in CI) are configured, so pulls use
a personal quota instead of the shared anonymous one that exhausts on busy
GitHub runner pools (issue #88). Without credentials the pulls stay anonymous
and simply retry.

UI screenshot matrix (Linux, needs Xvfb, openbox, xdotool, ImageMagick and Mesa's lavapipe Vulkan driver, `mesa-vulkan-drivers`):

```bash
cargo build -p zmail-app --release --locked
xvfb-run -a --server-args="-screen 0 2560x1440x24" \
  scripts/capture-release-screenshot.sh --matrix artifacts/ui-screenshots
```

Each PNG is one UI state (the first-run welcome, inbox, reader, compose, the Add Account window, the onboarding steps) in dark and light, plus the inbox and reader at the layout breakpoints (720, 900 and 1920px), the sidebar overlay at 900px, and three accounts with nested folders on the Unified Inbox, each Settings window section, and the window that unlocks the encrypted store (encrypting an older store, a locked keychain, a lost key, an unencrypted store in its place); `--list` prints the names and extra arguments capture only those. Each state is a `zmail-app launch-ui-fixture VIEW [dark|light]` launch: an in-memory store seeded with synthetic mail (`crates/zmail-app/src/ui_fixture.rs`), no sync, and the window opened on that view through `zmail_ui::InitialView`. CI runs it on pull requests that touch the UI, theme, assets, the capture scripts or the CI workflow, and uploads the images as the `ui-screenshots` artefact of the CI run. Add new UI states to the fixture and the `MATRIX` list in the script.

On Linux, CI's "Web renderer (Linux)" job runs `scripts/capture-linux-web-screenshots.sh` under Xvfb and openbox on Ubuntu 26.04: the same fixture states with HTML mail in a live WebKitGTK view, plus the wheel over a page, a link click and a selection copied with Ctrl-C (driven by xdotool; the clipboard is saved as `reader-html-copy.txt`), uploaded as the `linux-web-screenshots` artefact. With `--wayland` it runs the same states on Wayland, under weston's kiosk shell in a window on Xvfb (so xdotool still drives it), where pages are pictures; those PNGs are in the artefact's `wayland` folder with a `-wayland` suffix.

On macOS, CI's "Web renderer (macOS)" job also runs `scripts/capture-macos-web-screenshots.sh`: the `reader-html`, `reader-html-menu`, `reader-html-scrolled` and `reader-link-warning` fixture states, with HTML mail in the web renderer, captured with `screencapture`, plus three interactions driven by posted events (`scripts/macos-ui-events.swift`: the wheel over a page, a link click, a selection copied with Command-C, with the clipboard saved as `reader-html-copy.txt`), uploaded as the `macos-web-screenshots` artefact (each PNG with the launch's `ZMAIL_WEB_DEBUG` log).

On Windows, CI's "Web renderer (Windows)" job runs the canary (`scripts/run-windows-canary.ps1`) on the runner image's WebView2 runtime, updates the runtime to the latest with Microsoft's Evergreen bootstrapper (`scripts/update-webview2-runtime.ps1`, which logs the version before and after) and runs the canary again, so CI always tests the runtime users get with Edge. It then runs `scripts/capture-windows-web-screenshots.ps1`: the same fixture states with HTML mail in WebView2, captured from the screen, plus the same three interactions and a switch to another conversation, driven by synthesised input relative to the window (the clipboard saved as `reader-html-copy.txt`), uploaded as the `windows-web-screenshots` artefact (each PNG with its `ZMAIL_WEB_DEBUG` log and the window's screen rectangle).

Dependency policy:

```bash
cargo deny check licenses advisories bans sources
cargo audit
```

Documentation site (`docs/site.md`; x86-64 Linux, needs the release tags):

```bash
scripts/docs-site/install-tools.sh target/docs-tools   # pinned mdBook and lychee
PATH="$PWD/target/docs-tools:$PATH" scripts/docs-site/build-site.sh target/docs-site
python3 -I scripts/docs-site/test_stage.py
```

`build-site.sh` builds the latest release at `/` and the working tree at `/dev/`, and fails on any mdBook warning, broken link or anchor between pages, or resource loaded from another origin. CI's Docs Site workflow runs the same on every pull request. Every image in `docs/images` is a screenshot named after a UI screenshot matrix state (`scripts/docs-site/capture-screenshots.sh --check` checks it): each release captures them and `/` uses the release's copies (`docs/site.md`, Screenshots).

Dependabot (`.github/dependabot.yml`) opens weekly update pull requests for Cargo (`fix(deps)`, minor and patch grouped) and GitHub Actions (`ci(deps)`), plus security updates for Dependabot alerts. It skips the GPUI pin and the `pgp` and `proton-srp` forks; move those by hand. The weekly `git-pins` workflow (`scripts/check-git-pins.py`) watches those instead: it keeps one issue up to date with each pin's upstream pull request (open, merged, closed, head moved), the latest upstream release and any RustSec advisory for the crate names. Every git dependency in `[workspace.dependencies]` needs a `[[pin]]` in `docs/upstream/git-pins.toml`; `scripts/test-check-git-pins.sh` (CI's quality job) checks that and the script, offline. The fuzz crate's own lockfile gets one grouped `test(deps)` pull request a month.

Fuzzing (nightly, `cargo install cargo-fuzz`; see `fuzz/README.md` for the SIMD tiers and findings):

```bash
cd fuzz && cargo +nightly fuzz run -O -a zmail_parse corpus/zmail_parse -- -runs=0
```

`fuzz/` is a cargo-fuzz crate outside the workspace with its own `Cargo.lock`: `zmail_parse` drives `zmail_imap::hydrated_body_from_rfc822` and mail-parser on hostile mail, `encodify_decoders` the decoders below it, `authentication_results` the `Authentication-Results` reader, `html_trackers` the HTML sanitiser's tracker count, `list_unsubscribe` the `List-Unsubscribe` reader and what is offered to unsubscribe, and `sieve_vacation` Zmail's Sieve vacation script (escaping and reading back). The `Fuzz` workflow (`.github/workflows/fuzz.yml`) builds them, replays `fuzz/corpus` and fuzzes for five minutes when `fuzz/`, zmail-imap, zmail-core, zmail-security or the mail-parser, encodify or simdutf8 versions change, and weekly.

Linux CI packages:

```bash
sudo apt-get update && sudo apt-get install -y pkg-config libdbus-1-dev libasound2-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libfontconfig1-dev libfreetype6-dev
```

The Linux web renderer needs only the runtime package `libwebkit2gtk-4.1-0` (it brings `bubblewrap` and `xdg-dbus-proxy`), never `-dev` headers; CI's "Web renderer (Linux)" job adds it with `xvfb` and `weston`, and for its screenshots openbox, xdotool, xclip, ImageMagick and Mesa's Vulkan drivers. Its sandbox needs unprivileged user namespaces, so it cannot run in an unprivileged container (the engine then refuses, by design: there is no unsandboxed mode) and Ubuntu 24.04 refuses it without an AppArmor profile for Zmail: the `.deb` installs `crates/zmail-app/packaging/apparmor/zmail` as `/etc/apparmor.d/zmail` and loads it in `postinst` (unloads it in `postrm`) (`crates/zmail-app/packaging/debian`), and CI's Ubuntu 24.04 job checks that profile lets the canary's sandbox start.

macOS note:

- GPUI may need the Metal toolchain installed with `xcodebuild -downloadComponent MetalToolchain`.

GPUI pin:

- GPUI is a git dependency pinned to a Zed stable release tag (`tag = "vX.Y.Z"` on the `gpui` and `gpui_platform` lines of `Cargo.toml`), not the crates.io `gpui` crate. Keep both lines on the same tag.
- Current deviation: for the web renderer (ADR 0006) both lines pin the last head of Zed PR #62379 (native window composition, closed unmerged) by `rev` on the `huacnlee/zed` fork, until upstream GPUI (Zed, or the standalone `zed-industries/gpui` repository once it has code) offers native window composition; see "Deviation From ADR 0003" in `docs/upstream/zed.md`. Keep both lines on the same commit.
- The weekly `zed-upstream` workflow (`scripts/bump-zed-gpui.sh`) opens a `chore(deps): bump Zed GPUI to vX.Y.Z` pull request when Zed ships a newer stable release; see `docs/upstream/zed.md` for manual bumps.
- Start the app with `gpui_platform::application()`. Do not use `Application::new_inaccessible`, which disables AccessKit screen-reader support.

Proton upstream:

- Native Proton support ports Proton Mail Bridge and go-proton-api at the commits pinned between the `proton-pin` markers in `docs/upstream/proton.md`; `docs/upstream/proton-ports.toml` lists each ported upstream file and its zmail counterpart. Add an entry whenever you port a file.
- The weekly `proton-upstream` workflow (`scripts/check-proton-upstream.sh`) opens or updates one issue listing the ported files that changed upstream since the pins, with diff links, and any change to Bridge's SPKI pins. It never opens pull requests. `scripts/test-check-proton-upstream.sh` checks the script offline against `scripts/fixtures/proton-upstream`.

## Commit Policy

Conventional Commits must always be used.

Use formats like:

- `feat: add account sync retry handling`
- `fix: handle empty JMAP message body values`
- `docs: clarify packaging status`
- `ci: add Linux font dependencies`

Do not create non-conventional commit messages in this repository.

## Related Agent Files

- [`CLAUDE.md`](./CLAUDE.md)
- [`.github/copilot-instructions.md`](./.github/copilot-instructions.md)

Those files should stay aligned with this document and point back here instead of drifting into separate instruction sets.
