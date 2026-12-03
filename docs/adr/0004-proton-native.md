# ADR 0004: Native Proton Mail Support

## Status

Accepted on October 20, 2026 (issue #237). The product decisions below
are Rob's, taken on October 20, 2026; the crypto choice follows the
assessment in this ADR, as he asked.

## Context

Proton Mail stores mail end-to-end encrypted with OpenPGP and does not
offer IMAP, SMTP or JMAP to clients. Today a Zmail user can only reach a
Proton mailbox through Proton Mail Bridge, a separate desktop program
that decrypts mail locally and serves it over IMAP and SMTP on
`127.0.0.1`. Issue #237 asks for native support.

The options were:

- **A. Keep requiring Bridge.** Nothing to build, but users run a second
  program (with its own login and keychain entries), and Zmail cannot
  show Proton's own state (labels, encryption status, address keys).
- **B. Native client.** Talk to Proton's API directly, porting the parts
  of Bridge (`proton-bridge`, GPL-3.0-or-later) and its API library
  (`go-proton-api`, MIT) that Zmail needs.
- **C. Build on an existing third-party client** such as `hydroxide`
  (MIT, Go, being moved to Codeberg) or one of the Rust experiments
  (`proton-api-rs`, unmaintained since 2023). These lag Proton's API and
  track nobody's release cadence.

Proton's API is private: it is documented only by Proton's own open
source clients, and it changes when Proton changes those clients.
Bridge is the client Proton itself ships for "a third-party mail client
on the desktop", so it is the closest reference for traffic that Proton
expects from that kind of program.

## Decision

Zmail implements Proton natively (**option B**), mirroring
[Proton Mail Bridge v3.27.1](https://github.com/ProtonMail/proton-bridge/releases/tag/v3.27.1)
(`43b9237`) and the `go-proton-api` revision it pins (`8a62023`) closely
enough that upstream changes can be tracked file by file:

- **Upstream tracking.** The pins live in
  [`docs/upstream/proton.md`](../upstream/proton.md). Every ported file is
  listed in [`docs/upstream/proton-ports.toml`](../upstream/proton-ports.toml)
  with the upstream path it came from, and a weekly workflow opens an
  issue when one of those upstream paths changes after the pin. Each
  ported file starts with a header naming its upstream path and pin, the
  upstream copyright and licence, and what Zmail changed.
- **Client identity: Bridge's app version, Zmail's User-Agent.** Every
  request sends `x-pm-appversion: <os>-bridge@<Bridge pin>` (today
  `macos-bridge@3.27.2`, `windows-…` or `linux-…`, the platform as
  Bridge's `getAPIOS()` names it) and `User-Agent: zmail/<version> (<os>)`.
  The plan was an honest `zmail@<version>`, but Proton's sign-in only
  accepts Proton's own clients:
  - `zmail@0.16.0` was refused with code 2064 (no platform).
  - `<os>-zmail@<version>` is refused with 2064, "Product `zmail` is not
    valid".
  - `<os>-other@<version>`, Proton's generic product, passes the format
    check but sign-in refuses it with 5002, "Invalid app version"
    (0.16.1).

  On 2026-10-22 Rob decided to send Bridge's app version, since Zmail
  ports Bridge's API behaviour, and to ask Proton for permission and a
  registered identity at the same time. The User-Agent still names Zmail,
  as Bridge itself sends the name of the IMAP client connected to it.
  `BRIDGE_VERSION` in `zmail-proton-api` follows the Bridge pin (a test
  checks it), so the app version moves with the code Zmail ports. The
  sign-in screen tells users that Zmail signs in as Bridge and appears as
  Bridge in their Proton sessions. If Proton grants Zmail its own
  identity, Zmail switches to it. If Proton refuses the header (API codes
  2064, 5001, 5002 or 5003), Zmail reports that to the user and stops;
  trying other identities is Rob's decision, not a fallback.
- **Paid plans only is acceptable.** Proton answers some free accounts
  with code 10004 ("paid plan required") for non-web clients, as it does
  for Bridge. Zmail surfaces that as its own error and does not try to
  work around it.
- **Terms of service.** Proton's terms (last modified October 9, 2026)
  allow automated access "provided that the resulting traffic remains
  indistinguishable from the standard client behavior of human users"
  (clause 2.10 and the paragraph after it), and reserve the right to
  block anything that deviates from normal usage or tries to bypass
  security controls. Zmail therefore follows Bridge's request patterns:
  the same endpoints and page sizes, the event poll interval (20 s plus
  0 to 20 s of jitter), Retry-After on 429 and 503, one token refresh
  on 401, no parallel logins, and no attempt to bypass human
  verification or captchas.
- **TLS pinning.** Connections to Proton's API need both a normal
  WebPKI chain to a trusted root and a leaf certificate whose SPKI
  SHA-256 is one of Bridge's pins
  (`internal/dialer/dialer_pinning.go`). The pins are data
  (`crates/zmail-proton-api/src/pins.txt`), kept in Bridge's
  `pin-sha256="..."` format so the upstream check can compare them.
  Bridge's other two dialer features are not ported: alternative
  routing through DoH-discovered proxies (which skips chain verification
  and relies on the pins alone), and reporting pin mismatches to
  `reports.proton.me` (a privacy leak Zmail does not need).
- **No base-URL override in production.** The API host
  (`https://mail-api.proton.me`) and the pins are constants. The fake
  server test harness uses a `test-harness` cargo feature, off by
  default and enabled only by `zmail-test-support`, which accepts only
  an `https://` URL on a loopback host, trusts only the harness CA and
  skips pinning. The feature refuses to compile in release builds, and
  the library reads no environment variables.
- **Encrypted local store first.** Proton mail is end-to-end encrypted
  on Proton's side; writing it decrypted into Zmail's SQLite store would
  make Zmail the weakest link. Encryption at rest (#139, ADR 0005)
  therefore shipped before any Proton code path was reachable from the
  UI. It has: the Proton crates are wired into onboarding and sync
  dispatch, and the `proton` feature is on by default.
- **Scope of the first version.** TOTP two-factor only (no FIDO2),
  combined address mode first, and no code read from the AGPL
  `ProtonMail/clients` monorepo or from the AGPL Rust parts of Proton's
  mail apps.

### Sync: newest mail first, older mail in the background

Bridge lists every message's metadata before its IMAP clients see any
mail. On a large mailbox that is thousands of requests, and a failure
part-way through loses them all. Zmail keeps Bridge's listing (newest
first, 128 messages a page, each page continuing from the last message
ID of the one before, from `stage_metadata.go`) but splits it up
(October 23, 2026, from Rob's testing of 0.17.0 with a large mailbox):

- **First sync.** Take the newest event ID, the user, addresses and
  labels as before, then list only the newest 4 pages (512 messages) and
  write them with every label's mailbox, so the account is usable within
  seconds. A page that comes back with nothing new means the history is
  complete.
- **Checkpoint.** The account's checkpoint is JSON:
  `{"event_id": "...", "backfill_end_id": "<oldest message listed>",
  "listed": 512, "total": 85000}`. `backfill_end_id` is absent once the
  history is complete; `listed` and `total` (Proton's message count when
  the first sync started) only word the progress. A bare event ID, as
  0.17.0 and earlier stored, reads as "events from this ID, history
  complete", so existing accounts carry on without a resync.
- **Backfill.** Every sync first applies the events as before, then,
  while there is a cursor, lists up to 8 older pages (1,024 messages)
  from it, places them with the same label-to-mailbox code and writes them
  with `LocalStore::merge_account_snapshot`. That write only adds: it
  creates missing mailboxes but never removes one, adds threads but never
  prunes them, and adds a conversation's older messages to the thread that
  already holds its newer ones, working out the thread's counts, latest
  time, participants, subject and preview over all of them. Queued local
  read and flag state, hydrated bodies and attachments survive, as with
  the full write. The checkpoint is stored after each write, so a failure
  resumes from the cursor and earlier stretches are kept. While older mail
  is still to come, the sync service starts the next sync 1.5 s later
  (and each event poll starts one, so a backfill stopped by a failure
  carries on); write-back, sending and events run between the stretches.
  Older mail never raises new-mail notifications. The status reads
  "Fetched 2,048 of 85,000 messages; older mail is still arriving".
- **Events.** Each event batch becomes a delta of just the messages it
  names (`MailDelta`): every created or changed message placed by its
  latest labels, every deleted one placed nowhere.
  `LocalStore::apply_mail_delta` takes each message out of the mailboxes
  and conversations it no longer belongs to (removing a thread left
  empty, and working out the others' counts, latest time, subject and
  participants again), then merges the placed messages like a backfill
  stretch. A moved message keeps its downloaded body and attachments.
  Only the touched threads and mailboxes are written, in one
  transaction, so new mail costs the same however large the mailbox is;
  the stored mirror is not read at all. New-mail notifications come from
  the messages the events created that the mirror did not hold yet. An
  update to a message the backfill has not reached places it at once
  without notifying, and listing it later finds it already there. An
  event batch with no message changes writes nothing.
- **Label, address and user events (#418).** These are applied in place,
  as Bridge applies them (`service_label_events.go`,
  `service_address_events.go`), never by a resync. Until 0.33.0 they
  resynced the account, which threw away the older mail fetched so far:
  on a 1.3-million-message account the backfill could never finish.
  - The checkpoint keeps each mirrored label's mailbox name by label ID,
    as Bridge keeps its label map.
  - A label event reads the labels again and compares them with that
    map and with the mailboxes the mirror holds:
    - a label whose name or path changed (the children of a moved folder
      included) renames its mailbox in place, with its conversations,
      bodies and queued write-backs;
    - a mailbox no label names any more is removed;
    - a label whose mailbox is missing is added, and its messages are
      listed by label.
  - Address and user events read the addresses and the user again and
    update the identities as a first sync does. The user's edits stay.
  - All of it goes into the same `MailDelta` transaction as the message
    changes.
  - A checkpoint from before the map existed gets it filled in from the
    labels the mirror holds. A rename seen without a map becomes a
    removal and an addition, so that label's mail is listed again.
- **Refresh.** Only Proton's `RefreshMail` asks for a full resync. Bridge
  rebuilds from scratch. Zmail lists the newest pages again instead and
  writes them as a delta, so each listed message lands where Proton has
  it now, and it follows any label and address changes. The backfill then
  restarts from the top with the checkpoint's `relist` flag, and writes
  each stretch as a delta over the messages it lists, not a merge.
  Nothing is removed, so the fetched history and its bodies stay. The
  cost: a message deleted on Proton while its events were lost stays in
  the mirror. A mirror whose checkpoint can't be read is listed again the
  same way. Only an empty mirror is ever replaced (the first sync).

This sends fewer requests per second than Bridge's sync, with the same
endpoints and page size.

What a backfill stretch or an event batch costs to write does not grow
with the account (#478). Until 0.34.2 three steps of every write read
the whole mirror: matching the incoming conversations against every
thread of each mailbox, recounting the threads of each touched mailbox,
and rebuilding the address-autocomplete history from every message. At
a million messages that was about nine seconds for each stretch of
1,024, and a backfill was quadratic. Now:

- stored conversations are found one at a time through the
  `(mailbox, remote thread id)` index;
- a mailbox's counters move by the threads the write added and by the
  threads that gained or lost unread mail, and since #629 by the threads
  a delta's messages emptied; only a removed mailbox is counted again;
- the address history adjusts the addresses of the message rows the
  write added and, since #629, took away. Its counts are sums, so they
  move by what was added and taken away. Its last use and display name
  are maxima, which taking a row away can lower, so
  `address_history_times` (migration 0050) keeps how many uses each
  address has at each time under each name, and each touched address
  reads its newest use and name back through that table's key. The
  result is what the rebuild from the whole mirror gives. The same goes
  for the user's changes, at once: a conversation deleted for good in
  Zmail, or moved into or out of junk, and for a full snapshot. What
  still rebuilds is the first write after a change to the account's own
  addresses, or after a send that stopped without being sent; triggers
  mark the account's history stale for those
  (`crates/zmail-store/src/address_history.rs`). Until #629 a write that
  removed mail rebuilt too, about 7 s at a million messages, and so did
  the first write after a delete or a move into or out of junk. A move
  between two mailboxes the history counts, such as an Archive, changes
  nothing it counts; until #624 it marked the history stale too, so the
  sync write after an Archive rebuilt it.

`docs/performance.md` has the measurements. The store's tests compare
random sequences of stretches, event batches, resyncs and local changes
against counting and rebuilding after every write, and fail if writing a
stretch, or taking mail away, in a mirror sixteen times larger takes
more than a quarter more work
(`crates/zmail-store/src/merge/incremental_tests.rs`).

The write is a small part of a stretch: the requests are the rest. Each
stretch keeps what it cost in the checkpoint (`StretchCost`: its
messages, the event poll, the addresses and labels and the metadata
pages, each with its requests, rate-limited answers and time waiting to
retry, the write, and the time since the stretch before), counted by
`zmail_proton_api::tally` for the sync's own task only, and the
terminal UI's sync details show it with the download rate while older
mail arrives. Older Zmail ignores the field, and one that does not read
is dropped rather than making the checkpoint unusable.

### Bounded requests

What the server sends never keeps a request or a sync going, or fills
memory, without bound (November 27, 2026, #462). go-proton-api and
Bridge follow the server for as long as it says there is more; Zmail
stops at these limits, chosen well past what a large real account needs
(the 1.3-million-message account above among them):

| What | Limit | Past it |
| --- | --- | --- |
| A JSON response (listings, events, keys, contacts) | 64 MiB (`MAX_JSON_RESPONSE_BYTES`) | the request fails ("response was too large") |
| A full message with its body, or one attachment's data | 128 MiB (`MAX_DATA_RESPONSE_BYTES`), five times Proton's 25 MB limit for a message with its attachments | the request fails |
| Events read by one sync | 1,000 (`MAX_EVENTS_PER_RUN`: 20 calls of up to 50) | the sync applies what it read and saves the last event as its checkpoint; while the server has more, the next sync starts as soon as this one ends, not at the next event poll 20 to 40 s later (#641) |
| Asking again for a message page answered as stale | 5 attempts (`MAX_STALE_ATTEMPTS`), waiting 100 ms doubling with jitter between them, 1.5 s at most in all | the listing fails, and the sync with it, to be tried again later; for a label a label event adds, see the next row but one |
| A message count from the server, paged through (`get_message_metadata`) | 5 million (`MAX_PAGED_ITEMS`) | refused before any page is fetched |
| Messages listed for a label a label event adds | 5 million (`MAX_LABEL_MESSAGES`) | its mailbox is added without the mail already in it, which would fail the same way on every sync; the account's report warns once, naming it, and the sync carries on. A label whose pages stay stale after the retries is treated the same (#641) |
| Contact addresses equal to one address (`Total` from the server) | 15,000, 100 pages (`MAX_CONTACT_EMAILS`) | refused before the second page; leaving some out could drop a pinned key, so it is never cut short |
| Encrypted mail one hydration batch holds | 256 MiB (`HYDRATION_BATCH_BYTES`) | the batch stops before the message that would pass it, by the sizes Proton declares or by the bytes that arrive, whichever is larger; those messages are hydrated the next time the thread is opened, and meanwhile the reader says there is more to download, with Download More to fetch the next batch (#641). A first message larger than that on its own fails. |

A response's size is checked against its `Content-Length` before any of
it is read, and counted as it arrives otherwise, so the rest of an
oversized body is never read. A response too large to read counts as one
that may have been carried out, like one that does not decode, so a send
that gets one is looked up before any retry. The hydration batch is cut
short before decryption starts, never between decryptions, so the timing
of requests still does not depend on decryption (rule 1 under
`RUSTSEC-2023-0071` below).

### Crypto: `proton-srp` for SRP, a port onto `pgp` for keys

Two paths were assessed for SRP login and key unlocking.

**Option 1: Proton's Rust crates.** `proton-srp` 0.8.4 for SRP plus
`proton-crypto-account` 0.20.1 (salts, user and address key unlock) on
`proton-crypto`'s pure-Rust `rustpgp` backend (`proton-rpgp` 0.9.0 over
`pgp` 0.21). The Go backend (`gopgp`, the crates' default) is out of
the question: it builds GopenPGP through cgo.

**Option 2: a direct port onto `pgp` (rPGP).** Port go-proton-api's
`salt.go`, `keyring.go` and `unlock.go` (and Bridge's use of them) onto
`pgp` 0.21, the OpenPGP crate ADR 0002 (#92) already proposes for
Zmail's own OpenPGP support. SRP would be ported from `go-srp`, or taken
from `proton-srp`.

| | Option 1: `proton-srp` + `proton-crypto-account` (`rustpgp`) | Option 2: port onto `pgp` |
| --- | --- | --- |
| Licence metadata | MIT, but every crate publishes only `license-file`, so cargo-deny needs a `[[licenses.clarify]]` entry for each of the four Proton crates | `pgp` is `MIT OR Apache-2.0`; nothing to clarify (one entry if `proton-srp` is used for SRP) |
| New crates in `Cargo.lock` | 99 new, 4 new versions of existing crates. It includes pre-1.0 post-quantum crates that `proton-rpgp` enables unconditionally (`ml-kem`, `ml-dsa` 0.0.4, `slh-dsa` 0.0.3, `kem` pinned to `=0.3.0-pre.0`), plus `serde_with` and a second `darling` | 85 new with `proton-srp` (one of them a second `num-bigint-dig` version), almost all RustCrypto primitives that rPGP needs anyway |
| Maintenance | Proton AG, released on crates.io (latest October 8, 2026); the GitHub repository is a read-only mirror that accepts no contributions, and its README says it is "not intended or vetted for general usage outside Proton". `rustpgp` is the non-default backend | rPGP: active community project (Delta Chat, Proton itself), weekly commits, a security policy and a published security status |
| Review | No published audit of the Proton crates; they inherit rPGP's | rPGP and RustCrypto RSA: audits in 2019 (Open Tech Fund) and December 2024 (Radically Open Security for NLnet), plus the 2024 ETH analysis; all findings fixed |
| API fit with Bridge's flow | Very good: `KeySalt::salted_key_passphrase`, `UserKeys::unlock` and `AddressKeys::unlock` match Bridge's steps | The logic is small (bcrypt the key password with each key salt, unlock user keys, decrypt each address key's token with the user keyring), and a port maps 1:1 onto the Go files the upstream check tracks |
| `RUSTSEC-2023-0071` (`rsa`) | Present (through `pgp` and directly in `proton-rpgp`) | Present (`rsa` is a hard dependency of `pgp`) |

SRP is the one place where local code would mean hand-written modular
arithmetic on secrets. `proton-srp` is small, pure Rust, uses
`crypto-bigint`'s constant-time arithmetic and ships the test vectors
Proton's clients are tested against. Its parameter checks are lighter
than `go-srp`'s: it checks the modulus size, that the modulus is 3 mod 8
and that 2^(N-1) is 1 mod N, and rejects a server ephemeral that is 0
mod N, but it skips `go-srp`'s safe-prime test. That's acceptable
because the modulus must first carry the signature of Proton's
hard-coded modulus key, which Zmail checks before SRP starts.

**Decision: a hybrid.** SRP uses `proton-srp` 0.8.4 with its default
`pgpinternal` feature turned off. The modulus signature is checked
locally against `pgp`, as `go-srp`'s `readClearSignedMessage` does, so
`pgp` keeps its default features off and the `bzip2` crates stay out.
Salts, user keys, address keys and two-password mode are a direct port
of go-proton-api onto `pgp` 0.21.0 with default features off. This
leans on the community-reviewed crate (rPGP) for everything except SRP,
keeps the vendor dependency to one small crate with one cargo-deny
`clarify` entry, avoids the pre-release post-quantum crates, and keeps
the ported files tracked against go-proton-api.

ADR 0002 (#92) and this ADR therefore share the `pgp` crate: Proton
message decryption and Zmail's own OpenPGP support use the same
implementation, the same advisory exceptions and the same audit
history.

**Forks for `RUSTSEC-2026-0387` (October 24, 2026).** `pgp` 0.21.0,
the newest release, pulls `crypto-bigint` 0.5.5 (through `cx448` and the
`elliptic-curve` 0.13 curves), which `RUSTSEC-2026-0387` covers: timing
side channels in subtraction, division and Montgomery multiplication,
fixed only in 0.7.6. Rob decided against ignoring it. Zmail instead
takes `pgp` from a fork pinned to the head of rpgp/rpgp#573, which moves
rPGP to the RustCrypto 0.14 stack (`crypto-bigint` 0.7, `rsa` 0.10,
`curve25519-dalek` 5), until a crates.io release contains it. Since
December 1, 2026 (#638) the pin is #573 rebased onto `pgp` 0.21.1, so it
carries that release's security fixes too. The key port is unchanged apart from handing rPGP a `rand` 0.10 RNG.
`proton-srp` 0.8.4, also the newest release, depends on `crypto-bigint`
0.5.5 for SRP itself, and Proton's repository takes no contributions, so
Zmail takes it from a fork too: 0.8.4 with one commit that ports it to
`crypto-bigint` 0.7.6 and `rand` 0.10. The port keeps to constant-time
arithmetic on secrets; only the rejection sampler that draws the
ephemeral secrets varies in time, and then only with the public modulus
and the rejected draws, as before. The go-srp and Python SRP vectors pass
unchanged. `docs/upstream/proton.md` records both revisions and how to
move back.

**Zmail-specific key check.** go-crypto validates private key material
against the public key when it decrypts a key (gopenpgp's `Key.Check` is
a no-op for that reason); rPGP does not. Proton's server stores the
locked keys, so a malicious or compromised server could swap in other
private material for a key's public key ("key overwriting", the KO
attacks on OpenPGP) and learn key material from what the client then
produces. After unlocking, Zmail therefore signs a probe with every key
that can sign and verifies it with the public key, and decrypts a probe
encrypted to every key that can encrypt. A key that fails is treated as
not unlocked. This check has no upstream counterpart in Bridge; it is
there because the crypto library changed.

**Unprotected keys never unlock (November 10, 2026).** gopenpgp's
`Key.Unlock` refuses a key that is not locked ("gopenpgp: key is not
locked"), so under Bridge every key is tied to the account: a user key
opens with the salted key password, an address key with a token the user
keys signed. rPGP's `remove_password` leaves unprotected key material as
it is and reports success, so `Key::unlock` checks first that the primary
key and every secret subkey is password-protected and refuses the key
otherwise. Without the check a server could list a key of its own, with no
protection, among the user's keys, and any passphrase would "unlock" it.
Zmail is stricter than gopenpgp in one case: gopenpgp accepts a key with
some parts locked and some not, Zmail refuses it. Proton's clients lock
every part of a key.

**Why a key did not unlock (December 2, 2026).** Bridge reports every
key unlock failure as a wrong mailbox password, and Zmail did the same,
which hid an rPGP RSA bug (#692): about 1 in 256 decryptions failed the
key check, and the user would have been told their password was wrong.
Zmail now tells a wrong password apart from a broken key (#694). Only a
password that does not decrypt the key's secret material (rPGP's SHA-1
or AEAD check on it fails) is "the Proton mailbox password is wrong".
Every other failure is a key error that names the key by its fingerprint
(or its Proton key ID when it cannot be read) and says why: it could not
be read, it uses something Zmail does not support, it is not
password-protected, its token did not decrypt or verify, or it opened
and then failed the key check. The detail after the reason is rPGP's or
the check's own message, never the password or key material. When
several keys fail, a key that opened with the password proves the
password right, and otherwise the primary key's failure decides, since
an old key may still be locked with an old password. Once the user keys
have opened, an address key that does not unlock is always a key error,
and a send from that address says which key and why.

**Key unlock failures in the account's status (December 3, 2026).** The
same message also reaches the account's status (#704). The session keeps
what its last unlock found: the user keys failing ("Zmail could not
unlock this account's keys"), or the addresses whose keys did not unlock,
each with its key and why. Each sync adds it to the account's report, as
it adds a refresh token the keychain refused, so the account list and
Settings → About's Copy Diagnostics show it while the sync itself works.
The first sync of a session unlocks the keys if nothing has yet, so the
status says so before mail is opened or sent; a failed unlock is not
tried again by later syncs, only by the next send or body download, which
asks for a sync when what it found changed, so the status clears once
the keys unlock. Copy Diagnostics also lists the last error of each
outbox message that is retrying or failed, redacted as the rest of the
report is and with the message's recipients and subject hidden too.

**Address keys unlocked again when an address changes (December 3,
2026).** Keys are no longer unlocked only once a session (#718). When the
event stream says an address was created, changed or deleted, the sync
that reads the event unlocks that address's keys again with the user keys
already unlocked, from the addresses it reads anyway for the identities;
the other addresses keep the keys they had, and nothing is asked of
Proton for it. A deleted address's keys go. The key warning follows, so a
key fixed on Proton's side leaves the account's status at that sync, and
one that stopped unlocking joins it, without Sign In Again or a restart.
If the change leaves no address unlocked, the status says the account's
keys did not unlock, as a full unlock would, and the next use unlocks
them all again. Keys whose last unlock failed outright have no user keys
to unlock an address with, so an address event unlocks them all again;
keys not unlocked yet this session are left to their first use. The
unlock runs off the async workers, and only key IDs, fingerprints and
addresses reach the status, never key material. A user event (the user
keys changed) does not unlock anything again: a failed unlock is still
retried by the next send or body download.

The reader's "Couldn't download this message" banner says what can fix a
failed body download by the kind of failure, where it always asked to
check the connection: the account's keys point at the account's status
in Settings → Accounts (the terminal UI: its sync report in Setup →
Accounts), which names the key and why; a refused or ended sign-in at
signing in again; a server that couldn't be reached at the connection;
anything else says only to try again. The kind comes from the error's
type where it says (a Proton key, network or session error), otherwise
from its words, as the account's own sync failures are read. The banner
stays short: the error itself is on stderr, and the terminal UI, which
has no stderr to show, keeps it in the banner except for a key failure,
whose detail is in the account's status.

**SRP password hash versions, as Bridge (November 11, 2026).** Bridge
signs in through go-proton-api's `NewClientWithLoginWithHVToken`, which
passes the `Version` from `/auth/v4/info` straight to go-srp's `NewAuth`.
`HashPassword` there answers versions 0 to 4 and fails for any other
number ("pmapi: unsupported auth version"). `proton-srp` takes the same
versions (`SrpHashVersion::try_from`), and Zmail passes the server's
version to it unchanged. Versions 3 and 4 hash the password with bcrypt
and the salt the server sends. Versions 0 to 2 are Proton's older methods
and use bcrypt as well, salted with the MD5 of the lower-cased username
(version 2 first strips `-`, `.` and `_` from it; version 0 first hashes
username and password together with SHA-512). Every version costs one
bcrypt per password guess, so a server that asks for an old version gets
no cheaper attack, and refusing the old versions would only lock out
accounts that still use them.

**Decrypted data is bounded (November 10, 2026).** A compressed OpenPGP
message expands as it is read. Zmail reads at most 128 MiB of plaintext
from one body or attachment (five times Proton's 25 MB limit for a message
with its attachments), 1 MiB from a contact card and 64 KiB from an
address-key token, and fails the decryption beyond that, as any other
message that does not decrypt.

**Verifying keys (October 24, 2026).** go-crypto, under gopenpgp and so
under Bridge, checks a certificate's self-signatures when it reads one
(`openpgp/keys.go` `ReadEntity`, `addUserID`, `addSubkey`, and
`VerifyKeySignature`, which also checks a signing subkey's embedded
back-signature) and picks keys with `Entity.EncryptionKey(now)` and
`Entity.SigningKey(now)`. rPGP parses certificates without checking
anything, so Zmail does both itself (`zmail-proton-api`'s `cert.rs`), in
one place that every key from the server or a contact card goes through:

- `RecipientKey::from_armored` and `from_bytes` (recipients' keys from
  `/core/v4/keys`, and keys pinned in contact cards) and `Key::unlock`
  (the user's own keys) keep only what verifies: user IDs with a valid
  self-certification, key revocations and direct-key signatures by the
  primary key, and subkeys with a valid binding (plus a valid
  back-signature when the binding gives the sign flag). A certificate
  whose primary key has no valid self-signature left is refused. Where
  go-crypto refuses the whole certificate over any bad self-signature,
  Zmail drops just that signature: a dropped signature can neither add a
  key nor lift a restriction.
- The public-only subkeys of a secret key are dropped: Zmail never
  encrypts drafts to a key it holds no secret for.
- Encrypting, to a recipient or to the sender's own address key, uses the
  key `EncryptionKey` would: the subkey with the newest binding whose key
  flags allow encrypting communications, that has not expired and is not
  revoked, else the primary key if its own self-signature allows it, and
  nothing if the primary key has expired or is revoked. Signing follows
  `SigningKey` the same way, and signatures (on address-key tokens and
  contact cards) are only checked with keys whose self-signature allows
  signing. `now` is the current time.

**Proton's key flags.** go-proton-api defines a key's API flags
(`KeyState` in `keys_types.go`): `KeyStateTrusted` (1) means "the key is
not compromised (i.e. if we can trust signatures coming from it)" and
`KeyStateActive` (2) "the key is still in use (i.e. not obsolete, we can
encrypt messages to it)". Neither go-proton-api nor Bridge acts on them;
Bridge relies on the server sending only usable keys. Zmail encrypts only
to served recipient keys flagged active that also have a valid key to
encrypt to (`pickSendingKey` in `send_prefs.rs`), so an obsolete or
broken key is skipped and a recipient with no usable key fails the send.
For WKD keys of an external contact the key is only picked when the mail
is encrypted. Zmail verifies no signature with a recipient's key yet; the
user's own keys carry the same flags but Zmail does not act on them yet
(go-proton-api's fake server serves those keys with no flags at all).

**Pinned keys that no longer match: a security deviation from Bridge.**
A Proton contact card can pin a recipient's keys. When the card pins keys
and the keys Proton serves include none of them, Bridge sends to the
first served key (`pickSendingKey`; its comment notes that Proton's own
clients ask the user first). That lets whoever controls the key directory
replace a key the user pinned. Zmail stops the send instead, with a
`PinnedKeyChanged` error naming the recipient, the pinned fingerprints
and the served ones; the outbox shows the message as needing the user,
like a refused sign-in. Its "Trust New Key…" action shows both
fingerprints and asks the user to compare them with the recipient another
way; "Trust the new key for `<recipient>`" records a local, account-scoped
trust for exactly that address and that served fingerprint (the
`recipient_key_trust` table) and sends again. A later change to yet
another key stops the send again, and the contact card on the server is
never changed. This deviates from Bridge for the same reason a send never
decrypts server data (below): Zmail does not let the server decide what
the user's own client trusts.

**Contact cards that do not verify (November 10, 2026).** Bridge reads a
recipient's send settings from the contact's signed card and treats a
card whose signature does not verify exactly like no contact at all
(`GetSettings`), so a pinned key or "always encrypt" disappears silently
when the card is damaged, and Bridge compares the recipient's address
with the contact's exactly. Zmail compares addresses without regard to
case (asking Proton again in lower case when the address as typed finds
no contact). When a signed card does not verify, Zmail looks at what it
holds, without trusting or using any of it: if it holds a key or an
`X-PM-*` setting for the recipient, or cannot be read at all, the send
stops with a message naming the recipient and saying to check and save
the contact in Proton Mail. The outbox fails the message at once with that
message, as for a changed key. An unverifiable card with nothing for the
recipient stays "no settings", as in Bridge: a card signed by a user key
the account no longer has (after a password reset) must not stop every
send to that contact. The mail goes, and the account's sync report (the
status both frontends show under the account) then names the contact and
says to check it in the Proton Mail web app, until a later send to that
address finds the contact in order or Zmail is restarted; nothing is
marked failed. A server that leaves the card out altogether, or serves
an older copy that pins nothing, is covered by the pins Zmail remembers
(below).

**Contact cards that go missing (November 28, 2026).** Zmail remembers,
per account and recipient (the address in lower case, compared without
regard to case), what the recipient's verified contact card pinned and
whether it required encryption ("always encrypt", `X-PM-ENCRYPT`), in
the store's `recipient_key_pins` table (migration
`0035_recipient_key_pins`): the pinned fingerprints and an encrypt flag.
A record is written whenever a send uses a card that pins keys or
requires encryption, before anything can stop that send, so a send that
fails still records it. Only a verified card can do either: a missing
card, and one that does not verify, read as no settings. A later card
that pins keys replaces the pinned fingerprints; one that pins none
leaves them. "Always encrypt" is turned on by a card and stays on. Only
the user takes a record away, or removing the account does.

When a later send finds no pins in the card (it is gone, its type
changed, it did not verify and held nothing, or it pins nothing), the
remembered fingerprints stand in for the card's: a served key that
matches one is used, and otherwise the send stops with
`PinnedKeyChanged`, so the outbox's "Trust New Key…" applies as for a
card that still pins keys. A recipient remembered as encrypt-required is
encrypted to whatever the card now says (Zmail asks for encryption to
WKD keys too), and when there is no key to encrypt to (an external
recipient whose card held the only key), the send stops with
`EncryptionKeyMissing` and the outbox fails the message at once: "Not
sent: your Proton contact for `<recipient>` asked for encrypted mail
when Zmail last sent to them, and Zmail now has no key to encrypt this
message to. ...". It is never sent in clear. A record that does not
require encryption leaves an external recipient with no key to Bridge's
rules.

The user can forget a recipient's record: "Forget saved keys and
send…" in the key change dialog, and "Forget Saved Keys…" on an outbox
row stopped by `EncryptionKeyMissing`, whose dialog also offers "Send
again" once the contact is fixed. Forgetting removes the remembered
pins and every key trusted for that address on that account, then sends
again as if Zmail had never seen the card, which may mean unencrypted.
So nothing is forgotten until the user has answered a warning saying so
(#649): "Forget the saved keys for `<recipient>` and send?", with Cancel
focused and "Forget and Send" (`zmail_core::key_change::
forget_saved_keys_warning`). The terminal UI's Outbox does the same with
`F`, after the same warning as a y/n question; trusting a new key is
still done in the Zmail window, where the fingerprints can be compared.
Bridge keeps nothing of the kind, so this is a deviation for the same
reason as pinned keys that no longer match.

If Proton accounts with post-quantum keys need support later, `pgp`'s
`pqc` feature adds them. Messages compressed with bzip2 by external
OpenPGP senders need `pgp`'s `bzip2` feature, which the hydration phase
turns back on if it needs it.

### `RUSTSEC-2023-0071` (Marvin attack on `rsa`)

The advisory covers RustCrypto `rsa`'s PKCS#1 v1.5 decryption, which can
leak information through timing and through whether decryption succeeds.
An attacker who can submit hundreds of thousands of adaptively chosen
ciphertexts, and learn for each one whether it decrypted (or how long it
took), can decrypt a chosen ciphertext or forge a signature. Until
November 2026 there was no fix, and Zmail ignored the advisory on the
assessment below.

`rsa` 0.10.0 (November 8, 2026) fixes it: PKCS#1 v1.5 decryption uses
implicit rejection, so an invalid padding decrypts to deterministic
synthetic plaintext instead of an error, and the padding check no longer
leaks through timing. The advisory now lists `>= 0.10.0` as patched.
Since #638 Zmail builds rPGP with `rsa` 0.10.0, so `deny.toml` and the
`cargo audit` step in CI no longer ignore it.

RSA private-key operations are also blinded since #681. `rsa` 0.10 blinds
`PrivateKey::decrypt` (the call rPGP decrypts every RSA session key and
address-key token with) and PKCS#1 v1.5 signing with the operating
system's RNG when its `getrandom` feature is on: a random base factor, a
random multiple of the totient added to each exponent, and each CRT prime
multiplied by a random odd factor for the exponentiation. Without the
feature it passes no RNG and does none of that (the exponentiation itself
is constant-time since the move to `crypto-bigint`). rPGP turns `rsa`'s
default features off, and with them `getrandom`. zmail-proton-api
depends on `rsa` with that one feature (through the workspace
`Cargo.toml`), and feature unification gives rPGP's `rsa` the same build,
so rPGP's own code needs no change. The feature adds no crates: `getrandom`
0.4 and `rand_core` 0.10 were already in the tree. zmail-proton-api's
keyring names `rsa::PrivateKey::pss_sign`, which exists only with the
feature, so losing it is a build error rather than a silent return to
unblinded RSA.

Blinding costs a little per private-key operation. Measured on the
development machine (release build, PKCS#1 v1.5 decryption of one session
key): 2048-bit RSA goes from 1.1 ms to 2.0 ms, 3072-bit from 3.2 ms to
5.0 ms and 4096-bit from 7.1 ms to 10.5 ms. That is once per message or
attachment encrypted to an RSA key, on the local decryption task, and
nothing for Curve25519 keys.

The design rules below stay, as defence in depth.

How Zmail uses RSA: Proton accounts created before Curve25519 became
the default (2019 to 2021) still have RSA user and address keys. Zmail
decrypts with them locally: address-key tokens during unlock, and the
session key (PKESK) of every message and attachment encrypted to such a
key. Curve25519 (ECDH) keys don't touch `rsa` at all. Signing outgoing
mail with an RSA key is also a local private-key operation.

Assessment: **the attack doesn't reach Zmail's use.** Marvin needs a
decryption oracle, and Zmail exposes none. Decryption happens on the
user's machine and its result never goes back to whoever wrote the
ciphertext. A sender can put crafted messages in a mailbox, but doesn't
learn whether or how fast each one decrypted. RustSec's own workaround
reads: "Local use on a non-compromised computer is fine." Timing
observed by a local attacker is outside Zmail's threat model, since a
compromised machine already exposes the unlocked keys.

The only party that could observe Zmail's behaviour per message is
Proton's server, through the cadence of Zmail's requests. Proton's
end-to-end model doesn't trust the server with message content, so the
hydration phase must follow these design rules:

1. Decryption is decoupled from network scheduling. Message and
   attachment bodies are downloaded and stored first, then decrypted by
   a separate local task, so the timing and order of the next request
   doesn't depend on how long, or whether, a decryption took.
2. Decryption failures are never reported back to Proton or to anyone
   else: no error telemetry, no automatic replies, no read receipts and
   no label changes caused by a failure.
3. Nothing is re-fetched because decryption failed. A message that
   doesn't decrypt is shown as undecryptable and stays that way until the
   user acts.

Sending keeps to the same line. Bridge decrypts the key packets the
server returns for each uploaded attachment to get its session key back,
and only then sends; with an RSA key that would be a decryption of
server-supplied data whose outcome the server sees. Zmail keeps the
session keys it made when it encrypted the attachments and never decrypts
anything during a send.

With those rules in place, `RUSTSEC-2023-0071` was ignored in `deny.toml`
and in the `cargo audit` step of CI from October 2026 until `rsa` 0.10.0
reached Zmail (#638). Users with RSA keys can also migrate to Curve25519
keys in Proton's settings. Writing Zmail's own RSA code instead would be
riskier than the residual risk above. **Keep the rules if Zmail ever
exposes decryption results to a network peer**, and keep `rsa`'s
`getrandom` feature on for as long as rPGP leaves it off.

## Risks

- **Terms of service and account blocking.** Proton may block or
  restrict accounts whose traffic it sees as abnormal, and its terms
  exclude support or recourse for those restrictions. Zmail's request
  pattern follows Bridge's, but it sends Bridge's app version, so Proton
  can refuse or block it at any time and may treat Bridge's identity from
  another client as a breach of its terms. If that happens Zmail stops
  and the decision goes back to Rob. The fake server doesn't check the
  header, so only a live sign-in shows what Proton accepts; 0.16.0 and
  0.16.1 found the rules above.
- **Private API.** Endpoints, fields and error codes can change without
  notice. Mirroring Bridge's pinned revisions, plus the weekly upstream
  check, is how Zmail notices; a Proton-side change that lands before
  Bridge ships can still break Zmail for a while.
- **Paid plans only.** Free accounts may get 10004 and cannot use Zmail
  natively; they can still use Proton's own web and mobile apps.
- **Human verification and captchas.** Proton can ask for human
  verification (9001) at login. Zmail returns the verification URL and
  token for the user to complete in a browser, then retries with the
  token; it never solves or bypasses the check itself.
- **Pinned keys rotate.** If Proton rotates its API keys beyond Bridge's
  current, hot and cold backups before Zmail picks up new pins, Zmail
  cannot connect until a release ships the new pins. The weekly upstream
  check reports pin changes in `dialer_pinning.go`.
- **Licensing.** Code ported from Bridge is GPL-3.0-or-later and is used
  under GPL-3.0-only, which matches Zmail's licence. Code ported from
  go-proton-api and go-srp is MIT, and the notices are kept in each file,
  in `about.toml` and in `crates/zmail-proton-api/LICENSE-MIT`.
- **Unencrypted local copies.** Proton mail is stored decrypted in
  Zmail's local store, so the store's protection is the protection the
  mail has on disk. The store is encrypted at rest for every account
  (SQLCipher, with attachments in encrypted blobs, ADR 0005), and the
  `proton` feature ships on by default, labelled experimental in
  onboarding. ADR 0005's "What this does not protect" applies in full:
  malware running as the same user, memory, swap and anything Zmail
  hands out on purpose (Save As, opened attachments).

## Consequences

- New crates: `zmail-proton-api` (the go-proton-api port: client, auth,
  keys and later messages, labels, events and send) and later
  `zmail-proton` (the Bridge services port: login, sync, message
  building, events and sending). New `zmail-security` secret slots hold
  the Proton session UID, the refresh token and the salted key password;
  the account password itself is never stored. In memory the tokens and
  the salted key password are held in buffers that wipe them when
  dropped, a refresh or close wiping the tokens it replaces (ADR 0005
  §3, "Account secrets in memory"). Removing an account signs
  its session out on Proton's side as well (best effort, in the
  background), and so does an add whose session the keychain refuses.
- The phases are tracked in #237: ADR and pins, the fake-server harness,
  the client core, auth, keys, read sync, hydration, events, pending
  operations, onboarding (shipped after #139), sending, and the weekly
  upstream check.
- `deny.toml` gains one `clarify` entry (`proton-srp`) and one advisory
  ignore (`RUSTSEC-2023-0071`) when those crates arrive with the auth
  and keys work.
