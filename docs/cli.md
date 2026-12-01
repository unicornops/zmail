# The command line

`zmail-app` with no command opens the desktop app. With a command, it works on the same store and accounts as the desktop app and the [terminal UI](./tui.md) (`zmail-app tui`), and needs the same system keychain (see [Installing Zmail](./install.md#first-run)). The desktop app and the terminal UI add accounts themselves; the commands are for scripts, quick checks and machines without a window.

From a source checkout, put `cargo run -p zmail-app --` in front of a command: `cargo run -p zmail-app -- list-accounts`. With no command, `cargo run -p zmail-app` launches the desktop client.

## Help and usage errors

`zmail-app --help` (or `-h`) lists every command; `--help` after a command shows that command's arguments and options instead of running it, so `zmail-app rotate-key --help` never rotates anything. `zmail-app help move` does the same. `zmail-app --version` (or `-V`) prints the version.

Zmail never runs a command it does not fully understand. An unknown command or option, a missing argument or one too many is a usage error: Zmail prints what was wrong and the command's usage, runs nothing and exits with status 2. Any other failure exits with status 1. `--` ends the options, so every word after it is an argument (a search word that starts with `--`, for example).

```console
$ zmail-app move 42
error: move needs MAILBOX
Usage: zmail-app move THREAD MAILBOX
Run `zmail-app move --help` for more.
$ echo $?
2
```

The help of Zmail 0.44.1, `zmail-app --help`:

```text
Zmail 0.44.1: email on the desktop and in the terminal.

Usage: zmail-app [COMMAND] [ARGUMENTS] [OPTIONS]
With no command, zmail-app opens the desktop app.

Reading and triage:
  tui                         Read and write mail in the terminal
  sync [all|ACCOUNT]          Sync every account, or one
  mailboxes ACCOUNT           List an account's mailboxes and their ids
  search ACCOUNT QUERY...     Search an account's mail
  index ACCOUNT               Fetch and index message bodies for search
  read THREAD                 Print a conversation
  attachments THREAD          List a conversation's attachments
  save-attachment ATTACHMENT [DIRECTORY]
                              Save an attachment into a folder
  flag THREAD                 Flag a conversation
  unflag THREAD               Remove a conversation's flag
  mark-read THREAD            Mark a conversation read
  mark-unread THREAD          Mark a conversation unread
  move THREAD MAILBOX         Move a conversation to another mailbox
  archive THREAD              Move a conversation to the Archive
  delete THREAD               Move a conversation to the Trash

Writing and sending:
  compose ACCOUNT [IDENTITY]  Write a draft at prompts, then send it or keep it
  drafts [ACCOUNT]            List drafts
  draft DRAFT                 Print a draft
  attach DRAFT PATH           Attach a file to a draft
  detach ATTACHMENT           Remove an attachment from a draft
  send DRAFT                  Send a draft
  outbox [ACCOUNT]            List the outbox's jobs
  retry-outbox JOB            Try a failed outbox job again
  process-outbox [ACCOUNT]    Send what is due in the outbox now
  mailto URL                  Open the window on a draft from a mailto: link

Accounts:
  list-accounts               List accounts
  add-imap                    Add an IMAP account at prompts, and sync it
  add-jmap                    Add a JMAP account at prompts, and sync it
  cache-budget ACCOUNT [MIB|unlimited]
                              Set or remove an account's disk budget for mail
  empty-trash ACCOUNT         Delete everything in an account's Trash for good
  dead-ops [ACCOUNT]          List changes the server kept refusing
  retry-op OPERATION          Queue a refused change again
  discard-op OPERATION        Drop a refused change
  export-account ACCOUNT PATH
                              Write an account's stored mail to an mbox file

The mail store:
  backup [DIRECTORY]          Back up the mail store, keeping the 10 newest
  rotate-key                  Re-encrypt the store (quit Zmail first)
  reset-store                 Start over when the store's key is lost

Fixtures and development:
  launch-ui-fixture VIEW [dark|light|system] [TEXT_SIZE]
                              Open the window on synthetic mail in one UI state
  launch-tui-fixture [VIEW]   Open the terminal UI on synthetic mail
  launch-imap-fixture ENDPOINT USERNAME EMAIL
                              Open the window on a test IMAP server, in memory

Options:
  -h, --help                  Show this help, or after a command, its help
  -V, --version               Show the version

Only one Zmail process syncs a store at a time. While the desktop app or
`zmail-app tui` syncs it, sync, index and process-outbox stop with an error,
and send, retry-outbox, compose, add-imap, add-jmap and empty-trash do their
part and leave the syncing and sending to that Zmail. --force runs them
here anyway, beside it.

--json prints one JSON document for scripts, and an error as JSON on
standard error. The commands that take it: mailboxes, search, read,
attachments, drafts, draft, outbox, list-accounts, dead-ops. Its format is
unstable while Zmail is alpha.
```

## JSON for scripts

> **Unstable while Zmail is alpha.** Fields may still be added, renamed or removed between releases.

`--json` makes the commands that list or print what the store holds print one JSON document instead of text: `list-accounts`, `mailboxes`, `search`, `read`, `attachments`, `drafts`, `draft`, `outbox` and `dead-ops`. `zmail-app COMMAND --help` lists it for each of them. Any other command refuses it as a usage error (exit status 2).

```bash
zmail-app list-accounts --json | jq '.[] | {id, display_name}'
zmail-app search 1 invoice --json | jq '.hits[].thread_id'
zmail-app read 42 --json | jq -r '.messages[].body'
```

- **One document a run**, followed by a newline: an array for a list (`[]` when there is nothing to list), an object for `search`, `read` and `draft`. The sentences the text output prints, such as "No drafts found.", are left out.
- **Indented on a terminal, one line otherwise.** When standard output is a terminal the document is indented by two spaces, for reading; into a pipe or a file it is on one line. The fields and values are the same either way.
- **Fields** are snake_case. Ids and counts are numbers; times are strings, as stored; a value that can be missing is `null`, never left out. Releases may add fields, so a script should ignore any it does not know.
- **Strings are as stored**, not filtered as the text output is: a subject is the one the server sent. Every control character, and every character a terminal hides text with (a right-to-left override, a zero-width space), is written as a `\u` escape, so the document itself is safe to print to a terminal. A string decoded from it is not: filter it before printing it raw.
- **Errors** keep their exit status (1) and print `{"error": "…"}` on standard error, with the error's whole chain in one string (indented when standard error is a terminal). A usage error is still text, with status 2. Notes that are not errors, such as the one when the store is first encrypted, still go to standard error as text.

What each command prints:

| Command | Document | Fields |
| --- | --- | --- |
| `list-accounts` | array of accounts | `id`, `display_name`, `protocol` (`imap`, `jmap` or `proton`), `endpoint`, `username`, `identity_count`, `identities` (an array of `id`, as `compose ACCOUNT IDENTITY` takes it, `display_name`, `email_address`, `reply_to` (the `Reply-To` mail from the identity carries, or `null`) and `is_primary`), `sync`: an object of `phase` (`idle`, `connecting`, `discovering`, `syncing`, `backoff` or `failed`), `detail`, `last_attempt_at`, `last_success_at`, `last_error_at`, `last_error_message` and `failure_count` |
| `mailboxes ACCOUNT` | array of mailboxes | `id`, `account_id`, `name` (the full path, as `move` takes it), `role` (`inbox`, `drafts`, `sent`, `archive`, `junk`, `trash` or `null`), `delimiter` (the hierarchy delimiter, such as `/` or `.`, or `null` for a flat namespace), `parent` (the parent mailbox's full path, or `null` at the top; the parent may be one that holds no mail and is not listed), `total_threads`, `unread_threads` |
| `search ACCOUNT QUERY...` | object | `account_id`, `query`, `needs_server` (whether the local index alone may miss mail for the query), `server_search` (`null`, or the `hits`, `fetched_by_sync` and `unresolved` counts of a server search that ran), `hits`: an array of `thread_id`, `account_id`, `mailbox_id`, `mailbox_name`, `subject`, `latest_sender`, `participants`, `preview`, `unread_count`, `is_flagged`, `has_attachments`, `latest_message_at`, `from_server` |
| `read THREAD` | object | `id`, `mailbox_id`, `mailbox_name`, `subject`, `participants`, `message_count`, `unread_count`, `is_flagged`, `has_attachments`, `has_remote_content`, `messages`: an array, oldest first, of `id`, `sender`, `reply_to`, `recipients` (the To recipients), `cc` (the Cc recipients, written the same way; empty for none), `subject`, `received_at`, `is_read`, `is_flagged`, `has_remote_content`, `render_mode` (`plain_text`, `sanitized_html` or `preview_only`), `body` (the text `read` prints), `links` (for an HTML body, where each run of link text in `body` points: an array of `text` and `target`; `[]` for plain text, whose links are the addresses written in it), `headers` (an object of `captured`, whether the headers were read from the message itself, `false` for mail stored before Zmail kept them until it is fetched again; `message_id`, the `Message-ID` without angle brackets, or `null`; `in_reply_to` and `references`, arrays of Message-IDs, oldest first; `delivered_to`, the addresses in `Delivered-To` and `X-Original-To`, which may be an alias the To and Cc headers do not name) and `attachments` (`id`, `filename`, `content_type`, `size_bytes`) |
| `attachments THREAD` | array of attachments | `id`, `message_id`, `filename`, `content_type`, `size_bytes` |
| `drafts [ACCOUNT]` | array of drafts | `id`, `account_id`, `identity_id`, `identity_name`, `state` (`editing`, `queued`, `sending`, `sent` or `failed`), `subject`, `recipient_summary`, `attachment_count`, `updated_at` |
| `draft DRAFT` | object | `id`, `account_id`, `identity_id`, `identity_name`, `identity_email`, `identity_reply_to` (the identity's `Reply-To` as the draft keeps it, or `null`), `state`, `to`, `cc`, `bcc` (arrays of addresses), `subject`, `body`, `updated_at`, `queued_at`, `sent_at`, `last_error_message`, `message_id` (the `Message-ID` it is sent with, once its first send gave it one, otherwise `null`), `reply_action` (`reply`, `reply_all`, `forward`, or `null` for a new message), `in_reply_to` (the answered message's Message-ID, or `null`), `references` (an array of Message-IDs, oldest first), `attachments` (`id`, `filename`, `content_type`, `size_bytes`) |
| `outbox [ACCOUNT]` | array of jobs | `id`, `draft_id`, `account_id`, `state` (`queued`, `sending`, `retrying`, `sent` or `failed`), `attempt_count`, `next_attempt_at`, `last_error_message`, `send_at` (when Send Later scheduled it, while it waits for that time; otherwise `null`) |
| `dead-ops [ACCOUNT]` | array of refused changes | `id` (as `retry-op` and `discard-op` take it), `account_id`, `kind` (`mark_read`, `mark_unread`, `set_flagged`, `clear_flagged`, `move` or `destroy`), `remote_id`, `source_mailbox`, `target_mailbox`, `attempts`, `last_error` |

## Accounts

Add and sync an account from the command line:

```bash
zmail-app add-imap
zmail-app add-jmap
```

Both ask for the account's details at prompts and check each answer as it is given. Before anything is stored, Zmail tests the sign-in on the incoming server (IMAP, or the JMAP session) and on the outgoing one (SMTP), as the desktop app and the terminal UI do; if either fails it says why and adds nothing. When the server refused a password and the servers or the address are Google's, iCloud's, Fastmail's or Microsoft 365's, it also says what that provider needs: an app password, or OAuth2 for Microsoft 365. Then it stores the account, with its password or token in the system keychain, and runs the first sync.

An IMAP endpoint is `imaps://host:993` (TLS), `imap+starttls://host:143` (STARTTLS, which stops rather than carry on unencrypted) or `imap://host:143` (no encryption).

A server without TLS (`imap://`, `http://` for JMAP, or SMTP security `plain`) is refused unless it is on this machine (loopback) or `--allow-cleartext` is given:

```bash
zmail-app add-imap --allow-cleartext     # e.g. a test server on your network
```

Inspect configured accounts or trigger sync:

```bash
zmail-app list-accounts
zmail-app sync all
zmail-app sync 1
```

`cache-budget`, `dead-ops`, `retry-op`, `discard-op` and `export-account` are listed in the help above; `zmail-app COMMAND --help` says more about each.

## One Zmail syncs at a time

Only one Zmail process syncs a store at a time (see [Terminal UI](./tui.md#one-zmail-syncs-a-store)). While the desktop app or `zmail-app tui` syncs it, `sync`, `index` and `process-outbox` say so and exit with an error, and `send`, `retry-outbox`, `compose`, `add-imap`, `add-jmap` and `empty-trash` do their part (queue the message, store the account, empty the Trash on the server) and leave the syncing and sending to that Zmail, which does it within seconds. `--force` runs them here anyway, beside it. Commands that only read the store, such as `list-accounts`, `search` and `read`, work regardless; `search --server` asks the server too, and leaves fetching what it finds to the Zmail that syncs.

## Reading and triage

Search or operate on locally mirrored mail:

```bash
zmail-app search 1 incident
zmail-app read 42
zmail-app flag 42
zmail-app mark-read 42
zmail-app mailboxes 1
zmail-app move 42 7
zmail-app move 42 archive
zmail-app move 42 "Old projects"
zmail-app archive 42
zmail-app delete 42
```

- `mailboxes ACCOUNT` lists an account's mailboxes with their ids, roles and conversation counts. `move` takes a mailbox of the conversation's account by its id, its role (`inbox`, `drafts`, `sent`, `archive`, `junk` or `trash`) or its name (exactly, or else ignoring case), as `mailboxes` lists them.
- `delete` moves a conversation to the Trash. A conversation already in the Trash, or in an account with no Trash, is deleted for good instead: that asks first in a terminal, and elsewhere (a script, a pipe) it needs `--yes`.
- `empty-trash ACCOUNT` expunges everything in the account's Trash on the server, which can't be undone. It asks first too, or takes `--yes`:

  ```bash
  zmail-app empty-trash 1 --yes
  ```

- `attachments THREAD` lists a conversation's attachments and `save-attachment ATTACHMENT [DIRECTORY]` saves one into a folder (the current one by default). It never replaces a file of the same name unless `--overwrite` is given:

  ```bash
  zmail-app save-attachment 12 ~/Downloads --overwrite
  ```

Searches use the same language as the app (`from:`, `has:attachment`, `after:30d` and so on); see [Searching mail](./search.md):

```bash
zmail-app search 1 'from:alice "budget review" -in:junk after:30d'
zmail-app search --server 1 invoice      # also ask the server about mail not indexed yet
zmail-app index 1                        # one indexing pass, in the foreground
```

## Writing and sending

`compose ACCOUNT [IDENTITY]` writes a draft at prompts and then sends it or keeps it. `drafts`, `draft`, `attach`, `detach` and `send` work on drafts by id, and `outbox`, `retry-outbox` and `process-outbox` on the outbox. `mailto URL` opens the desktop app on a new draft from a `mailto:` link; the system's mail link handler runs `zmail-app mailto:...` with the whole link. When a Zmail window is already open on the same store, the link goes to it (a compose window opens there) and the command exits; otherwise the window starts, and the compose window opens once the store is unlocked. See [Make Zmail your mail app](./install.md#make-zmail-your-mail-app).

## The mail store

`backup [DIRECTORY]` backs up the encrypted store (to `backups` beside the store by default, keeping the 10 newest; backups are encrypted with the store's key). `rotate-key` re-encrypts the store with a new key (quit Zmail first; backups made with the old key no longer open). `reset-store` starts over when the store's key is lost: it moves the unreadable store aside, and refuses while the store still unlocks. See [ADR 0005](./adr/0005-store-encryption.md) and [Where Zmail keeps its data](./install.md#where-zmail-keeps-its-data).

## Fixtures and development

These open Zmail on synthetic or test mail, with nothing saved; see [Development](./development.md).

- `launch-ui-fixture VIEW [dark|light|system] [TEXT_SIZE]` opens the window on one UI state, for the [screenshot matrix](./development.md#ui-screenshots).
- `launch-tui-fixture [VIEW]` runs the terminal UI on the same synthetic mail, with a keychain in memory.
- `launch-imap-fixture ENDPOINT USERNAME EMAIL` opens the window on a test IMAP server, in memory. The password is read from the `ZMAIL_FIXTURE_SECRET` environment variable, or else from standard input, never from the command line:

  ```bash
  ZMAIL_FIXTURE_SECRET=phase2-password zmail-app launch-imap-fixture imap://127.0.0.1:3143 phase2 phase2@localhost
  ```
