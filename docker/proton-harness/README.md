# Proton Harness

A test double for the Proton Mail API, used by the live Proton tests. It is
go-proton-api's fake server (`server/cmd/server`) at the commit pinned in the
`Dockerfile` (`GO_PROTON_API_COMMIT`), with two small patches and a few added
files (`overlay/`, zmail's front: see [The front](#the-front)). It is built
and run only for tests; nothing from it ships in zmail.

Once started it serves:

- the Proton API on `https://127.0.0.1:18443`, over TLS with a certificate
  signed by a throwaway CA generated on every `up`
- go-proton-api's gRPC control service on `127.0.0.1:18080`, which creates
  users, addresses and labels
- zmail's control API on `http://127.0.0.1:18081` (plain HTTP, loopback
  only): users for sign-in scenarios, the record of sent mail and fault
  injection ([The front](#the-front))
- a seeded account: `zmail` / `zmail-proton-password` (single-password mode),
  with the addresses `zmail@proton.local` and `zmail.alias@proton.local`, the
  folders `Work` and `Receipts`, the labels `Follow up` and `Family`, and
  the messages in `messages/` (see below)

Commands:

```bash
scripts/proton-harness.sh up      # build, start, wait for readiness, seed
scripts/proton-harness.sh env     # PROTON_HARNESS_* exports for the running harness
scripts/proton-harness.sh logs
scripts/proton-harness.sh down
```

`up` writes its state to `target/proton-harness/` (or
`$PROTON_HARNESS_STATE_DIR`): `ca.pem`, `state.json` (base URL, CA path,
account, address IDs and label IDs) and `env`. `env` exports
`PROTON_HARNESS_URL`, `PROTON_HARNESS_CONTROL_URL` and `PROTON_HARNESS_CA_PEM`,
plus the account's username and password. In Rust, `zmail_test_support::ProtonHarness::start()` runs the
script and returns the same data.

```bash
cargo test -p zmail-test-support --test live_proton_harness -- --ignored --nocapture
```

`PROTON_HARNESS_MODE=native` builds the same commit, patches and overlay with
a local Go toolchain (go-proton-api asks for Go 1.26; an older `go` with
`GOTOOLCHAIN=auto` fetches it) and runs it without Docker. It's handy where
Docker is missing or cannot unpack images.

## Trusting the harness

The client must trust the harness CA, and only in tests. `zmail-proton-api`
offers that only behind its `test-harness` cargo feature, which only
`zmail-test-support` enables. `ClientConfig::for_test_harness(base_url,
ca_pem)` trusts that CA alone, without the built-in roots. It skips the
production SPKI pins and accepts only an `https://` loopback base URL. The
library reads no environment variable. The feature refuses to compile in a
release-profile build, so production builds keep the fixed API host and its
pins.

## The patches

`api-port.patch` changes only `server/cmd/server/main.go`:

- **`--api-port`**: upstream binds the API to `127.0.0.1` on a random port
  (`net/http/httptest`). That is unreachable through a Docker port mapping and
  unknowable without asking the gRPC service. With `--api-port` the API
  listens on that port on all interfaces inside the container, and the script
  publishes it on `127.0.0.1:18443` only.
- **`--tls-cert` / `--tls-key`** (required with `--api-port`): upstream serves
  TLS with Go's built-in `httptest` certificate. That certificate is a CA
  certificate (`basicConstraints CA:TRUE`), and rustls (webpki) refuses a CA
  certificate as a server's end-entity certificate (`CaUsedAsEndEntity`). The
  patch terminates TLS in a `tls.Listener` with the end-entity certificate the
  script makes for `127.0.0.1` and `localhost`.
- **The front**: that listener is served by zmail's front
  (`overlay/server/cmd/server/zmail_front.go`), which passes every request on
  to the fake server, left on its random loopback port in plain mode.
- **`--control-addr`**: where the front serves its control API (`:8081` in
  the container, published on `127.0.0.1:18081`; `127.0.0.1:18081` natively).

With none of these flags the server behaves as upstream does.

`srp-salt.patch` changes `server/backend/backend.go` and
`server/backend/api_auth.go` so the fake server's **SRP salt is 10 bytes**,
as Proton's is:

- Upstream reuses the account's 16-byte key salt as the SRP salt, both for
  the verifier (`srp.NewAuthForVerifier`) and in `/auth/v4/info`.
- Real Proton SRP salts are 10 bytes: the salt plus `"proton"` makes exactly
  the 16-byte bcrypt salt. go-srp's and proton-srp's test vectors all use 10
  bytes, and `proton-srp` (which zmail uses) refuses any other length.
- go-srp only tolerates the 16-byte salt because Go's bcrypt silently
  truncates the over-long encoded salt, so upstream's own Go client never
  noticed.

The patch uses the first 10 bytes of the account salt for SRP, through a
capped slice: go-srp appends `"proton"` to the salt it is given, and an
uncapped slice would overwrite the key salt's last six bytes. Key salts
(`/core/v4/keys/salts`) and the key passphrases stay on the full 16 bytes,
which is also what Proton uses.

When the pin moves, check that both patches still apply in order
(`git apply --check`) and that the overlay still builds. The image build and
native mode both fail loudly if a patch doesn't apply, if an overlay file
already exists upstream (the overlay only adds files) or if the overlay no
longer compiles against go-proton-api's internals.

## The front

go-proton-api's fake server has one-password accounts with no second factor,
reads send packages only to deliver to its own users, and has no way to make a
request fail on demand. Its own hooks don't reach far enough: the gRPC service
only creates users, addresses and labels, `AddStatusHook` sets a bare status
(no Proton code, no `Retry-After`, no dropped connection) and `AddCallWatcher`
is only reachable from Go in the same process. So the harness adds a front in
the same binary, built from three files in `overlay/` that are copied into the
go-proton-api tree after the patches:

- `server/cmd/server/zmail_front.go`: the front and its control API.
- `server/zmail_two_password.go` and `server/backend/zmail_two_password.go`:
  `ZmailSetLoginPassword`, which gives a user an SRP verifier for a login
  password of its own while the keys stay locked with the password the user
  was created with (two-password mode). The fake server keeps the verifier in
  an unexported field, so this is the one change that needs its packages.

The control API (`zmail_test_support::ProtonHarness` wraps every call; its
methods block, so tests call them between `block_on`s):

| Call | Does |
| --- | --- |
| `POST /users` | creates a user: `username`, `password`, and optionally `mailbox_password` (two-password mode), `totp_secret` (base32) and `human_verification` |
| `GET /totp/{username}` | the user's current TOTP code |
| `POST /human-verification/{token}` | marks a 9001 token completed, as the user finishing verify.proton.me would |
| `POST /faults` | arms a fault: `method` (empty for any), `path` (exact, or a prefix ending in `*`), `count` (default 1), and either `status` with `code`, `error` and `retry_after`, or `drop` (`before` or `after`) |
| `GET /faults`, `DELETE /faults` | the armed faults, with `count` left and `used`; or clears them |
| `GET /sent`, `DELETE /sent` | the send requests seen |
| `GET /requests`, `DELETE /requests` | every API request seen (method, path, status, whether a fault took it) |

### Sign-in scenarios

Users created through `POST /users` (not the seeded account) sign in as
Proton's accounts with those settings would:

- **TOTP**: `/auth/v4` answers with `2FA.Enabled = 1` and scope `twofactor`.
  Until `POST /auth/v4/2fa` gets a code for the current 30-second step (or one
  either side), the session can only refresh or sign out; anything else gets
  403 with code 9101. A wrong code gets 422 with code 8002 ("Incorrect login
  credentials"), the code Bridge treats a refused second factor as.
  `PROTON_HARNESS_TOTP_SECRET` (`JBSWY3DPEHPK3PXP`) is the usual test secret.
- **Two-password mode**: `/auth/v4` answers with `PasswordMode = 2`. The login
  password signs in, and only the mailbox password unlocks the keys.
- **Human verification**: `/auth/v4` answers 422 with code 9001 and
  `Details` carrying `HumanVerificationMethods: ["captcha"]` and a fresh
  `HumanVerificationToken`, as go-proton-api's `APIHVDetails` reads them. A
  retry with that token in `x-pm-human-verification-token` (and `captcha` in
  `x-pm-human-verification-token-type`) gets 9001 again until the token is
  completed through the control API, then signs in once. An unknown or used
  token gets 422 with code 12087.

The 403/9101 before the second factor and the 8002 for a wrong code are the
harness's best reading of Proton, not checked against the live API.

### Sent mail

For every draft created (`POST /mail/v4/messages`) or updated through the
front it keeps what the draft asked for, without the body: subject, sender,
To, Cc, Bcc, `ReplyTos`, ExternalID, MIME type, `ParentID` and `Action`.
For every send (`POST /mail/v4/messages/{draft ID}`) it records the status,
that draft, and each package's type, MIME type and recipients with their
schemes (1 internal, 4 clear, 8 PGP/Inline, 16 PGP/MIME, 32 clear MIME). A
package that carries its session key in the clear (`BodyKey`, the clear and
clear MIME packages) is decrypted, so a test can read the MIME Zmail built
(Reply-To, In-Reply-To, References, no Bcc). Packages encrypted to a key are
recorded by type only.

### Faults

An armed fault takes the next `count` requests that match it, before any
scenario: it answers with `status` and a Proton JSON body
`{"Code": code, "Error": error}` (no body when `code` is 0) and the
`Retry-After` header when set, or drops the connection without a TLS
close_notify, either before passing the request on (`before`: the server
never sees it) or after (`after`: the server has done what was asked, the
client never hears).

## Message fixtures

The gRPC control service creates users, addresses and labels, but no
messages. `seed/main.go` (`zmail-seed`, built into the image next to the
server) signs in as the seeded user with go-proton-api's own client,
unlocks the address keys and imports the `.eml` files listed in
`messages/manifest.json` through the API, the way Bridge imports an IMAP
`APPEND`, then stars the ones the manifest marks. `seed` runs it after the
labels exist and records each message's ID and subject under `messages` in
`state.json`. To add a fixture, add the `.eml` file and a manifest entry
(`address` is one of the account's addresses; `labels` are label or folder
names, at most one of them a folder or system label).

`messages/contacts.json` lists contacts for sending tests. `zmail-seed`
gives each one a card signed by the user keys, as Proton's clients sign
them, with the address's `X-PM-*` send settings (`sign`, `encrypt`,
`scheme`, `mime_type`) and, with `"key": true`, a freshly generated public
key. The fake server checks card signatures against the address keys when
a contact is created, so each contact is created with a clear card and
then updated to its signed card.

## Licence

go-proton-api is MIT licensed (Copyright (c) 2020 James Houlahan, Copyright
(c) 2022 Proton AG). The patches and the overlay files are under the same
licence, and the use is recorded in `about.toml` even though it is
test-only.
