# Proton Upstream Record

Zmail's native Proton Mail support (issue #237,
[ADR 0004](../adr/0004-proton-native.md)) ports code from Proton Mail
Bridge and the Go libraries it uses, and follows their behaviour closely
so Proton sees the same traffic pattern as from Bridge. This file records
which upstream revisions the ported code matches.

## Current Pin

<!-- proton-pin:start -->
| Repository | Release | Commit |
| --- | --- | --- |
| [ProtonMail/proton-bridge](https://github.com/ProtonMail/proton-bridge) | `v3.27.2` | `3e9f85aa3c676a573b64b1d90829970ded26dbfa` |
| [ProtonMail/go-proton-api](https://github.com/ProtonMail/go-proton-api) | Bridge v3.27.2 go.mod | `8a62023d3e38cb29749bcfc01bf44eafda6cec82` |
| [ProtonMail/go-srp](https://github.com/ProtonMail/go-srp) | `v0.0.7` (Bridge v3.27.2 go.mod) | `167a266a601fa1875838578be2edfbd4e97e6358` |
| [ProtonMail/gluon](https://github.com/ProtonMail/gluon) | Bridge v3.27.2 go.mod | `7e800978ab4a9942829eb6116e33ea0278c03e91` |
| [ProtonMail/gopenpgp](https://github.com/ProtonMail/gopenpgp) | `v2.10.0-proton` (Bridge v3.27.2 go.mod) | `e66eaf2252f21870add7f3dd6d782572c02ce2a8` |
<!-- proton-pin:end -->

Bridge's `go.mod` pins go-proton-api as
`v0.4.1-0.20260901104215-8a62023d3e38` and gluon as
`v0.17.1-0.20260901104218-7e800978ab4a`; the commits above are those
pseudo-versions resolved to full hashes. go-proton-api and gluon have no
release tags at those commits.

Rust crates that implement Proton protocols are pinned by `Cargo.lock`
like any other dependency, not here:

- `proton-srp` (from
  [ProtonMail/proton-crypto-rs](https://github.com/ProtonMail/proton-crypto-rs)):
  SRP proofs and the bcrypt password hashes, with the default
  `pgpinternal` feature off. Taken from a fork for now; see below.
- `pgp` (rPGP): OpenPGP, shared with ADR 0002. Taken from a fork for
  now; see below.

## Forks for RUSTSEC-2026-0387

[RUSTSEC-2026-0387](https://rustsec.org/advisories/RUSTSEC-2026-0387)
covers every `crypto-bigint` before 0.7.6 (timing side channels in
subtraction, division and Montgomery multiplication). The newest
crates.io releases of both Proton crypto dependencies still use
`crypto-bigint` 0.5.5, so Zmail takes both from forks pinned by `rev`
until upstream releases move. `deny.toml` allows both git sources. The
weekly `git-pins` workflow ([git-pins.md](./git-pins.md)) watches both
forks: the state of #573, the newest crates.io releases and the RustSec
advisories for `pgp` and `proton-srp`.

### rPGP

`pgp` is a git dependency on
[lazzurs/rpgp](https://github.com/lazzurs/rpgp) at
`a4146b4430c1bc678dceb5a2061b53af458df153` (branch
`zmail-pin-a4146b4`): `5bac6ac`, the head of upstream pull request
[rpgp/rpgp#573](https://github.com/rpgp/rpgp/pull/573) "Adopt
RustCrypto new releases" when it was pinned, plus one fix of Zmail's own
(the weekly `git-pins` report says if the head moves on from `5bac6ac`,
which `pull_request_head` in `git-pins.toml` names).

The fix, `fix(rsa): decrypt a ciphertext shorter than the modulus`: an
OpenPGP MPI drops leading zero octets, so about one RSA ciphertext in 256
reaches the decryptor shorter than the modulus. `rsa` 0.10.0 refuses any
ciphertext that is not exactly the modulus's length (RFC 8017, section
7.2.2, step 1; 0.10.0-rc.19 did not), so #573's head fails to decrypt
those messages ("missing key"). The fix pads the ciphertext back out, as
rPGP already does for short RSA signatures. It is not upstream yet: when
#573 moves on, carry the commit onto the new head (or drop it once
upstream has an equivalent) and keep `zmail-proton-api`'s
`an_rsa_ciphertext_shorter_than_the_modulus_decrypts` passing.

Each pin gets its own branch on the fork, and older branches stay, so the
commit every released Zmail was built from can still be fetched. #573's
head is rebased onto upstream's `main` from time to time, so a new head is
usually not a fast-forward of the old one. Push it to the fork as a new
branch named after the commit; don't force-push an existing branch.

| Branch | Commit | Based on |
| --- | --- | --- |
| `zmail/rustcrypto-0.14` | `696fe2f437e4` | `136e5c8` (just after `pgp` 0.21.0) |
| `zmail-pin-5bac6ac` | `5bac6ac4c0ed` | `7f9b04a` (`pgp` 0.21.1 without its release commit) |
| `zmail-pin-a4146b4` (current) | `a4146b4430c1` | `5bac6ac` plus the short RSA ciphertext fix |

Why: `pgp` 0.21.1, the newest release, depends on `crypto-bigint` 0.5.5
(through `cx448` and the `elliptic-curve` 0.13 curves); upstream ignores
RUSTSEC-2026-0387 until #573 lands. #573 moves rPGP to the RustCrypto 0.14
stack (`crypto-bigint` 0.7, `elliptic-curve` 0.14, `rsa` 0.10,
`curve25519-dalek` 5, `rand` 0.10). Zmail builds it with crates.io `rsa`
0.10.0 and `crypto-bigint` 0.7.11. Since the rebase, #573 no longer
carries a `[patch.crates-io]` for `rsa`. `deny.toml` allows the fork's git
source.

`rsa` 0.10.0 brings PKCS#1 v1.5 implicit rejection (an invalid padding
decrypts to deterministic synthetic plaintext instead of an error), which
RustSec counts as the fix for RUSTSEC-2023-0071 (Marvin), so `deny.toml`
and CI no longer ignore that advisory. rPGP enables `rsa` without its
`getrandom` feature, which would leave RSA decryption and signing
unblinded; Zmail's workspace `Cargo.toml` turns it on and feature
unification applies it to rPGP's `rsa` (#681, ADR 0004). Keep that entry
when moving back to a crates.io `pgp`, unless the release turns the
feature on itself.

Zmail hands rPGP (and the proton-srp fork below) a `rand` 0.10 RNG;
the workspace `rand` is 0.10 throughout.

To move back once a `pgp` release on crates.io contains #573 and decrypts
a short RSA ciphertext (the fix above, or upstream's own):

1. Set `pgp = { version = "<release>", default-features = false }` in
   the root `Cargo.toml` and run `cargo update -p pgp`.
2. Remove `https://github.com/lazzurs/rpgp` from `allow-git` in
   `deny.toml`.
3. Check that release still takes `rand` 0.10, the workspace `rand`.
4. Run the workspace tests (the key, unlock, sign, encrypt and send
   package tests in `zmail-proton-api`) and the Proton harness, then
   remove this section and update ADR 0004's crypto section.

### proton-srp

`proton-srp` is a git dependency on
[lazzurs/proton-crypto-rs](https://github.com/lazzurs/proton-crypto-rs)
at `95455e84a43b12124dfd6febac3875d212797038` (branch
`zmail/crypto-bigint-0.7`): upstream `c468e282625206eda9b48d539949e6183b1da32a`
(proton-srp 0.8.4) plus one commit that ports only `proton-srp` to
`crypto-bigint` 0.7.6 and `rand` 0.10.

Why: `proton-srp` 0.8.4, the newest release, depends on `crypto-bigint`
0.5.5 and runs SRP's modular arithmetic on the hashed password and the
ephemeral secrets with it. Upstream's repository is a read-only mirror
that takes no pull requests or issues; the problem is reported to Proton
through security@protonmail.com.

The port keeps to `crypto-bigint`'s constant-time operations
(`FixedMontyForm` `pow`/`mul`/`sub`, `rem`, `rem_wide`, `is_zero`, the
constant-time comparisons). The one `_vartime` call is
`random_mod_vartime` for the ephemeral secrets: 0.7 renamed 0.5's
rejection-sampling `random_mod` to it, and its time depends only on the
public modulus and rejected draws. The commit message gives the reasoning
for each call. Upstream's test vectors pass unchanged, and so do Zmail's
copies in `crates/zmail-proton-api/src/srp_vectors.rs`, whose replay RNG
now implements `rand_core` 0.10's traits. The fork needs Rust 1.87
(`crypto-bigint` 0.7.6's MSRV), which Zmail's toolchain exceeds.

To move back once a crates.io `proton-srp` release no longer depends on
`crypto-bigint` 0.5:

1. Set `proton-srp = { version = "<release>", default-features = false }`
   in the root `Cargo.toml` and run `cargo update -p proton-srp`.
2. Remove `https://github.com/lazzurs/proton-crypto-rs` from `allow-git`
   in `deny.toml`. Check that the `[[licenses.clarify]]` entry for
   `proton-srp` still matches the published licence file.
3. Match `ReplayRng` in `srp_vectors.rs` to the `rand_core` version that
   release takes, and run the SRP vectors, the workspace tests and the
   Proton harness.
4. Remove this section and update ADR 0004's crypto section.

## Licences

| Repository | Licence | How Zmail uses it |
| --- | --- | --- |
| proton-bridge | GPL-3.0-or-later | Ported under GPL-3.0-only (Zmail's licence), keeping "Copyright (c) Proton AG" and a dated modification notice in each file |
| go-proton-api | MIT | Ported; MIT notice in each file and in `crates/zmail-proton-api/LICENSE-MIT` |
| go-srp | MIT | Test vectors and the modulus-signature check; MIT notice kept |
| gluon | MIT | Reference only so far (Bridge's IMAP layer); nothing ported |
| gopenpgp | MIT | Reference for key-unlock semantics; nothing ported |
| proton-crypto-rs | MIT | `proton-srp` as a dependency; its manifest only names a licence file, so `deny.toml` clarifies it as MIT |

`about.toml` lists every ported source file with its upstream and
licence, because cargo-about only lists crates.

## Ported Files

[`proton-ports.toml`](proton-ports.toml) maps each ported Zmail file to
the upstream file (or directory, with a trailing `/`) it follows:

```toml
[[port]]
repo = "go-proton-api"        # a repository name from the pin table
upstream = "manager.go"       # path in that repository at the pinned commit
local = "crates/zmail-proton-api/src/manager.rs"
```

Every Rust file ported from upstream also starts with a header naming the
upstream path and pinned commit, the upstream copyright and licence, and
what Zmail changed. Keep the header and the manifest entry in step when
porting more code.

## Upstream Check

A weekly workflow compares the pinned commits with upstream's newest
Bridge release and the go-proton-api revision it uses. When any upstream
path in `proton-ports.toml` changed after its pin, it opens (or
updates) an issue listing the changed files with links to the upstream
diffs. Someone then ports the changes and moves the pin table above in
the same pull request.

Things that need extra attention on every bump:

- **TLS pins.** `internal/dialer/dialer_pinning.go` in Bridge holds the
  API's SPKI pins; `crates/zmail-proton-api/src/pins.txt` must hold the
  same `pin-sha256` lines. The check compares every local port of that
  file that holds `pin-sha256="..."` lines, so `pinning.rs` (the verifier,
  whose tests quote pins in Rust strings) is not compared.
- **Error codes and retry rules** in go-proton-api's `response.go` and
  `manager_builder.go`.
- **The modulus signing key** in go-srp's `srp.go`, if it ever rotates.

## History

- **October 20, 2026 (issue #237):** first pin, Bridge `v3.27.1`.
- **October 24, 2026:** `pgp` and `proton-srp` moved to the forks above
  (RUSTSEC-2026-0387).
- **November 29, 2026 (issue #314):** Bridge `v3.27.2` (`3e9f85a`). Its
  one code change adds the oo7 secret service to Bridge's Linux keychain
  helper (`pkg/keychain/helper_linux.go`, BRIDGE-699), which Zmail does not
  port (Zmail keeps its secrets through `zmail-security`). No ported file,
  no SPKI pin and no ProtonMail module in `go.mod` changed; go-proton-api,
  go-srp, gluon and gopenpgp stay where they were. `BRIDGE_VERSION`
  follows the pin (ADR 0004), so the app version Zmail sends moves to
  `<os>-bridge@3.27.2`.
- **December 1, 2026 (issue #638):** `pgp` moved to `5bac6ac`, the head of
  rpgp/rpgp#573 after it was rebased onto `pgp` 0.21.1, on the new fork
  branch `zmail-pin-5bac6ac`. That brings in 0.21.1's fixes for
  [GHSA-v7wh-x8v3-vgrv](https://github.com/rpgp/rpgp/security/advisories/GHSA-v7wh-x8v3-vgrv)
  (high: a PKESK whose RSA plaintext is empty panicked the decryptor) and
  [GHSA-h834-358q-rx97](https://github.com/rpgp/rpgp/security/advisories/GHSA-h834-358q-rx97)
  (medium: `Message::verify` accepted signatures that are not over a
  document), and `rsa` 0.10.0 in place of 0.10.0-rc.19. `zmail-proton-api`
  has a regression test for GHSA-v7wh with an RSA key.
- **December 1, 2026:** `pgp` moved to `a4146b4` (branch
  `zmail-pin-a4146b4`), `5bac6ac` plus a fix of Zmail's own: since
  `rsa` 0.10.0 (above), about one message in 256 encrypted to an RSA key
  failed to decrypt with "missing key", whenever its RSA ciphertext began
  with a zero octet. Found by the flaky positive control in
  `a_short_rsa_session_key_is_an_error_not_a_panic`.
