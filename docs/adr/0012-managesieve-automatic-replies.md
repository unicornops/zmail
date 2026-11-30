# ADR 0012: Automatic replies on IMAP accounts through ManageSieve

## Status

Proposed on November 30, 2026 (#138). Built: IMAP accounts whose server offers ManageSieve with the Sieve `vacation` extension get the same automatic replies as JMAP accounts (#611), in both frontends. Where #138 left a choice open the conservative one was taken; those choices are listed under "Questions for Rob".

## Context

A JMAP server keeps an account's automatic reply as its `VacationResponse` (RFC 8621 section 8). IMAP has nothing of the kind: servers that answer mail while the user is away do it with a Sieve script (RFC 5228) that calls `vacation` (RFC 5230), and clients manage scripts over ManageSieve (RFC 5804), a protocol of its own on port 4190. Dovecot (with Pigeonhole), Cyrus, Stalwart and many hosted services offer it; Gmail and Outlook don't.

A ManageSieve server runs at most one script, the active one, and a user who already has one (filing rules, spam handling) relies on it. Replacing, deactivating or rewriting it would quietly break their mail.

Zmail's other mail connections share one TLS policy, the operating system's verifier (ADR 0009), and IMAP's STARTTLS refuses to carry on in clear text (#225).

## Decision

### A small client of Zmail's own, in `zmail-imap`

`zmail_imap::sieve::managesieve` is a ManageSieve client written from RFC 5804, about 750 lines with its comments: STARTTLS (always), `AUTHENTICATE` with `PLAIN`, `OAUTHBEARER` or `XOAUTH2`, `LISTSCRIPTS`, `GETSCRIPT`, `CHECKSCRIPT` (when the server lists `VERSION`), `PUTSCRIPT`, `SETACTIVE`, `DELETESCRIPT` and `LOGOUT`, with quoted strings and literals both ways. It reuses `zmail-imap`'s pieces: the shared TLS configuration (`zmail_security::tls::client_config`), the stall timeout, and the STARTTLS rules of #225 (no clear-text fallback, whatever came before the handshake dropped, capabilities read again over TLS).

The options weighed:

- **`io-managesieve` 0.6** (pimalaya, MIT OR Apache-2.0, maintained): the one maintained pure-Rust client, sans-I/O. Its default features bring its own TLS through `pimalaya-stream` (rustls with its own roots, or native-tls), which ADR 0009 rules out. Without them, its protocol core still brings `io-sasl`, `secrecy` and `log` and leaves Zmail writing the I/O loop, STARTTLS and the stream handling anyway; it is pre-1.0, and pimalaya's crates have changed their API shape between minor versions. The parts Zmail would keep are the smaller part of the work.
- **Writing it** (chosen): the protocol is small, the commands Zmail needs are few, and the risky parts (STARTTLS, sign-in, bounds on what the server sends) are the ones Zmail already has rules and tests for. No new dependency: only `base64`, already in the workspace, for the SASL responses, so `cargo deny` sees nothing new.

### The server: the IMAP host, port 4190

The ManageSieve server is the account's IMAP host on port 4190, always upgraded with STARTTLS; nothing is ever sent in clear text, whatever the IMAP endpoint's own security. There is no per-account setting: servers that offer ManageSieve almost always do it there. A different host or port, and implicit TLS, are left until someone needs them.

### One script of Zmail's own

Zmail keeps exactly one script, `zmail-vacation`, whose first line is its marker (`# Zmail automatic reply (zmail-vacation 1)`):

- Switching on uploads it and makes it the active script, only when no script is active or Zmail's is.
- Switching off deactivates it (`SETACTIVE ""`) only when it is the active one, and keeps it, so the message is there next time.
- When another script is active, or a script named `zmail-vacation` without the marker is there, Zmail changes nothing and says "Your server already runs its own mail filters. Zmail won't change them…"; the account's line says so too, with no Change button.
- Zmail reads back only its own script (by its name, and only with the marker). Of anyone else's it only sees which one is active.

The state is read back after every change, as for JMAP, so the store keeps what the server holds.

### The script

One `vacation` action with `:subject` (when there is one) and the message as a `text:` multi-line string. The subject's control characters, line ends included, become spaces and its `"` and `\` are escaped; the message's line ends become CRLF, other control characters go, and lines starting with `.` are dot-stuffed. Neither `variables` nor `encoded-character` is required, so `${...}` is plain text. The escaping is checked by unit tests, a property test, a fuzz target (`fuzz/fuzz_targets/sieve_vacation.rs`) and the live Dovecot test.

Days go in as `currentdate :zone "+0000" :value "ge"|"lt" "iso8601"` tests (RFC 5260 and RFC 5231) against the UTC instants the form already makes for JMAP, written without their zone: a server's `iso8601` value, ending in `Z` or `+00:00`, sorts after the bare time, so the start is included and the end is not. A server without `date` and `relational` can't keep days: the form refuses them with a clear message, and the rest still works.

### When it is read

A sync can't ask ManageSieve in the IMAP session, so after an IMAP sync the sync service asks it on a connection of its own, at most every 30 minutes per account (every 6 hours after finding none), and records what it found in `account_auto_replies` with what the server allows (`no_days`, `own_filters`, migration 0045). A server that isn't there or has no `vacation` clears the record; a failure otherwise (a refused sign-in) leaves it.

## Consequences

- IMAP accounts on Dovecot, Cyrus, Stalwart and other Sieve servers have automatic replies, without any risk to the user's own filters.
- A user whose filters are active can't set them from Zmail. Combining the two (an `include` of Zmail's script from theirs, RFC 6609) would mean changing their script, which needs their explicit consent; it is a question for Rob.
- Every IMAP account is asked for ManageSieve now and then. On a server without it the connection is refused at once; behind a firewall that drops the port it waits up to 10 seconds, after the mail is in, every 6 hours.
- Between reading the scripts and activating Zmail's, another client could activate one of its own; ManageSieve has no way to make that atomic. Zmail then replaces it as active (not its content), the next read shows the user's filters again, and the window is a few milliseconds.

## Questions for Rob

1. With the user's own script active, should Zmail offer, after asking, to add `include :personal "zmail-vacation";` (RFC 6609) to it? It would be the only change Zmail ever makes to a user's script.
2. Should switching off delete Zmail's script instead of keeping it inactive?
3. Is a per-account ManageSieve host and port (and implicit TLS) wanted, for servers that put it elsewhere?
4. `vacation` replies at most once per sender in the server's default interval (7 days on Dovecot), and only to mail addressed to the account's own address. Should Zmail pass `:days 1` and the account's identity addresses as `:addresses`?
