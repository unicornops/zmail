# Searching mail

Zmail searches the local copy of your mail first, in the desktop app, the [terminal UI](./tui.md) (`W`, WhereIs) and the [`search` command](./cli.md#reading-and-triage).

## The search language

Search queries (in the app's search field and the `search` command) combine
words, `"quoted phrases"` and operators, all of which must match:
`from:`, `to:`, `subject:`, `has:attachment`, `is:unread`, `is:read`,
`is:flagged`, `in:<mailbox name or role>`, and `before:`/`after:` with a
`YYYY-MM-DD` date or a relative one such as `7d`, `2w`, `3m` or `1y`. A
leading `-` negates any of them:

```bash
zmail-app search 1 'from:alice "budget review" -in:junk after:30d'
```

`in:` takes a mailbox's role (`in:inbox`, `in:sent`, `in:spam` or
`in:junk`, `in:bin` or `in:trash`), its full name, or the name the folder
list shows for it. A folder inside another one can be named either way:
`in:Invoices` searches every folder called Invoices, such as both
`Clients/Invoices` and `Suppliers/Invoices`, while `in:Clients/Invoices`
searches just that one. The full name uses the account's own separator,
so an IMAP server that nests with dots wants `in:INBOX.Invoices`. A
Proton folder is found by its name too (`in:Work` for Bridge's
`Folders/Work`). Names ignore case, and `-in:Invoices` leaves out every
folder called Invoices.

## Where a search looks

In the app, a search starts in the folder the list shows (the Unified
Inbox counts as one folder: every account's inbox). The scope control under
the list header, the empty state and the Edit menu widen it to the folder's
account or to every account (Secondary+Alt+1, 2 and 3 pick folder, account
and all accounts). Each new search starts in the folder again. An `in:`
operator in the query names the folder itself and takes the folder's place
in the scope control. The `search` command searches one account.

## Searching as you type

The app's search field searches as you type: a pause of 150 ms between
keystrokes runs the query, and Enter or Down runs it at once. The
terminal UI's WhereIs searches at every keystroke, and Enter keeps the
results.

A last word of one or two characters waits for a longer pause, about
600 ms, or for Enter. Until then the search runs without it, so
`budget r` shows the results for `budget`, and a short word on its own
leaves the list as it was. The index finds a word by its beginning, and a
beginning that short matches the beginning of almost every word, which
takes up to a second in a very large mailbox, where a longer one takes a
few milliseconds. Once you pause or press Enter, the whole query runs,
short word included, and its results are the same as they always were.
If you have typed something else by the time they are ready, they are
dropped. The app reads every search you type on a background thread, so
typing never waits for one; the terminal UI reads a query with a short
last word that way too.

What counts as a short last word:

| Last clause | Waits for the pause? |
|---|---|
| `r`, `re` (a word of one or two letters or digits) | Yes |
| `-re` (negated) | Yes: leaving out mail with a word starting with `re` is as slow as finding it |
| `from:a`, `to:al`, `subject:q` | Yes: these search the index too |
| `o'n`, `q3-r`, `from:bob@ex` | Yes: the index splits text at punctuation, and the last part (`n`, `r`, `ex`) is the beginning it looks for |
| `is:u`, `before:2` (an operator not finished yet) | Yes: until it is an operator, it is a word |
| `"r"`, `"budget r"`, `from:"a"` (quoted) | No: quoted text matches whole words, which is quick |
| `in:ab`, `is:read`, `has:attachment`, `after:7d` | No: these do not search the index's text |
| `rev`, `x-ray` | No: three characters or more |

Only the last word waits: a short word you typed earlier was finished,
so `re budget` runs as typed. A space after the short word does not
finish it (`budget r ` still waits), as the next word is usually on its
way. The `search` command always runs the whole query.

## Indexing and server search

The desktop app indexes bodies in the background; `zmail-app index ID` runs
one indexing pass for an account in the foreground and prints its progress.
IMAP message bodies are fetched and indexed newest first, within the
account's disk budget, and so are JMAP bodies the budget evicted or the
server left out (a JMAP sync otherwise brings bodies with the mail). Messages
over 4 MiB are never downloaded in the background. Indexing pauses on battery power (which Zmail can tell
only on Linux so far) unless Settings → Mail says to keep going; Settings → Mail also turns background indexing off (see
[Features](./features.md#settings--mail)).
Until every body is indexed, a search with free text also asks the server
(IMAP `UID SEARCH`, JMAP `Email/query`); its extra hits are listed after the
local ones and marked "found on server". Text with letters outside ASCII
reaches an IMAP server only when it offers `LITERAL+` or `LITERAL-`;
otherwise that server search fails, says why, and the local results stay.
The server search follows the
scope: in folder scope, or with an `in:`, IMAP and JMAP search only those
mailboxes. JMAP also asks only for mail outside the mailboxes a `-in:`
names, and in Flagged only for conversations with a flagged message. A JMAP
server that does not take one of these filters (Apache James takes no
flagged-conversation filter) searches the whole account instead, and Zmail
keeps the hits in scope. Zmail remembers what
the server refused until it quits, and asks it only once. A search across accounts asks each account's server separately, so one
offline account does not stop the others' results. `zmail-app search --server ID QUERY`
does the same from the command line.
