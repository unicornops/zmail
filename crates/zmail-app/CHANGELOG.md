# Changelog

## [0.66.0](https://github.com/unicornops/zmail/compare/v0.65.12...v0.66.0) (2026-12-03)


### Features

* **ui:** allow unbinding keys with null and protect Esc in the keymap file ([#727](https://github.com/unicornops/zmail/issues/727)) ([ebb7d34](https://github.com/unicornops/zmail/commit/ebb7d349b27c45ff5adae068099869de76ff33be)), closes [#644](https://github.com/unicornops/zmail/issues/644)

## [0.65.12](https://github.com/unicornops/zmail/compare/v0.65.11...v0.65.12) (2026-12-03)


### Bug Fixes

* **proton:** unlock a changed address's keys again and say why a body download failed ([#725](https://github.com/unicornops/zmail/issues/725)) ([0c022ed](https://github.com/unicornops/zmail/commit/0c022edd0b467a48df37b7da55b1e6b655c3c241)), closes [#718](https://github.com/unicornops/zmail/issues/718)

## [0.65.11](https://github.com/unicornops/zmail/compare/v0.65.10...v0.65.11) (2026-12-03)


### Performance Improvements

* **store:** gather planner statistics in the background and pin the hot plans ([#722](https://github.com/unicornops/zmail/issues/722)) ([8d9887f](https://github.com/unicornops/zmail/commit/8d9887fa9dc2d9661ddf834472c1787df358e715)), closes [#650](https://github.com/unicornops/zmail/issues/650)

## [0.65.10](https://github.com/unicornops/zmail/compare/v0.65.9...v0.65.10) (2026-12-03)


### Bug Fixes

* **store:** keep outbox names and re-read Message-IDs in step with the address history ([#720](https://github.com/unicornops/zmail/issues/720)) ([0f0f926](https://github.com/unicornops/zmail/commit/0f0f926d1de735adc97d7a9f19d9468f76149970)), closes [#709](https://github.com/unicornops/zmail/issues/709)

## [0.65.9](https://github.com/unicornops/zmail/compare/v0.65.8...v0.65.9) (2026-12-03)


### Bug Fixes

* **proton:** show a key unlock failure in the account status and Copy Diagnostics ([#717](https://github.com/unicornops/zmail/issues/717)) ([71fa90f](https://github.com/unicornops/zmail/commit/71fa90fd9d5438e9aa11409efbdad5e338c2267b)), closes [#704](https://github.com/unicornops/zmail/issues/704)

## [0.65.8](https://github.com/unicornops/zmail/compare/v0.65.7...v0.65.8) (2026-12-03)


### Bug Fixes

* **tui:** download a conversation's bodies again after a cut-short or failed download ([#715](https://github.com/unicornops/zmail/issues/715)) ([8d5c7a6](https://github.com/unicornops/zmail/commit/8d5c7a6fefa54c41d59657f168575bf2becfe3fc)), closes [#665](https://github.com/unicornops/zmail/issues/665)

## [0.65.7](https://github.com/unicornops/zmail/compare/v0.65.6...v0.65.7) (2026-12-03)


### Performance Improvements

* **ui:** write window changes on a background writer ([#713](https://github.com/unicornops/zmail/issues/713)) ([2c649ec](https://github.com/unicornops/zmail/commit/2c649ecc95107dc6075c4215a5978297abc5f294))

## [0.65.6](https://github.com/unicornops/zmail/compare/v0.65.5...v0.65.6) (2026-12-02)


### Performance Improvements

* **store:** write a full snapshot in short transactions ([#711](https://github.com/unicornops/zmail/issues/711)) ([18e755b](https://github.com/unicornops/zmail/commit/18e755bd915c056fdef41993494204b82ce00657))

## [0.65.5](https://github.com/unicornops/zmail/compare/v0.65.4...v0.65.5) (2026-12-02)


### Performance Improvements

* **store:** follow a send that stops without being sent in the address history ([#708](https://github.com/unicornops/zmail/issues/708)) ([2552845](https://github.com/unicornops/zmail/commit/25528456d6c576fd2751cd6ae4fbb75ffdfc1ddf))

## [0.65.4](https://github.com/unicornops/zmail/compare/v0.65.3...v0.65.4) (2026-12-02)


### Performance Improvements

* **store:** take mail out of the address history without rebuilding it ([#706](https://github.com/unicornops/zmail/issues/706)) ([00d01cb](https://github.com/unicornops/zmail/commit/00d01cb25c04bece60c0629fa2e341ea8c6511b2))

## [0.65.3](https://github.com/unicornops/zmail/compare/v0.65.2...v0.65.3) (2026-12-02)


### Bug Fixes

* **proton:** say why a key unlock failed instead of always "mailbox password is wrong" ([#703](https://github.com/unicornops/zmail/issues/703)) ([2bd2d2c](https://github.com/unicornops/zmail/commit/2bd2d2c218274d0089d1d5192ce2abead0498a2d)), closes [#694](https://github.com/unicornops/zmail/issues/694)

## [0.65.2](https://github.com/unicornops/zmail/compare/v0.65.1...v0.65.2) (2026-12-02)


### Bug Fixes

* **proton:** blind RSA decryption and signing in rPGP ([#700](https://github.com/unicornops/zmail/issues/700)) ([0dc40dd](https://github.com/unicornops/zmail/commit/0dc40dd8f599b4e75065eca39d1c352bdda181ab)), closes [#681](https://github.com/unicornops/zmail/issues/681)

## [0.65.1](https://github.com/unicornops/zmail/compare/v0.65.0...v0.65.1) (2026-12-02)


### Performance Improvements

* **store:** move the list's anchors with a change instead of dropping them ([#690](https://github.com/unicornops/zmail/issues/690)) ([c1813ef](https://github.com/unicornops/zmail/commit/c1813efdc9e0e0df590d8987863080ac8c6cacc2))

## [0.65.0](https://github.com/unicornops/zmail/compare/v0.64.0...v0.65.0) (2026-12-02)


### Features

* **outbox:** warn before forgetting saved keys, and forget them from the terminal UI ([#654](https://github.com/unicornops/zmail/issues/654)) ([e44affa](https://github.com/unicornops/zmail/commit/e44affa0b856880b0e30759d20d8227cd57c8118))

## [0.64.0](https://github.com/unicornops/zmail/compare/v0.63.1...v0.64.0) (2026-12-02)


### Features

* **tui:** open mailto: links in Message Text on the Compose screen ([#674](https://github.com/unicornops/zmail/issues/674)) ([4fc9e57](https://github.com/unicornops/zmail/commit/4fc9e57f49fe0ad696c2e05e9f77ad0f1f7c9269))

## [0.63.1](https://github.com/unicornops/zmail/compare/v0.63.0...v0.63.1) (2026-12-02)


### Performance Improvements

* **search:** leave a short last word out of live search until a pause ([#672](https://github.com/unicornops/zmail/issues/672)) ([8267a5a](https://github.com/unicornops/zmail/commit/8267a5a05494a926b8779ac414616ac710b6efbc))

## [0.63.0](https://github.com/unicornops/zmail/compare/v0.62.2...v0.63.0) (2026-12-02)


### Features

* **accounts:** edit custom OAuth servers, ask about DNS servers in the form ([#669](https://github.com/unicornops/zmail/issues/669)) ([60709ea](https://github.com/unicornops/zmail/commit/60709ea5008da09d351f7018cd8f963ce5e3ea4c))

## [0.62.2](https://github.com/unicornops/zmail/compare/v0.62.1...v0.62.2) (2026-12-01)


### Bug Fixes

* **proton:** decrypt mail whose RSA ciphertext is shorter than the modulus ([#692](https://github.com/unicornops/zmail/issues/692)) ([fd8ee06](https://github.com/unicornops/zmail/commit/fd8ee06fe86dfcdf1f4bac59bc36e4f0f980ca6a))

## [0.62.1](https://github.com/unicornops/zmail/compare/v0.62.0...v0.62.1) (2026-12-01)


### Bug Fixes

* **reader:** say when a conversation has more to download ([#664](https://github.com/unicornops/zmail/issues/664)) ([84b6849](https://github.com/unicornops/zmail/commit/84b68499e52d36f537fff3c805232f2474fa0117))

## [0.62.0](https://github.com/unicornops/zmail/compare/v0.61.0...v0.62.0) (2026-12-01)


### Features

* **cli:** pretty --json on a terminal, and more fields ([#676](https://github.com/unicornops/zmail/issues/676)) ([92b920d](https://github.com/unicornops/zmail/commit/92b920d7c366fbbc9d7ed36e6f298337cd48639a))

## [0.61.0](https://github.com/unicornops/zmail/compare/v0.60.13...v0.61.0) (2026-12-01)


### Features

* **mailto:** keep a link until the first account exists and bring the running window forward ([#673](https://github.com/unicornops/zmail/issues/673)) ([809f671](https://github.com/unicornops/zmail/commit/809f6715d9dc8a131d5f8d17171ce5f6d75defb4))

## [0.60.13](https://github.com/unicornops/zmail/compare/v0.60.12...v0.60.13) (2026-12-01)


### Bug Fixes

* **tui,setup:** plain refusals, Outbox sign-in and SMTP AUTH wording ([#668](https://github.com/unicornops/zmail/issues/668)) ([3a83070](https://github.com/unicornops/zmail/commit/3a83070b59118d4ae8c384f6da60922b44d72f05))

## [0.60.12](https://github.com/unicornops/zmail/compare/v0.60.11...v0.60.12) (2026-12-01)


### Bug Fixes

* **imap:** stop before LOGIN when LOGINDISABLED is still listed over TLS ([#667](https://github.com/unicornops/zmail/issues/667)) ([ca6bb1e](https://github.com/unicornops/zmail/commit/ca6bb1e5120aa4f37c9606975b4cdff2c812a676))

## [0.60.11](https://github.com/unicornops/zmail/compare/v0.60.10...v0.60.11) (2026-12-01)


### Bug Fixes

* **jmap:** narrow Flagged, nested folder and -in: searches with a remembered fallback ([#666](https://github.com/unicornops/zmail/issues/666)) ([640ce69](https://github.com/unicornops/zmail/commit/640ce69cb0f9a2e9651e3f5ea0af4548d0a1c3b2))
* **proton:** carry on through an event backlog and past a label it cannot list ([#662](https://github.com/unicornops/zmail/issues/662)) ([1adfed6](https://github.com/unicornops/zmail/commit/1adfed60cb9f2076c795d2c815d04e725f57f943))

## [0.60.10](https://github.com/unicornops/zmail/compare/v0.60.9...v0.60.10) (2026-12-01)


### Bug Fixes

* **deps:** move rPGP to the rebased #573 head for GHSA-v7wh-x8v3-vgrv and GHSA-h834-358q-rx97 ([#680](https://github.com/unicornops/zmail/issues/680)) ([e6280cb](https://github.com/unicornops/zmail/commit/e6280cb06af0ed189fd33f09c0f27b3414900748))

## [0.60.9](https://github.com/unicornops/zmail/compare/v0.60.8...v0.60.9) (2026-12-01)


### Bug Fixes

* **jmap:** download an evicted body again when its message is opened ([#663](https://github.com/unicornops/zmail/issues/663)) ([616b72d](https://github.com/unicornops/zmail/commit/616b72d2a529e960c6aec294b2c86d1667d6b334))

## [0.60.8](https://github.com/unicornops/zmail/compare/v0.60.7...v0.60.8) (2026-12-01)


### Performance Improvements

* **store,ui:** count Flagged by index and read the sidebar's counts off the UI thread after a change ([#661](https://github.com/unicornops/zmail/issues/661)) ([1acfea8](https://github.com/unicornops/zmail/commit/1acfea8b8170a429369747ea0a6232dcf7c11cbb))

## [0.60.7](https://github.com/unicornops/zmail/compare/v0.60.6...v0.60.7) (2026-12-01)


### Bug Fixes

* **security:** unsubscribe through the system proxy as Zmail, and bind the OAuth listener first ([#655](https://github.com/unicornops/zmail/issues/655)) ([84a0208](https://github.com/unicornops/zmail/commit/84a0208c1234f655386fff2075c462cb7fd4ae2f))

## [0.60.6](https://github.com/unicornops/zmail/compare/v0.60.5...v0.60.6) (2026-12-01)


### Bug Fixes

* **proton:** check the envelope when sending, and lock sessions per account ([#653](https://github.com/unicornops/zmail/issues/653)) ([dba506f](https://github.com/unicornops/zmail/commit/dba506fef75b12c6f3477cff694b25bbea66afd2))

## [0.60.5](https://github.com/unicornops/zmail/compare/v0.60.4...v0.60.5) (2026-12-01)


### Bug Fixes

* **security:** wipe jmap-wire credentials and OAuth2 tokens after use ([#652](https://github.com/unicornops/zmail/issues/652)) ([6d0efb3](https://github.com/unicornops/zmail/commit/6d0efb3de0945218e7eecec79ce53c940d53cbb1))

## [0.60.4](https://github.com/unicornops/zmail/compare/v0.60.3...v0.60.4) (2026-11-30)


### Bug Fixes

* **deps:** move GPUI to the last head of Zed PR #62379 ([#634](https://github.com/unicornops/zmail/issues/634)) ([e2776a8](https://github.com/unicornops/zmail/commit/e2776a8d30aff73b1baa83dd51479b1c10a35579))

## [0.60.3](https://github.com/unicornops/zmail/compare/v0.60.2...v0.60.3) (2026-11-30)


### Performance Improvements

* **ui:** read the periodic store refresh off the UI thread ([#635](https://github.com/unicornops/zmail/issues/635)) ([d153de0](https://github.com/unicornops/zmail/commit/d153de0596dbd97f772b7fcf3accea5775bddcb0))

## [0.60.2](https://github.com/unicornops/zmail/compare/v0.60.1...v0.60.2) (2026-11-30)


### Performance Improvements

* **store:** count the Reminders view from its reminders, not every thread ([#630](https://github.com/unicornops/zmail/issues/630)) ([0afdae0](https://github.com/unicornops/zmail/commit/0afdae0b8c39e7206623fd92a4a0bf1344aee4bf))

## [0.60.1](https://github.com/unicornops/zmail/compare/v0.60.0...v0.60.1) (2026-11-30)


### Performance Improvements

* **store:** the sync write after an Archive no longer rebuilds the address history ([#627](https://github.com/unicornops/zmail/issues/627)) ([3888a5a](https://github.com/unicornops/zmail/commit/3888a5a84506b8d847756f714373055e28dbd2d8))

## [0.60.0](https://github.com/unicornops/zmail/compare/v0.59.0...v0.60.0) (2026-11-30)


### Features

* **imap:** automatic replies through ManageSieve and a Sieve vacation script ([#621](https://github.com/unicornops/zmail/issues/621)) ([64616bc](https://github.com/unicornops/zmail/commit/64616bc1b77b54c71273d7b95e62d9431e9821f9))

## [0.59.0](https://github.com/unicornops/zmail/compare/v0.58.0...v0.59.0) (2026-11-30)


### Features

* **reminders:** remind me if no reply, kept on this device ([#618](https://github.com/unicornops/zmail/issues/618)) ([750e7bc](https://github.com/unicornops/zmail/commit/750e7bc52965d2c4a41c8848b36a57c409319b5c))

## [0.58.0](https://github.com/unicornops/zmail/compare/v0.57.0...v0.58.0) (2026-11-30)


### Features

* **tui:** snooze, the Snoozed view and Unsnooze in the terminal UI ([#620](https://github.com/unicornops/zmail/issues/620)) ([b7e2d64](https://github.com/unicornops/zmail/commit/b7e2d64fa061465224364144db33589c11aa2d07))

## [0.57.0](https://github.com/unicornops/zmail/compare/v0.56.0...v0.57.0) (2026-11-30)


### Features

* **outbox:** send later, held in the local outbox until its time ([#615](https://github.com/unicornops/zmail/issues/615)) ([70f2f7f](https://github.com/unicornops/zmail/commit/70f2f7f031109c102072db43acb7a21567e515af))

## [0.56.0](https://github.com/unicornops/zmail/compare/v0.55.0...v0.56.0) (2026-11-30)


### Features

* **snooze:** snooze conversations into a Snoozed folder, back to the Inbox unread ([#613](https://github.com/unicornops/zmail/issues/613)) ([cf10582](https://github.com/unicornops/zmail/commit/cf105827080df1eeed6e1c39cd7144ade029b47d))

## [0.55.0](https://github.com/unicornops/zmail/compare/v0.54.0...v0.55.0) (2026-11-30)


### Features

* **accounts:** automatic replies for JMAP accounts ([#611](https://github.com/unicornops/zmail/issues/611)) ([c85046d](https://github.com/unicornops/zmail/commit/c85046dc51444327fb068dc666a85ed3eb699e53))

## [0.54.0](https://github.com/unicornops/zmail/compare/v0.53.0...v0.54.0) (2026-11-29)


### Features

* **compose:** message templates kept on this device ([#609](https://github.com/unicornops/zmail/issues/609)) ([5384a28](https://github.com/unicornops/zmail/commit/5384a286967e3894bde3f782f0a635c96a210727))

## [0.53.0](https://github.com/unicornops/zmail/compare/v0.52.1...v0.53.0) (2026-11-29)


### Features

* **reader:** one-click unsubscribe, after asking ([#607](https://github.com/unicornops/zmail/issues/607)) ([40cb031](https://github.com/unicornops/zmail/commit/40cb031a6301108bba1289592913fea7f9743d23))

## [0.52.1](https://github.com/unicornops/zmail/compare/v0.52.0...v0.52.1) (2026-11-29)


### Bug Fixes

* **deps:** move curve25519-dalek to 5.1.0 for RUSTSEC-2026-0620 ([#608](https://github.com/unicornops/zmail/issues/608)) ([b97d2cc](https://github.com/unicornops/zmail/commit/b97d2cc48dd7c00f3afd9ab6a64e8d8a92373419))

## [0.52.0](https://github.com/unicornops/zmail/compare/v0.51.0...v0.52.0) (2026-11-29)


### Features

* **privacy:** count images that look like trackers in the reader ([#605](https://github.com/unicornops/zmail/issues/605)) ([1724848](https://github.com/unicornops/zmail/commit/1724848c96a400359e63428495cf481d6a0a7388))

## [0.51.0](https://github.com/unicornops/zmail/compare/v0.50.0...v0.51.0) (2026-11-29)


### Features

* **sync:** reconnect the mail watchers on resume and network-up events ([#601](https://github.com/unicornops/zmail/issues/601)) ([35cc51d](https://github.com/unicornops/zmail/commit/35cc51d4a60a0dbbbaf7219a737075f3e2afe609))

## [0.50.0](https://github.com/unicornops/zmail/compare/v0.49.4...v0.50.0) (2026-11-29)


### Features

* **security:** show the mail server's SPF, DKIM and DMARC checks in the sender banner ([#599](https://github.com/unicornops/zmail/issues/599)) ([23fbcb4](https://github.com/unicornops/zmail/commit/23fbcb4a819fc481c5e0a93534200bfd2f1a65ff))

## [0.49.4](https://github.com/unicornops/zmail/compare/v0.49.3...v0.49.4) (2026-11-29)


### Bug Fixes

* **jmap:** send in: searches to James as single-condition queries ([#597](https://github.com/unicornops/zmail/issues/597)) ([4a21100](https://github.com/unicornops/zmail/commit/4a2110035b48e06bdaf87824ac4be50e36d81f08))

## [0.49.3](https://github.com/unicornops/zmail/compare/v0.49.2...v0.49.3) (2026-11-29)


### Bug Fixes

* close five of the Phase 4/5 small gaps (#205) ([#596](https://github.com/unicornops/zmail/issues/596)) ([3e8294e](https://github.com/unicornops/zmail/commit/3e8294e9199293285c9d8e1e327d74c22ede846a))

## [0.49.2](https://github.com/unicornops/zmail/compare/v0.49.1...v0.49.2) (2026-11-29)


### Bug Fixes

* close the small gaps of the Phase 3 follow-ups (#187) ([#592](https://github.com/unicornops/zmail/issues/592)) ([cb2a03d](https://github.com/unicornops/zmail/commit/cb2a03d4997dab690e4f7ccabd0d4a2982021ec1))

## [0.49.1](https://github.com/unicornops/zmail/compare/v0.49.0...v0.49.1) (2026-11-29)


### Bug Fixes

* **proton:** move to Bridge v3.27.2 and send its app version ([#591](https://github.com/unicornops/zmail/issues/591)) ([0d57bf9](https://github.com/unicornops/zmail/commit/0d57bf9d6597be8a84a4d21c654c36bf2bcbe8f9))

## [0.49.0](https://github.com/unicornops/zmail/compare/v0.48.1...v0.49.0) (2026-11-29)


### Features

* **search:** JMAP background indexing and #170's other search follow-ups ([#587](https://github.com/unicornops/zmail/issues/587)) ([5f8dfe5](https://github.com/unicornops/zmail/commit/5f8dfe5eea8a5db3fc649f0aea008984ee79bf9d))

## [0.48.1](https://github.com/unicornops/zmail/compare/v0.48.0...v0.48.1) (2026-11-29)


### Performance Improvements

* **store:** seek deep list pages from cached anchors ([#586](https://github.com/unicornops/zmail/issues/586)) ([54b0e92](https://github.com/unicornops/zmail/commit/54b0e9208539c7a1d4a3f75332d7832505958622))

## [0.48.0](https://github.com/unicornops/zmail/compare/v0.47.1...v0.48.0) (2026-11-29)


### Features

* **ui:** reading pane below the message list ([#582](https://github.com/unicornops/zmail/issues/582)) ([9d0140b](https://github.com/unicornops/zmail/commit/9d0140b662db5cec2e43029217d2628e89314ea0)), closes [#223](https://github.com/unicornops/zmail/issues/223)

## [0.47.1](https://github.com/unicornops/zmail/compare/v0.47.0...v0.47.1) (2026-11-29)


### Bug Fixes

* **deps:** Bump the cargo-minor-and-patch group across 1 directory with 5 updates ([#564](https://github.com/unicornops/zmail/issues/564)) ([874a17e](https://github.com/unicornops/zmail/commit/874a17e22c5babbc015cdc9e05ff2c3140fdd80c))

## [0.47.0](https://github.com/unicornops/zmail/compare/v0.46.0...v0.47.0) (2026-11-29)


### Features

* privacy mode in both frontends (#501) ([#580](https://github.com/unicornops/zmail/issues/580)) ([8c546ff](https://github.com/unicornops/zmail/commit/8c546ff34a431ed048eb02402bad3476ec152b88))

## [0.46.0](https://github.com/unicornops/zmail/compare/v0.45.0...v0.46.0) (2026-11-29)


### Features

* **ui:** a user keymap file for the desktop app ([#578](https://github.com/unicornops/zmail/issues/578)) ([6f84f87](https://github.com/unicornops/zmail/commit/6f84f87fed9b87c469d56fc43e00a433776cd746)), closes [#470](https://github.com/unicornops/zmail/issues/470)

## [0.45.0](https://github.com/unicornops/zmail/compare/v0.44.1...v0.45.0) (2026-11-29)


### Features

* **cli:** a --json output mode for scripts ([#576](https://github.com/unicornops/zmail/issues/576)) ([11bb4fe](https://github.com/unicornops/zmail/commit/11bb4fe7eddf088341931390db9321f55c6b2e56)), closes [#468](https://github.com/unicornops/zmail/issues/468)

## [0.44.1](https://github.com/unicornops/zmail/compare/v0.44.0...v0.44.1) (2026-11-28)


### Bug Fixes

* **ui:** name Zmail, drop em dashes and say store refusals plainly ([#571](https://github.com/unicornops/zmail/issues/571)) ([00587f1](https://github.com/unicornops/zmail/commit/00587f14a0d6ea7b7a849cb315733536965f3b29)), closes [#473](https://github.com/unicornops/zmail/issues/473)

## [0.44.0](https://github.com/unicornops/zmail/compare/v0.43.0...v0.44.0) (2026-11-28)


### Features

* **ui:** let notifications show only "New mail" ([#569](https://github.com/unicornops/zmail/issues/569)) ([0af6c7b](https://github.com/unicornops/zmail/commit/0af6c7b6caf50954ece32834635f2c435f032bdf))

## [0.43.0](https://github.com/unicornops/zmail/compare/v0.42.0...v0.43.0) (2026-11-28)


### Features

* **onboarding:** sign OAuth2 accounts in and test them before saving ([#567](https://github.com/unicornops/zmail/issues/567)) ([0f0befe](https://github.com/unicornops/zmail/commit/0f0befe2ec4caedabf7cfcdfc2369ef97de9d787)), closes [#226](https://github.com/unicornops/zmail/issues/226)

## [0.42.0](https://github.com/unicornops/zmail/compare/v0.41.0...v0.42.0) (2026-11-28)


### Features

* **imap:** STARTTLS on port 143, with no fallback to clear text ([#565](https://github.com/unicornops/zmail/issues/565)) ([b999cbb](https://github.com/unicornops/zmail/commit/b999cbb1486f4aa6c0bd278897266b2dadf3ba28))

## [0.41.0](https://github.com/unicornops/zmail/compare/v0.40.1...v0.41.0) (2026-11-28)


### Features

* **accounts:** edit the server settings of an existing account ([#562](https://github.com/unicornops/zmail/issues/562)) ([01c63a4](https://github.com/unicornops/zmail/commit/01c63a460c681afd46b1f4bf9b0309c65ef50f1e)), closes [#469](https://github.com/unicornops/zmail/issues/469)

## [0.40.1](https://github.com/unicornops/zmail/compare/v0.40.0...v0.40.1) (2026-11-28)


### Performance Improvements

* **proton:** time each backfill stretch's requests and show the download rate ([#560](https://github.com/unicornops/zmail/issues/560)) ([3737a29](https://github.com/unicornops/zmail/commit/3737a29cb5b19a5ee6d6841d4fd46c350afcf6ea))

## [0.40.0](https://github.com/unicornops/zmail/compare/v0.39.0...v0.40.0) (2026-11-28)


### Features

* **tui:** sign in to Proton again without removing the account ([#553](https://github.com/unicornops/zmail/issues/553)) ([e62cca4](https://github.com/unicornops/zmail/commit/e62cca41be2e72808afd1e6b281a4791ef881d24)), closes [#465](https://github.com/unicornops/zmail/issues/465)

## [0.39.0](https://github.com/unicornops/zmail/compare/v0.38.2...v0.39.0) (2026-11-28)


### Features

* **proton:** sign in again while the session is still live ([#551](https://github.com/unicornops/zmail/issues/551)) ([369abde](https://github.com/unicornops/zmail/commit/369abdee45159c068c0c1877fbd005e597366246)), closes [#464](https://github.com/unicornops/zmail/issues/464)

## [0.38.2](https://github.com/unicornops/zmail/compare/v0.38.1...v0.38.2) (2026-11-28)


### Bug Fixes

* **proton:** remember pinned recipient keys locally ([#549](https://github.com/unicornops/zmail/issues/549)) ([62c1e12](https://github.com/unicornops/zmail/commit/62c1e12efb3b234485865d54e59d568dac6315c1)), closes [#463](https://github.com/unicornops/zmail/issues/463)

## [0.38.1](https://github.com/unicornops/zmail/compare/v0.38.0...v0.38.1) (2026-11-28)


### Bug Fixes

* **security:** keep Windows crash dumps free of the store key and mail ([#547](https://github.com/unicornops/zmail/issues/547)) ([791a076](https://github.com/unicornops/zmail/commit/791a0760dfab3d3c4dda40f639dbe4ce071fbbe0)), closes [#467](https://github.com/unicornops/zmail/issues/467)

## [0.38.0](https://github.com/unicornops/zmail/compare/v0.37.8...v0.38.0) (2026-11-28)


### Features

* **setup:** ask before using servers DNS points outside the mail domain ([#545](https://github.com/unicornops/zmail/issues/545)) ([367a0f2](https://github.com/unicornops/zmail/commit/367a0f25c123e82216fa3448e1ae7d7b0325aa5d)), closes [#466](https://github.com/unicornops/zmail/issues/466)

## [0.37.8](https://github.com/unicornops/zmail/compare/v0.37.7...v0.37.8) (2026-11-28)


### Bug Fixes

* **security:** one TLS trust store for IMAP, SMTP, JMAP and OAuth ([#543](https://github.com/unicornops/zmail/issues/543)) ([a832a96](https://github.com/unicornops/zmail/commit/a832a96a3c8563f8823df9354ce8407a2c553f2c)), closes [#471](https://github.com/unicornops/zmail/issues/471)

## [0.37.7](https://github.com/unicornops/zmail/compare/v0.37.6...v0.37.7) (2026-11-27)


### Bug Fixes

* **security:** wipe account secrets and Proton session tokens after use ([#541](https://github.com/unicornops/zmail/issues/541)) ([1ee0982](https://github.com/unicornops/zmail/commit/1ee09823eb076aac623841e7fb4664099f18b12a)), closes [#474](https://github.com/unicornops/zmail/issues/474)

## [0.37.6](https://github.com/unicornops/zmail/compare/v0.37.5...v0.37.6) (2026-11-27)


### Bug Fixes

* **proton:** bound server-driven loops and response sizes ([#539](https://github.com/unicornops/zmail/issues/539)) ([8d5a4b2](https://github.com/unicornops/zmail/commit/8d5a4b2afce4052417ee996c7f115dfd09095950)), closes [#462](https://github.com/unicornops/zmail/issues/462)

## [0.37.5](https://github.com/unicornops/zmail/compare/v0.37.4...v0.37.5) (2026-11-27)


### Bug Fixes

* **auth:** answer a redirect waiting at the OAuth listener's deadline ([#537](https://github.com/unicornops/zmail/issues/537)) ([1340450](https://github.com/unicornops/zmail/commit/13404504ea60c13d01366112f11e712fa2cb7c92)), closes [#459](https://github.com/unicornops/zmail/issues/459)

## [0.37.4](https://github.com/unicornops/zmail/compare/v0.37.3...v0.37.4) (2026-11-27)


### Bug Fixes

* **store:** wait for SQLCipher's set-up before keying a connection, refuse unusable keys ([#535](https://github.com/unicornops/zmail/issues/535)) ([13d3a50](https://github.com/unicornops/zmail/commit/13d3a50bc7f62ec783e7cd2a4aee6279bafb4a5e))

## [0.37.3](https://github.com/unicornops/zmail/compare/v0.37.2...v0.37.3) (2026-11-27)


### Bug Fixes

* **mailto:** open mailto: links in Zmail's composer on every platform ([#533](https://github.com/unicornops/zmail/issues/533)) ([651c499](https://github.com/unicornops/zmail/commit/651c499e7181f0dd762a275ff68c2361d3477867))

## [0.37.2](https://github.com/unicornops/zmail/compare/v0.37.1...v0.37.2) (2026-11-27)


### Bug Fixes

* **outbox:** fail a send refused for its envelope at once ([#531](https://github.com/unicornops/zmail/issues/531)) ([9b71ac7](https://github.com/unicornops/zmail/commit/9b71ac7156108bde86d62e97f7e7293a7b5333ac)), closes [#460](https://github.com/unicornops/zmail/issues/460)

## [0.37.1](https://github.com/unicornops/zmail/compare/v0.37.0...v0.37.1) (2026-11-27)


### Bug Fixes

* **jmap:** compare the Email state before returning the mirror unchanged ([#529](https://github.com/unicornops/zmail/issues/529)) ([9da0d1a](https://github.com/unicornops/zmail/commit/9da0d1a50c7ce296b2adb76de260c72dbf6ad47e)), closes [#513](https://github.com/unicornops/zmail/issues/513)

## [0.37.0](https://github.com/unicornops/zmail/compare/v0.36.1...v0.37.0) (2026-11-26)


### Features

* **search:** match in: against a nested mailbox's own name as well as its path ([#527](https://github.com/unicornops/zmail/issues/527)) ([c96fba2](https://github.com/unicornops/zmail/commit/c96fba2604d99aee18ace9edd25179a73e2d7a6d))

## [0.36.1](https://github.com/unicornops/zmail/compare/v0.36.0...v0.36.1) (2026-11-25)


### Bug Fixes

* **deps:** Bump rusqlite from 0.42.0 to 0.43.0 ([#523](https://github.com/unicornops/zmail/issues/523)) ([bac8c0c](https://github.com/unicornops/zmail/commit/bac8c0cc055188a4ae7bfbcb9d57ff9f207284ad))
* **deps:** Bump tokio-tungstenite from 0.29.0 to 0.30.0 ([#522](https://github.com/unicornops/zmail/issues/522)) ([b640de8](https://github.com/unicornops/zmail/commit/b640de8103deb01502a73abee0264982bc1805d1))
* **deps:** Bump flate2 ([#521](https://github.com/unicornops/zmail/issues/521)) ([c38a44f](https://github.com/unicornops/zmail/commit/c38a44f2b92fe9a3a6d6f76d3004c8097c9e36ad))
* **jmap:** store mailboxes by path so same-named folders stay apart ([#524](https://github.com/unicornops/zmail/issues/524)) ([e9df053](https://github.com/unicornops/zmail/commit/e9df05370d2ad7017b9e2bba4590316e3bfe3f61))

## [0.36.0](https://github.com/unicornops/zmail/compare/v0.35.0...v0.36.0) (2026-11-24)


### Features

* **jmap:** push and sign-in through jmap-wire, and remove jmap-client (#132) ([#516](https://github.com/unicornops/zmail/issues/516)) ([469a84b](https://github.com/unicornops/zmail/commit/469a84b085ab388b5e086f9047ad8de234e80291))

## [0.35.0](https://github.com/unicornops/zmail/compare/v0.34.7...v0.35.0) (2026-11-23)


### Features

* **jmap:** write, import and download mail through jmap-wire (#132) ([#515](https://github.com/unicornops/zmail/issues/515)) ([bbf584f](https://github.com/unicornops/zmail/commit/bbf584f8b88df57cae46e96a9ee0babb24a13bbd))
* **jmap:** read mailboxes and mail through jmap-wire (#132) ([#511](https://github.com/unicornops/zmail/issues/511)) ([7cf3984](https://github.com/unicornops/zmail/commit/7cf3984f842079bce6989f4ae845812a807dffa3))
* **jmap:** start Zmail's own JMAP client library and move identities, submission and deletion onto it (#132) ([#509](https://github.com/unicornops/zmail/issues/509)) ([08f3523](https://github.com/unicornops/zmail/commit/08f3523aaffadeb97e6a551e9712988941593e8c))

## [0.34.7](https://github.com/unicornops/zmail/compare/v0.34.6...v0.34.7) (2026-11-23)


### Bug Fixes

* **deps:** Bump the cargo-minor-and-patch group across 1 directory with 6 updates ([#497](https://github.com/unicornops/zmail/issues/497)) ([5bafa99](https://github.com/unicornops/zmail/commit/5bafa99138f4679ba80b07a7d1079c6570907837))

## [0.34.6](https://github.com/unicornops/zmail/compare/v0.34.5...v0.34.6) (2026-11-23)


### Bug Fixes

* **deps:** update async-executor to 1.14.1, replacing the yanked 1.14.0 ([#506](https://github.com/unicornops/zmail/issues/506)) ([5d90efa](https://github.com/unicornops/zmail/commit/5d90efa37e5d5c804cfd83fe980e5157513d9281))

## [0.34.5](https://github.com/unicornops/zmail/compare/v0.34.4...v0.34.5) (2026-11-22)


### Bug Fixes

* **docs-site:** use each release's own screenshots on the documentation site ([#500](https://github.com/unicornops/zmail/issues/500)) ([36cdf05](https://github.com/unicornops/zmail/commit/36cdf05bb028a6df7504a7c931a731f252a0d968))

## [0.34.4](https://github.com/unicornops/zmail/compare/v0.34.3...v0.34.4) (2026-11-22)


### Bug Fixes

* **deps:** replace chrono with jiff (RUSTSEC-2026-0543) ([#493](https://github.com/unicornops/zmail/issues/493)) ([643642b](https://github.com/unicornops/zmail/commit/643642ba848c0ae70a132fa2a738e1a8ca45fdf4))
* **deps:** bump url to 2.5.9 (RUSTSEC-2026-0592) ([#492](https://github.com/unicornops/zmail/issues/492)) ([76b97b6](https://github.com/unicornops/zmail/commit/76b97b64bdb679167e18ae4c248548dc951d6d32))

## [0.34.3](https://github.com/unicornops/zmail/compare/v0.34.2...v0.34.3) (2026-11-17)


### Bug Fixes

* **release:** count perf commits when deciding and describing a release ([#487](https://github.com/unicornops/zmail/issues/487)) ([ebd186f](https://github.com/unicornops/zmail/commit/ebd186fc43be80e13435d698b61682854b2d1f51))

### Performance Improvements

* **store:** stop reading the whole mirror for every backfill stretch (#478) ([#486](https://github.com/unicornops/zmail/issues/486)) ([de9aee9](https://github.com/unicornops/zmail/commit/de9aee91ff170724be1f36a9fc13d11861f6cf3c))

## [0.34.2](https://github.com/unicornops/zmail/compare/v0.34.1...v0.34.2) (2026-11-16)


### Bug Fixes

* **release:** build the Linux binary on Ubuntu 24.04 so it runs on glibc 2.39 ([#484](https://github.com/unicornops/zmail/issues/484)) ([3dd6ca5](https://github.com/unicornops/zmail/commit/3dd6ca504db8e398b9eb7ec05da65899646b32bb))
* **security:** scope keychain entries to their store (#475) ([#479](https://github.com/unicornops/zmail/issues/479)) ([c490df0](https://github.com/unicornops/zmail/commit/c490df0a0efe3f576f7921fcf4b6f18e053bedb0))

## [0.34.1](https://github.com/unicornops/zmail/compare/v0.34.0...v0.34.1) (2026-11-13)


### Bug Fixes

* **deps:** update ammonia to 4.2.5 (RUSTSEC-2026-0533) ([#477](https://github.com/unicornops/zmail/issues/477)) ([01c3aab](https://github.com/unicornops/zmail/commit/01c3aab70d6dc87fe75ef1acb4a955512e2fe709))
* **deps:** Bump signal-hook from 0.3.18 to 0.4.6 ([#453](https://github.com/unicornops/zmail/issues/453)) ([16201bc](https://github.com/unicornops/zmail/commit/16201bc15d0f08f9aa9f244ae5e6cffee7503529))

## [0.34.0](https://github.com/unicornops/zmail/compare/v0.33.1...v0.34.0) (2026-11-12)


### Features

* **ui:** settings for HTML as text, notifications and indexing; lift imported danger colour to AA ([#447](https://github.com/unicornops/zmail/issues/447)) ([3e88a64](https://github.com/unicornops/zmail/commit/3e88a64d56ce8dc07f4b5a603c30751fd87b76bb))
* **ui:** test the sign-in before the GUI saves an account ([#438](https://github.com/unicornops/zmail/issues/438)) ([bc2f472](https://github.com/unicornops/zmail/commit/bc2f472f155b1c4fe67d1197077d9e8227036ba9))
* **store:** mark saved attachments as downloaded from the internet ([#434](https://github.com/unicornops/zmail/issues/434)) ([520bc54](https://github.com/unicornops/zmail/commit/520bc54f4434f39e6a532039f2898d4131c135a6))
* **cli:** list mailboxes, move by name or role, test accounts before storing them ([#433](https://github.com/unicornops/zmail/issues/433)) ([5f7cded](https://github.com/unicornops/zmail/commit/5f7cded99f2ac06d89050bb6af6bf28b2b9f8fb1))

### Bug Fixes

* **ui:** let Tab reach the buttons inside a pane, with F6 and Ctrl+Tab for panes ([#450](https://github.com/unicornops/zmail/issues/450)) ([2ee9826](https://github.com/unicornops/zmail/commit/2ee982654e53dd06bfa5a2c1a44eb96a48a3fb36))
* **ui:** say when a message download or a server search fails ([#449](https://github.com/unicornops/zmail/issues/449)) ([39a976a](https://github.com/unicornops/zmail/commit/39a976aba772b459a4ca5573a9348544a55d7cee))
* ask before deleting for good, and keep mail commands off the Outbox ([#442](https://github.com/unicornops/zmail/issues/442)) ([3816608](https://github.com/unicornops/zmail/commit/38166085d06fdb528b3a758aeab4562f1eeb14c7))
* **ui:** keep deep conversations open, drop sent mail from Drafts, add Discard Draft ([#439](https://github.com/unicornops/zmail/issues/439)) ([414a24e](https://github.com/unicornops/zmail/commit/414a24ec47971b695db8c07dd8453fa3d4d4fd75))
* **ui:** copy attachments in the background and say how large they are ([#448](https://github.com/unicornops/zmail/issues/448)) ([32989c7](https://github.com/unicornops/zmail/commit/32989c728e63aa8cbda4d2bf8076bda6dedf4cf6))
* **ui:** check a draft before Send queues it, and say where a closed draft went ([#446](https://github.com/unicornops/zmail/issues/446)) ([84b166d](https://github.com/unicornops/zmail/commit/84b166df7a85d0c22d7e7245e5fd2fc63d593aac))
* **ui:** say how remote content is allowed, and list the senders always allowed ([#445](https://github.com/unicornops/zmail/issues/445)) ([8e6adfa](https://github.com/unicornops/zmail/commit/8e6adfadabb8ebc7600e1e0740b4ed75398399d6))
* **ui:** make account recovery do what it says ([#441](https://github.com/unicornops/zmail/issues/441)) ([9dc4bf7](https://github.com/unicornops/zmail/commit/9dc4bf7355c5ab0a889ba999d3f99add3dbc2bd0))
* **autodiscover:** hold back SRV targets outside the mail domain ([#440](https://github.com/unicornops/zmail/issues/440)) ([5e706ea](https://github.com/unicornops/zmail/commit/5e706eafdc5b390cc485800ffdaf2921863a84f5))
* **proton:** stop sends on unverifiable contact cards, sign removed sessions out ([#428](https://github.com/unicornops/zmail/issues/428)) ([5e8a454](https://github.com/unicornops/zmail/commit/5e8a454b22d9cb66c2efb353b8e8f800b7f5cfd1))
* **deps:** update rusqlite to 0.42 for SQLCipher 4.20.0 (RUSTSEC-2026-0502) ([#455](https://github.com/unicornops/zmail/issues/455)) ([4e53182](https://github.com/unicornops/zmail/commit/4e53182760d065d58fee58506ce3030a5534583e))
* **proton:** refuse unprotected keys, bound decrypted data ([#425](https://github.com/unicornops/zmail/issues/425)) ([b6ec734](https://github.com/unicornops/zmail/commit/b6ec734530b80a97fe37aa9638fca00d8dffe983))
* **store:** keep the data directory and its files to their owner ([#430](https://github.com/unicornops/zmail/issues/430)) ([080b037](https://github.com/unicornops/zmail/commit/080b037339bd6e61d1fa4ebbfaf2a0e7bcb2af5a))
* **smtp:** refuse envelope addresses that could break out of MAIL FROM or RCPT TO ([#427](https://github.com/unicornops/zmail/issues/427)) ([579b424](https://github.com/unicornops/zmail/commit/579b42495e32b220a085d5f3a1c1e2e9cd4abb3b))
* **auth:** harden the OAuth sign-in listener and token requests ([#437](https://github.com/unicornops/zmail/issues/437)) ([492d402](https://github.com/unicornops/zmail/commit/492d402ff8aea74aa54425c617c291829c332ed5))
* **security:** tighten remote images and filter notification text ([#432](https://github.com/unicornops/zmail/issues/432)) ([b1e169e](https://github.com/unicornops/zmail/commit/b1e169e8f68b136fb893ef4d38c9d39d22f53d38))
* **release:** stop the release PR script dying on a closed pipe ([#451](https://github.com/unicornops/zmail/issues/451)) ([801ce1e](https://github.com/unicornops/zmail/commit/801ce1ed762db28851f1bfe91a0ed2f48665f875))
* **store:** refuse a plaintext database where an encrypted store was ([#426](https://github.com/unicornops/zmail/issues/426)) ([eafa814](https://github.com/unicornops/zmail/commit/eafa81467396b6a76117789a34ab870123efd270))
* **jmap:** sign in at the stored session URL, not one with /.well-known/jmap appended ([#424](https://github.com/unicornops/zmail/issues/424)) ([e9fa7dc](https://github.com/unicornops/zmail/commit/e9fa7dc94c140e358c4b6a6dfaddb5ec0673ea5c))
* **imap,smtp:** fail stalled connections instead of hanging ([#435](https://github.com/unicornops/zmail/issues/435)) ([ae454ec](https://github.com/unicornops/zmail/commit/ae454ec00109cdc3f11e09c929393c98a6440c50))
* **tui:** readable status messages, old-year dates and clearer ways out ([#436](https://github.com/unicornops/zmail/issues/436)) ([928fe2a](https://github.com/unicornops/zmail/commit/928fe2ab567ce30c55a3173abe43aa0b9f9b24f4))
* **security:** read senders and link text as the reader shows them ([#429](https://github.com/unicornops/zmail/issues/429)) ([956be13](https://github.com/unicornops/zmail/commit/956be1358c297d9f71f7693011f4a85d3320f018))
* **cli:** parse arguments strictly, filter mail output, disable core dumps ([#431](https://github.com/unicornops/zmail/issues/431)) ([73215d9](https://github.com/unicornops/zmail/commit/73215d9446025f1f515a747043850b1ecf0e4901))
* **deps:** update rustix to 1.1.6 ([#444](https://github.com/unicornops/zmail/issues/444)) ([6e4bdb1](https://github.com/unicornops/zmail/commit/6e4bdb1c10ed47a3955bf5373c0f9a25be297a9b))

## [0.33.1](https://github.com/unicornops/zmail/compare/v0.33.0...v0.33.1) (2026-11-09)


### Bug Fixes

* **proton:** apply label, address and user events in place instead of resyncing ([#419](https://github.com/unicornops/zmail/issues/419)) ([cad61eb](https://github.com/unicornops/zmail/commit/cad61eba559d4ea165fb8640d5465ffcbb5a3619))

## [0.33.0](https://github.com/unicornops/zmail/compare/v0.32.9...v0.33.0) (2026-11-07)


### Features

* **tui:** show the account's sync details in Setup → Accounts ([#416](https://github.com/unicornops/zmail/issues/416)) ([0b6c2f4](https://github.com/unicornops/zmail/commit/0b6c2f43f8962c5f53dfdf405d3c1fb02611c01a))

## [0.32.9](https://github.com/unicornops/zmail/compare/v0.32.8...v0.32.9) (2026-11-05)


### Bug Fixes

* **deps:** Bump libloading from 0.8.9 to 0.9.0 ([#400](https://github.com/unicornops/zmail/issues/400)) ([a74e14d](https://github.com/unicornops/zmail/commit/a74e14df94fde420b7cc6a65b0219e6acad633f6))
* **deps:** Bump mail-send from 0.6.2 to 0.7.0 ([#398](https://github.com/unicornops/zmail/issues/398)) ([d6ee60e](https://github.com/unicornops/zmail/commit/d6ee60e3251e7e60ae4a2f5c20c6e3c6e6c0db4f))
* **deps:** Bump base64 from 0.22.1 to 0.23.1 ([#399](https://github.com/unicornops/zmail/issues/399)) ([65386e6](https://github.com/unicornops/zmail/commit/65386e6d1ed6a707356cb807264ac602b7c6a138))
* **deps:** Bump async-imap from 0.11.2 to 0.12.0 ([#401](https://github.com/unicornops/zmail/issues/401)) ([3238f52](https://github.com/unicornops/zmail/commit/3238f52e95195e61f7f6aa98ae660131760adbb3))

## [0.32.8](https://github.com/unicornops/zmail/compare/v0.32.7...v0.32.8) (2026-11-05)


### Bug Fixes

* **ui:** keep a selected row's status readable on the accent fill ([#413](https://github.com/unicornops/zmail/issues/413)) ([e97f622](https://github.com/unicornops/zmail/commit/e97f6222ac768bc3c387949a99cc357943487371))

## [0.32.7](https://github.com/unicornops/zmail/compare/v0.32.6...v0.32.7) (2026-11-05)


### Bug Fixes

* **jmap:** destroy the Sent copy of a refused submission ([#409](https://github.com/unicornops/zmail/issues/409)) ([b6a3892](https://github.com/unicornops/zmail/commit/b6a38925fe25d94a24e0b480966aacd191cf93bb))
* **proton:** look a send up before retrying one that may have gone out ([#410](https://github.com/unicornops/zmail/issues/410)) ([b83c032](https://github.com/unicornops/zmail/commit/b83c0328baa0aa357bf1a701424319f201acc921))

## [0.32.6](https://github.com/unicornops/zmail/compare/v0.32.5...v0.32.6) (2026-11-05)


### Bug Fixes

* **outbox:** settle sends a stopped process left in Sending ([#404](https://github.com/unicornops/zmail/issues/404)) ([e52e1e8](https://github.com/unicornops/zmail/commit/e52e1e8083cbcf0fc092ea3da39d9e64cfd9d73c))

## [0.32.5](https://github.com/unicornops/zmail/compare/v0.32.4...v0.32.5) (2026-11-04)


### Bug Fixes

* **outbox:** make process_outbox_and_wait wait for sends other passes started ([#395](https://github.com/unicornops/zmail/issues/395)) ([33befa0](https://github.com/unicornops/zmail/commit/33befa07f16e6f5e66bae3366ba99dd69a6ec15d))

## [0.32.4](https://github.com/unicornops/zmail/compare/v0.32.3...v0.32.4) (2026-11-04)


### Bug Fixes

* **deps:** Bump mail-parser from 0.11.9 to 1.0.0 ([#370](https://github.com/unicornops/zmail/issues/370)) ([c5e3780](https://github.com/unicornops/zmail/commit/c5e3780254be25fa0722568aeab5ae4b9c529a2f))

## [0.32.3](https://github.com/unicornops/zmail/compare/v0.32.2...v0.32.3) (2026-11-04)


### Bug Fixes

* **jmap:** batch Email/get within the server's limits ([#391](https://github.com/unicornops/zmail/issues/391)) ([73ad36b](https://github.com/unicornops/zmail/commit/73ad36b0693d21548632659a1c110790c6d23a20))

## [0.32.2](https://github.com/unicornops/zmail/compare/v0.32.1...v0.32.2) (2026-11-04)


### Bug Fixes

* **deps:** bump sha2 to 0.11, hmac to 0.13, hkdf to 0.13 and rand to 0.10 ([#326](https://github.com/unicornops/zmail/issues/326)) ([390e7c3](https://github.com/unicornops/zmail/commit/390e7c3f9adf0a66f47fd628fe86cc31988e4f53))
* **deps:** Bump unicode-width ([#369](https://github.com/unicornops/zmail/issues/369)) ([604d17c](https://github.com/unicornops/zmail/commit/604d17cc5618fa4b09cceb58eca1b1909b6b2356))

## [0.32.1](https://github.com/unicornops/zmail/compare/v0.32.0...v0.32.1) (2026-11-03)


### Bug Fixes

* **jmap:** name a thread after its reply when both arrive in one second; wait on James in the JMAP harness ([#384](https://github.com/unicornops/zmail/issues/384)) ([8343f26](https://github.com/unicornops/zmail/commit/8343f260cf5ac86780c87c7acf49dbfce121f51f))
* **store:** stop starting processes from keeping dropped store locks ([#386](https://github.com/unicornops/zmail/issues/386)) ([428e25c](https://github.com/unicornops/zmail/commit/428e25c1b78d7318dd9f46b776e65147f4cb453b))

## [0.32.0](https://github.com/unicornops/zmail/compare/v0.31.1...v0.32.0) (2026-11-03)


### Features

* **tui:** rebind keys with a user keymap file ([#381](https://github.com/unicornops/zmail/issues/381)) ([da2166a](https://github.com/unicornops/zmail/commit/da2166a39c5e1dce9e72012fe5d388677fb87bcd))
* **tui:** add the command palette on `:` ([#380](https://github.com/unicornops/zmail/issues/380)) ([b66f217](https://github.com/unicornops/zmail/commit/b66f21745c884dd1d9182c2ee492703fbfb3b382))
* **tui:** show sender-safety warnings in Message Text ([#379](https://github.com/unicornops/zmail/issues/379)) ([b7bffb6](https://github.com/unicornops/zmail/commit/b7bffb6af98ce1f94ac91aeb60df9717dcd3c7d2))
* **tui:** save attachments from Message Text ([#378](https://github.com/unicornops/zmail/issues/378)) ([1cdd91e](https://github.com/unicornops/zmail/commit/1cdd91eff94653511b377098ecd4ad977eadc8fe))

## [0.31.1](https://github.com/unicornops/zmail/compare/v0.31.0...v0.31.1) (2026-11-02)


### Bug Fixes

* **cli:** respect the sync lock in commands that sync or send ([#377](https://github.com/unicornops/zmail/issues/377)) ([c4f1be4](https://github.com/unicornops/zmail/commit/c4f1be44d107eebd5655f4b2f18469a3d32f0eb5))

## [0.31.0](https://github.com/unicornops/zmail/compare/v0.30.0...v0.31.0) (2026-11-02)


### Features

* **compose:** send the identity's Reply-To ([#373](https://github.com/unicornops/zmail/issues/373)) ([811daa2](https://github.com/unicornops/zmail/commit/811daa2f003cf4b3abd7d8f399388b2da37e6c76))

## [0.30.0](https://github.com/unicornops/zmail/compare/v0.29.0...v0.30.0) (2026-11-02)


### Features

* **tui:** edit, add, remove and choose the primary identity ([#368](https://github.com/unicornops/zmail/issues/368)) ([12f7225](https://github.com/unicornops/zmail/commit/12f722566ef3e30db94a93f350ae7290246a5ac4))
* **ui:** edit, add, remove and choose the primary identity in Settings ([#367](https://github.com/unicornops/zmail/issues/367)) ([4220c65](https://github.com/unicornops/zmail/commit/4220c654dd1ad0129c03e343688dbd1569e7a728))

## [0.29.0](https://github.com/unicornops/zmail/compare/v0.28.0...v0.29.0) (2026-11-01)


### Features

* **ui:** offer to update the server or use the server's identity ([#364](https://github.com/unicornops/zmail/issues/364)) ([64421e2](https://github.com/unicornops/zmail/commit/64421e27a242195efbd2921377a7d6a46667eb51))
* **jmap:** import server identities and keep local edits ([#363](https://github.com/unicornops/zmail/issues/363)) ([ce98f02](https://github.com/unicornops/zmail/commit/ce98f02b296496313266f54ccda40e6b979b4614))

### Bug Fixes

* **compose:** reply to your own message goes to its recipients ([#362](https://github.com/unicornops/zmail/issues/362)) ([f0b6605](https://github.com/unicornops/zmail/commit/f0b6605ce29dc9383a0be6e4e45b3db3c0d820d4))

## [0.28.0](https://github.com/unicornops/zmail/compare/v0.27.1...v0.28.0) (2026-11-01)


### Features

* **compose:** send replies with In-Reply-To and References ([#358](https://github.com/unicornops/zmail/issues/358)) ([c30d057](https://github.com/unicornops/zmail/commit/c30d057aa43f9134c83d3f4d6b2d34eaf4b254c5))
* **store:** keep each message's Message-ID, In-Reply-To, References, Cc and Delivered-To ([#357](https://github.com/unicornops/zmail/issues/357)) ([9823e1d](https://github.com/unicornops/zmail/commit/9823e1de6d87239922fb7ac919ca736c6a8e7e91))

### Bug Fixes

* **smtp:** never put Bcc recipients in the sent message ([#361](https://github.com/unicornops/zmail/issues/361)) ([e17b03c](https://github.com/unicornops/zmail/commit/e17b03c753013b7847509e257be0aa1058a0b047))
* **compose:** forward attachments, follow Reply-To and reply from the addressed identity ([#359](https://github.com/unicornops/zmail/issues/359)) ([ee35d9f](https://github.com/unicornops/zmail/commit/ee35d9f05af5bd0facdc1285db907a1eb9a7aee4))

## [0.27.1](https://github.com/unicornops/zmail/compare/v0.27.0...v0.27.1) (2026-11-01)


### Bug Fixes

* **tui:** wipe typed passwords with zeroize ([#355](https://github.com/unicornops/zmail/issues/355)) ([670d2f9](https://github.com/unicornops/zmail/commit/670d2f9bd2c2c9eaca585862d4447cdc96799feb))

## [0.27.0](https://github.com/unicornops/zmail/compare/v0.26.0...v0.27.0) (2026-11-01)


### Features

* **tui:** set accounts up in the terminal ([#353](https://github.com/unicornops/zmail/issues/353)) ([af1b55c](https://github.com/unicornops/zmail/commit/af1b55c78582788be9a643b35b196792d50af8ba))

## [0.26.0](https://github.com/unicornops/zmail/compare/v0.25.0...v0.26.0) (2026-10-31)


### Features

* **tui:** hand the message text to an external editor, opt-in ([#349](https://github.com/unicornops/zmail/issues/349)) ([d437364](https://github.com/unicornops/zmail/commit/d437364935f612ae332ac192c926ce829a9a2e57))
* **tui:** write mail in the terminal ([#348](https://github.com/unicornops/zmail/issues/348)) ([3c067ad](https://github.com/unicornops/zmail/commit/3c067adc59d9bbb5d745965c630c1a334d267e68))

## [0.25.0](https://github.com/unicornops/zmail/compare/v0.24.1...v0.25.0) (2026-10-31)


### Features

* **tui:** triage mail in the terminal with undo ([#343](https://github.com/unicornops/zmail/issues/343)) ([13df804](https://github.com/unicornops/zmail/commit/13df804304a033ce6c4fc20680162591cd93a072))

## [0.24.1](https://github.com/unicornops/zmail/compare/v0.24.0...v0.24.1) (2026-10-31)


### Bug Fixes

* **render-web:** fall back to text when WebView2 leaves a page unfinished ([#341](https://github.com/unicornops/zmail/issues/341)) ([9d1445c](https://github.com/unicornops/zmail/commit/9d1445cdc71ba91bc7f90f7c113a04036e27c10f))

## [0.24.0](https://github.com/unicornops/zmail/compare/v0.23.4...v0.24.0) (2026-10-31)


### Features

* **tui:** read mail in the terminal with zmail-app tui ([#339](https://github.com/unicornops/zmail/issues/339)) ([58c96c6](https://github.com/unicornops/zmail/commit/58c96c6dd160055302e924f6ad83e5edb4688166))
* **sync:** one syncing process per store, through a sync lock ([#338](https://github.com/unicornops/zmail/issues/338)) ([fe73b00](https://github.com/unicornops/zmail/commit/fe73b00576de8871f1a48481aa509d9a05dabb81))
* **security:** filter mail text for terminals ([#337](https://github.com/unicornops/zmail/issues/337)) ([f54365e](https://github.com/unicornops/zmail/commit/f54365e3babaf1ba43db5786f0ba2fd62be748c2))

## [0.23.4](https://github.com/unicornops/zmail/compare/v0.23.3...v0.23.4) (2026-10-29)


### Bug Fixes

* **store:** encrypting, rotating and starting over on Windows ([#334](https://github.com/unicornops/zmail/issues/334)) ([a811736](https://github.com/unicornops/zmail/commit/a81173680f0b8ad11d75fce1e919a60728fec634))

## [0.23.3](https://github.com/unicornops/zmail/compare/v0.23.2...v0.23.3) (2026-10-29)


### Bug Fixes

* **deps:** rusqlite 0.41 with SQLCipher 4.19 ([#331](https://github.com/unicornops/zmail/issues/331)) ([03eb807](https://github.com/unicornops/zmail/commit/03eb8070c4d002f3e347846b8754f9153ec5ca5c))

## [0.23.2](https://github.com/unicornops/zmail/compare/v0.23.1...v0.23.2) (2026-10-29)


### Bug Fixes

* **packaging:** give the macOS bundle an asset-catalog icon so notifications show it ([#328](https://github.com/unicornops/zmail/issues/328)) ([9c4addb](https://github.com/unicornops/zmail/commit/9c4addb509f51853f31926bc2f07b7d0fa771f6c))
* **deps:** Bump windows-registry from 0.6.1 to 0.100.0 ([#324](https://github.com/unicornops/zmail/issues/324)) ([8d05ddf](https://github.com/unicornops/zmail/commit/8d05ddf7bbe3cc0761369116ce0bd478394abd6a))
* **deps:** Bump the cargo-minor-and-patch group across 1 directory with 2 updates ([#323](https://github.com/unicornops/zmail/issues/323)) ([b5d75c9](https://github.com/unicornops/zmail/commit/b5d75c97771e4d17d691e584eb26cf9c5dd5b6a8))

## [0.23.1](https://github.com/unicornops/zmail/compare/v0.23.0...v0.23.1) (2026-10-28)


### Bug Fixes

* **deps:** move off yanked crypto-bigint and drop the webpki-roots 0.26 advisory ([#318](https://github.com/unicornops/zmail/issues/318)) ([3fd30fc](https://github.com/unicornops/zmail/commit/3fd30fc328edb8683aabe58762fad32a533667bc))

## [0.23.0](https://github.com/unicornops/zmail/compare/v0.22.0...v0.23.0) (2026-10-28)


### Features

* **packaging:** AppArmor profile so HTML mail renders on Ubuntu 24.04 ([#313](https://github.com/unicornops/zmail/issues/313)) ([5f098a9](https://github.com/unicornops/zmail/commit/5f098a948076c5268bbee695dba40dd9f59c0eb2))
* **render-web:** show HTML mail as pictures with a link map on Wayland ([#311](https://github.com/unicornops/zmail/issues/311)) ([d2840ea](https://github.com/unicornops/zmail/commit/d2840ea4ac2a3ce8b2c670b54fb3c2a1bcc2f13a))
* **render-web:** show HTML mail in a live WebKitGTK view on X11 ([#310](https://github.com/unicornops/zmail/issues/310)) ([9902727](https://github.com/unicornops/zmail/commit/99027270ee5d2324daa8944fe5e63312874148b1))
* **render-web:** load WebKitGTK at runtime behind sandbox checks (Linux) ([#309](https://github.com/unicornops/zmail/issues/309)) ([ea49d7e](https://github.com/unicornops/zmail/commit/ea49d7e0dae14b79bab9aeb0a46926112b5e59ac))

## [0.22.0](https://github.com/unicornops/zmail/compare/v0.21.1...v0.22.0) (2026-10-26)


### Features

* **render-web:** WebView2 backend for HTML mail on Windows ([#307](https://github.com/unicornops/zmail/issues/307)) ([7c753b8](https://github.com/unicornops/zmail/commit/7c753b83eb589ea5a2bb5e1d64e5148f8a0c22f1))

## [0.21.1](https://github.com/unicornops/zmail/compare/v0.21.0...v0.21.1) (2026-10-26)


### Bug Fixes

* **proton:** verify OpenPGP key bindings and refuse unconfirmed key changes ([#303](https://github.com/unicornops/zmail/issues/303)) ([aaa78f5](https://github.com/unicornops/zmail/commit/aaa78f5b2de55d9eaefc50379cdb67a1d08ba1f1))

## [0.21.0](https://github.com/unicornops/zmail/compare/v0.20.0...v0.21.0) (2026-10-24)


### Features

* **reader:** render HTML mail in a hardened WKWebView on macOS ([#295](https://github.com/unicornops/zmail/issues/295)) ([7e71905](https://github.com/unicornops/zmail/commit/7e719051735288813c254c46a345dad87f04b069))
* **reader:** load remote content per message or always for a sender (ADR 0006) ([#301](https://github.com/unicornops/zmail/issues/301)) ([c06a24b](https://github.com/unicornops/zmail/commit/c06a24bbb4421aebab0765e1fc04f027d64df3cf))
* **store:** keep the raw HTML part and inline parts by Content-ID (ADR 0006) ([#300](https://github.com/unicornops/zmail/issues/300)) ([10c2d06](https://github.com/unicornops/zmail/commit/10c2d0606782ad38896bb002dd2b62e58f229044))
* **security:** HTML mail sanitiser and the zmail-render boundary (ADR 0006) ([#298](https://github.com/unicornops/zmail/issues/298)) ([c5fbc2d](https://github.com/unicornops/zmail/commit/c5fbc2d86016216b08c152643e136de2aad31128))

### Bug Fixes

* **deps:** move rpgp to the RustCrypto 0.14 stack via a fork (RUSTSEC-2026-0387) ([#299](https://github.com/unicornops/zmail/issues/299)) ([d046d71](https://github.com/unicornops/zmail/commit/d046d718158dc8880a0eb7b76687422d64058317))

## [0.20.0](https://github.com/unicornops/zmail/compare/v0.19.0...v0.20.0) (2026-10-24)


### Features

* **notify:** open the conversation when a new-mail notification is clicked ([#289](https://github.com/unicornops/zmail/issues/289)) ([0b7301b](https://github.com/unicornops/zmail/commit/0b7301b7ea2b49b51af37532e43a75e34b54e100))

## [0.19.0](https://github.com/unicornops/zmail/compare/v0.18.0...v0.19.0) (2026-10-23)


### Features

* **proton:** apply events to just the messages they change ([#285](https://github.com/unicornops/zmail/issues/285)) ([b40e184](https://github.com/unicornops/zmail/commit/b40e184fb5ea8d1987c9d1232d00fee306f98a3a))

## [0.18.0](https://github.com/unicornops/zmail/compare/v0.17.0...v0.18.0) (2026-10-23)


### Features

* **proton:** show the newest mail first and fetch older mail in the background ([#284](https://github.com/unicornops/zmail/issues/284)) ([4848a86](https://github.com/unicornops/zmail/commit/4848a86d4cb7c0009e6c9d4d594df4f281b57af3))

## [0.17.0](https://github.com/unicornops/zmail/compare/v0.16.4...v0.17.0) (2026-10-23)


### Features

* **proton:** show how far the first message listing has got ([#282](https://github.com/unicornops/zmail/issues/282)) ([74e71d1](https://github.com/unicornops/zmail/commit/74e71d1504720d0322e418671e5b19d39138e3da))

## [0.16.4](https://github.com/unicornops/zmail/compare/v0.16.3...v0.16.4) (2026-10-22)


### Bug Fixes

* **proton:** retry message listings dropped mid-request, and say why a request failed ([#280](https://github.com/unicornops/zmail/issues/280)) ([6517229](https://github.com/unicornops/zmail/commit/6517229be48e21b48c6ede83fe9785a0f04806fe))

## [0.16.3](https://github.com/unicornops/zmail/compare/v0.16.2...v0.16.3) (2026-10-22)


### Bug Fixes

* **proton:** decode null fields as their defaults, as go-proton-api does ([#278](https://github.com/unicornops/zmail/issues/278)) ([7c356ad](https://github.com/unicornops/zmail/commit/7c356ad602838a4b551aeade46e4322cb866e8e7))

## [0.16.2](https://github.com/unicornops/zmail/compare/v0.16.1...v0.16.2) (2026-10-22)


### Bug Fixes

* **proton:** sign in with Bridge's app version, keeping a User-Agent naming Zmail ([#276](https://github.com/unicornops/zmail/issues/276)) ([c282c8f](https://github.com/unicornops/zmail/commit/c282c8fb15dad4b4d291e38ac1f9f713c36a9118))

## [0.16.1](https://github.com/unicornops/zmail/compare/v0.16.0...v0.16.1) (2026-10-22)


### Bug Fixes

* **proton:** send an app version Proton accepts, with a User-Agent naming Zmail ([#274](https://github.com/unicornops/zmail/issues/274)) ([5493207](https://github.com/unicornops/zmail/commit/54932075afb66c3c302d3dda4b356525850e8959))

## [0.16.0](https://github.com/unicornops/zmail/compare/v0.15.0...v0.16.0) (2026-10-21)


### Features

* **proton:** offer Proton Mail in release builds, marked experimental ([#273](https://github.com/unicornops/zmail/issues/273)) ([5ce3905](https://github.com/unicornops/zmail/commit/5ce390531f02d0d1a795c067736469533b4f86b5))
* **proton:** add Proton Mail to onboarding behind the proton feature ([#267](https://github.com/unicornops/zmail/issues/267)) ([fc0346f](https://github.com/unicornops/zmail/commit/fc0346f78ec1994d3bfe207a5a46b6679726b73e))
* **store:** rotate the store key, with a lock against concurrent rewrites ([#265](https://github.com/unicornops/zmail/issues/265)) ([245fba7](https://github.com/unicornops/zmail/commit/245fba7d6e66f13b8702be7d18052ca6c73f5abc))
* **ui:** unlock the encrypted store before the workspace opens ([#263](https://github.com/unicornops/zmail/issues/263)) ([fd1c63f](https://github.com/unicornops/zmail/commit/fd1c63fea47d64087753526155f08285e253764f))
* **store:** encrypt attachment files and short-lived opened copies ([#261](https://github.com/unicornops/zmail/issues/261)) ([37b1b7a](https://github.com/unicornops/zmail/commit/37b1b7abf239589fd7883f81e6727164acb64468))
* **proton:** send to outside recipients by contact settings ([#264](https://github.com/unicornops/zmail/issues/264)) ([4539317](https://github.com/unicornops/zmail/commit/4539317d062459b2160a9c22bc92018eac14f269))
* **proton:** send mail through Proton from the outbox ([#262](https://github.com/unicornops/zmail/issues/262)) ([ef183b7](https://github.com/unicornops/zmail/commit/ef183b78a3efcf5025ae3b34f8061f0beba27bc1))
* **proton:** write local mailbox changes back to Proton with Bridge's rules ([#259](https://github.com/unicornops/zmail/issues/259)) ([c61ed90](https://github.com/unicornops/zmail/commit/c61ed9020bae842962b23178aebf0c0b9ff23769))
* **onboarding:** guide Gmail users to their own Google OAuth client ([#272](https://github.com/unicornops/zmail/issues/272)) ([d2a5de5](https://github.com/unicornops/zmail/commit/d2a5de5e8c1bd8f90ae8a0cb9be4a4c39d3f3e7a))
* **proton:** follow the Proton event stream for incremental sync ([#258](https://github.com/unicornops/zmail/issues/258)) ([dee55c9](https://github.com/unicornops/zmail/commit/dee55c98ac518f0064cd1fe53f19ab2ec3e68987))
* **store:** encrypt the local store with SQLCipher, migrating plaintext stores ([#260](https://github.com/unicornops/zmail/issues/260)) ([52b02bd](https://github.com/unicornops/zmail/commit/52b02bd65adb58b01dcce13dd685bd97b4d61e09))
* **proton:** hydrate Proton messages by decrypting and rebuilding RFC 822 ([#257](https://github.com/unicornops/zmail/issues/257)) ([98f0bb4](https://github.com/unicornops/zmail/commit/98f0bb41c4250cbd8ef908be1410556de533c4f7))
* **proton:** read sync of labels as mailboxes and message metadata ([#253](https://github.com/unicornops/zmail/issues/253)) ([db8735a](https://github.com/unicornops/zmail/commit/db8735a8162647c0370a6f0449aa071cf42054d8))
* **security:** store encryption key management (ADR 0005) ([#256](https://github.com/unicornops/zmail/issues/256)) ([ed4c51d](https://github.com/unicornops/zmail/commit/ed4c51daa3c6e86636057b0f55a71b91fc4f00fa))
* **proton:** add the zmail-proton adapter behind zmail-sync's proton feature ([#252](https://github.com/unicornops/zmail/issues/252)) ([336d81b](https://github.com/unicornops/zmail/commit/336d81b472e3f3ca143d54fbc2ef0766ed38c84d))

### Bug Fixes

* **auth:** keep the client secret out of the browser, ask Microsoft 365 for SMTP.Send ([#271](https://github.com/unicornops/zmail/issues/271)) ([c5e0698](https://github.com/unicornops/zmail/commit/c5e06988eba868d8d1f5c1ae31ac1f7a9c594bca))

## [0.15.0](https://github.com/unicornops/zmail/compare/v0.14.0...v0.15.0) (2026-10-21)


### Features

* **proton:** key salts, user and address key unlocking, two-password mode ([#246](https://github.com/unicornops/zmail/issues/246)) ([17ac086](https://github.com/unicornops/zmail/commit/17ac08629d95bb5123f4b1ba06a812fed03367f8))
* **ui:** 24px minimum pointer targets, checked by walking each view ([#231](https://github.com/unicornops/zmail/issues/231)) ([aa8ace5](https://github.com/unicornops/zmail/commit/aa8ace51b3000264f755b3b9987284f56e7f9384))
* **ui:** read reduced motion on Windows and through AppKit on macOS ([#248](https://github.com/unicornops/zmail/issues/248)) ([d7671f0](https://github.com/unicornops/zmail/commit/d7671f0075c1de74bd636a15925e56f5401550b6))
* **ui:** text size setting that scales every window's rem size ([#228](https://github.com/unicornops/zmail/issues/228)) ([ee06d4b](https://github.com/unicornops/zmail/commit/ee06d4b961019692143a178bb24d53f6979b1c72))
* **proton:** SRP login, TOTP 2FA, logout and human verification ([#245](https://github.com/unicornops/zmail/issues/245)) ([7cf5d45](https://github.com/unicornops/zmail/commit/7cf5d45b7eb36ba6688ac12a9ace24005ae7ce35))
* **ui:** follow Windows contrast themes and macOS Increase Contrast ([#232](https://github.com/unicornops/zmail/issues/232)) ([c52f9c9](https://github.com/unicornops/zmail/commit/c52f9c9836f0ff587f85f9eb20dbc54b46bea570))
* **proton:** add the zmail-proton-api client core ([#244](https://github.com/unicornops/zmail/issues/244)) ([42d827f](https://github.com/unicornops/zmail/commit/42d827f87b2d75e4c1930329c0871a2732b0df52))
* **ui:** announce toasts, sync problems, search counts and errors ([#230](https://github.com/unicornops/zmail/issues/230)) ([3e16131](https://github.com/unicornops/zmail/commit/3e161319d19fff6e71bdeef4c67b561f202a61c2))
* **ui:** give every component and view a screen-reader role and name ([#229](https://github.com/unicornops/zmail/issues/229)) ([4a1e874](https://github.com/unicornops/zmail/commit/4a1e8743dd524e1d5ebe4cf8785bf77f26f3009d))
* **ui:** reduced motion from the system setting, with a Settings override ([#227](https://github.com/unicornops/zmail/issues/227)) ([fd76bf6](https://github.com/unicornops/zmail/commit/fd76bf66175b4b03bd63577c1eb1ce76a8808268))

## [0.14.0](https://github.com/unicornops/zmail/compare/v0.13.0...v0.14.0) (2026-10-20)


### Features

* **ui:** Settings → Keyboard with the keymap choice and a searchable shortcut list ([#222](https://github.com/unicornops/zmail/issues/222)) ([6a8eeb4](https://github.com/unicornops/zmail/commit/6a8eeb4d99cfc9c3edc24e67ded1ce305b135c2a))
* **ui:** Settings → Privacy with a sender-warning level ([#218](https://github.com/unicornops/zmail/issues/218)) ([1992f3b](https://github.com/unicornops/zmail/commit/1992f3b510c075f814e580b1a0867b2683e9f6c0))
* **ui:** Settings → Accounts with colour, cache budget, re-auth and remove ([#217](https://github.com/unicornops/zmail/issues/217)) ([f81c1e7](https://github.com/unicornops/zmail/commit/f81c1e79012da3be91f8087d775a25b833a5913d))
* **autodiscover:** look up SRV and MX records with hickory-resolver ([#221](https://github.com/unicornops/zmail/issues/221)) ([a480c0e](https://github.com/unicornops/zmail/commit/a480c0e387b6691cde20368de11da05e2c280576))
* **ui:** Settings window with Appearance, Sending and About & Diagnostics ([#211](https://github.com/unicornops/zmail/issues/211)) ([e3798c5](https://github.com/unicornops/zmail/commit/e3798c5193587b106de592e37e4098ee6a53a53e))
* **ui:** keyboard shortcut cheat sheet ([#215](https://github.com/unicornops/zmail/issues/215)) ([68a3166](https://github.com/unicornops/zmail/commit/68a316633b1963dfa7cd85c40cd767dcdd967b33))
* **keymap:** optional Gmail keymap ([#212](https://github.com/unicornops/zmail/issues/212)) ([a80ac70](https://github.com/unicornops/zmail/commit/a80ac70757db9cb50d4eaec099d84a84cffd9359))
* **ui:** command palette on Secondary+K ([#210](https://github.com/unicornops/zmail/issues/210)) ([74fa8d7](https://github.com/unicornops/zmail/commit/74fa8d7ecf4dd442f119698b6593717fc25544e3))
* **search:** filter chips, highlighted matches and paged results ([#213](https://github.com/unicornops/zmail/issues/213)) ([02504c7](https://github.com/unicornops/zmail/commit/02504c7f9d4f6bc1165a51dd1e8fc8ed922f907b))
* **onboarding:** first-run onboarding and the Add Account window ([#216](https://github.com/unicornops/zmail/issues/216)) ([10ed407](https://github.com/unicornops/zmail/commit/10ed40783ace019954030ef7d86e224553e56f95))
* **search:** live search as you type, with a clear button and keyboard flow ([#209](https://github.com/unicornops/zmail/issues/209)) ([bcf2dfd](https://github.com/unicornops/zmail/commit/bcf2dfd4e3840f0701c7913c316b8596b3e840a6))
* **store:** per-account colour override ([#207](https://github.com/unicornops/zmail/issues/207)) ([09113a2](https://github.com/unicornops/zmail/commit/09113a2cf641c856df52fb725f4333b49c154e46))
* **keymap:** bind the saved keymap and switch it at runtime ([#206](https://github.com/unicornops/zmail/issues/206)) ([7c2cd91](https://github.com/unicornops/zmail/commit/7c2cd913bc5986a7a051b7e495dff91f8c3fbe7f))
* **search:** queue unknown-hit syncs behind a running sync with request_sync ([#214](https://github.com/unicornops/zmail/issues/214)) ([a5863f8](https://github.com/unicornops/zmail/commit/a5863f8bea272c38dc57362d1e35599fa6604300))
* **autodiscover:** add the zmail-autodiscover crate ([#208](https://github.com/unicornops/zmail/issues/208)) ([d19c261](https://github.com/unicornops/zmail/commit/d19c2615b59f3a39ecb665ea9149858ed9950c5a))

## [0.13.0](https://github.com/unicornops/zmail/compare/v0.12.0...v0.13.0) (2026-10-19)


### Features

* **compose:** say when mail queued in the last session has been sent ([#204](https://github.com/unicornops/zmail/issues/204)) ([5d1300a](https://github.com/unicornops/zmail/commit/5d1300a854df9b3b6552745da455fa7f357c275e))
* **compose:** inline reply below the conversation, with a pop-out into its own window ([#202](https://github.com/unicornops/zmail/issues/202)) ([2946501](https://github.com/unicornops/zmail/commit/2946501e30fff1d302e86b6d35c4036c6c726a1a))
* **compose:** undo send, holding the outbox job for undo_send_delay ([#200](https://github.com/unicornops/zmail/issues/200)) ([dc6732d](https://github.com/unicornops/zmail/commit/dc6732d6270c4b413c7e08809e22feaabdcc8647))
* **ui:** attachment cards with Open, Save As and Save All ([#194](https://github.com/unicornops/zmail/issues/194)) ([16ee19f](https://github.com/unicornops/zmail/commit/16ee19fd957604ca339ea07c922a3c0232b4f504))
* **ui:** tiered sender-safety banners and a remote-content notice in the reader ([#191](https://github.com/unicornops/zmail/issues/191)) ([4514e72](https://github.com/unicornops/zmail/commit/4514e7273356db3c9f5285dc6c05f056854d2a23))
* **compose:** new mail in its own window, file-picker and drag-and-drop attachments ([#199](https://github.com/unicornops/zmail/issues/199)) ([534ac3c](https://github.com/unicornops/zmail/commit/534ac3c4ea29b5e795e7c916fd9090d3ee60bde8))
* **compose:** recipient chips with autocomplete, Cc/Bcc toggles and a From menu ([#195](https://github.com/unicornops/zmail/issues/195)) ([fee3021](https://github.com/unicornops/zmail/commit/fee30216e9a5fc9e6a41ed4731f7f4f701df78b4))
* **store:** frecency-ranked address history for recipient autocomplete ([#192](https://github.com/unicornops/zmail/issues/192)) ([ebf13de](https://github.com/unicornops/zmail/commit/ebf13deaae2b6a5180b062868d84627f344369d7))
* **ui:** readable, selectable message bodies with checked links ([#197](https://github.com/unicornops/zmail/issues/197)) ([1c905d2](https://github.com/unicornops/zmail/commit/1c905d2c9bf1ede130eb157c046c082172cd7d99))
* **ui:** message headers with sender menu, recipients, Reply and More ([#193](https://github.com/unicornops/zmail/issues/193)) ([52b1c0e](https://github.com/unicornops/zmail/commit/52b1c0e7c1f9a4e9c6e32b6a8eb435ca974a89ce))
* **ui:** render the conversation as a list with collapsed read messages ([#190](https://github.com/unicornops/zmail/issues/190)) ([75e8e7f](https://github.com/unicornops/zmail/commit/75e8e7f4c0d68cb3295c1ea7434a2faac30ca5b1))

### Bug Fixes

* **reader:** warn before opening web pages and SVGs, and prune opened copies at startup ([#203](https://github.com/unicornops/zmail/issues/203)) ([3d6f35e](https://github.com/unicornops/zmail/commit/3d6f35e1920f9410081b3441e412cfa643cef4f9))
* **compose:** autosave a second after typing pauses, never on every keystroke ([#189](https://github.com/unicornops/zmail/issues/189)) ([3f8b1cd](https://github.com/unicornops/zmail/commit/3f8b1cdcc27dc1ba4f08d8f45728058332cb25f5))

## [0.12.0](https://github.com/unicornops/zmail/compare/v0.11.0...v0.12.0) (2026-10-19)


### Features

* **search:** scope searches to the folder, the account or every account ([#184](https://github.com/unicornops/zmail/issues/184)) ([a2543b4](https://github.com/unicornops/zmail/commit/a2543b407733014adefdc45affc2d830c4c8b624))
* **ui:** account colours on list rows and density in the sidebar ([#182](https://github.com/unicornops/zmail/issues/182)) ([df9729e](https://github.com/unicornops/zmail/commit/df9729eff1f543694ac7e2e0ee07df429b82d3da))
* **ui:** skeleton rows, empty states and plain-word outbox rows ([#180](https://github.com/unicornops/zmail/issues/180)) ([4bc5a58](https://github.com/unicornops/zmail/commit/4bc5a5896ee7a064d5fb7f2cb3fee411119e98a7))
* **ui:** list header with filters and hover quick actions ([#177](https://github.com/unicornops/zmail/issues/177)) ([a7a0ce7](https://github.com/unicornops/zmail/commit/a7a0ce736fc1d561f0958d273eeefbd914a22fb4))
* **ui:** drag conversations from the list onto sidebar folders ([#183](https://github.com/unicornops/zmail/issues/183)) ([605814a](https://github.com/unicornops/zmail/commit/605814a30ffcef520afc89b1c78b7b656ff309b1))
* **ui:** right-click menu on message list rows ([#178](https://github.com/unicornops/zmail/issues/178)) ([224361a](https://github.com/unicornops/zmail/commit/224361a2fb4464b3d8cf11fcb436bc53aa0f97d6))
* **ui:** multi-select in the message list, with a bulk action bar and a Move to picker ([#176](https://github.com/unicornops/zmail/issues/176)) ([feeadc4](https://github.com/unicornops/zmail/commit/feeadc48f6668567f6d80cae0b81a91a56947baf))
* **ui:** sidebar with unified inbox, favourites and folder trees ([#179](https://github.com/unicornops/zmail/issues/179)) ([2e7a16d](https://github.com/unicornops/zmail/commit/2e7a16dbf8353cf088ba9e374ce0e42a4c5afbb8))
* **ui:** comfortable and compact message rows ([#175](https://github.com/unicornops/zmail/issues/175)) ([2d53336](https://github.com/unicornops/zmail/commit/2d533367ce3de3dff5d259baa9e63c96c3d21858))
* **store:** unified inbox and flagged thread lists across accounts ([#174](https://github.com/unicornops/zmail/issues/174)) ([b83e915](https://github.com/unicornops/zmail/commit/b83e91520b3aa440b711ae14d392897d8c48a003))
* **ui:** undo toast for mail changes, with exact inverses that fold into the write-back queue ([#173](https://github.com/unicornops/zmail/issues/173)) ([46fa375](https://github.com/unicornops/zmail/commit/46fa375503f623229877c02a296ccf19e49a0bd7))
* **store:** mailbox roles and hierarchy in the mailbox model ([#172](https://github.com/unicornops/zmail/issues/172)) ([dde26f3](https://github.com/unicornops/zmail/commit/dde26f3f3825156f163aef0ec6e5636e444df5f3))

## [0.11.0](https://github.com/unicornops/zmail/compare/v0.10.0...v0.11.0) (2026-10-18)


### Features

* **sync:** reconnect watchers at once after sleep or a network change ([#161](https://github.com/unicornops/zmail/issues/161)) ([110faa4](https://github.com/unicornops/zmail/commit/110faa48115ace05081d988e87a4b56abc83164d))
* **sync:** live IMAP updates for every folder with NOTIFY or an IDLE pool ([#158](https://github.com/unicornops/zmail/issues/158)) ([95479e3](https://github.com/unicornops/zmail/commit/95479e3bbc02bd52e082576058c5e6c1c13f07a8))
* **search:** fall back to server search for mail not indexed yet ([#159](https://github.com/unicornops/zmail/issues/159)) ([68ea246](https://github.com/unicornops/zmail/commit/68ea24675f1dab98ec7d0e9a86f5adacac386760))
* **imap:** resync mailboxes with QRESYNC and VANISHED ([#157](https://github.com/unicornops/zmail/issues/157)) ([b267db2](https://github.com/unicornops/zmail/commit/b267db2fcb6406aa38ad3905fac06c7733ee6c1e))
* **ui:** add resizable panes and a responsive layout ([#155](https://github.com/unicornops/zmail/issues/155)) ([f6b100b](https://github.com/unicornops/zmail/commit/f6b100b87426b933c73524ed1b49189e82a34ab2))
* **jmap:** hold a push connection and sync changes through Email/changes ([#153](https://github.com/unicornops/zmail/issues/153)) ([ab314e2](https://github.com/unicornops/zmail/commit/ab314e21294a76bafac449b36b9fa643b7763ab7))
* **ui:** redesign the toolbar and move message actions into the reader ([#151](https://github.com/unicornops/zmail/issues/151)) ([277fa29](https://github.com/unicornops/zmail/commit/277fa29703019812a2f99fa03c37a972b8dae7ac))
* **search:** index message bodies in the background ([#156](https://github.com/unicornops/zmail/issues/156)) ([59bb725](https://github.com/unicornops/zmail/commit/59bb725ca8967ab98472639f0e9f19648e05fd0c))
* **search:** query operators compiled to parameterised SQL and FTS5 ([#152](https://github.com/unicornops/zmail/issues/152)) ([08c3da3](https://github.com/unicornops/zmail/commit/08c3da3e2408b445413a4091c691c2375e66e34e))
* **ui:** platform title bar with the toolbar inside and a Linux CSD frame ([#160](https://github.com/unicornops/zmail/issues/160)) ([660557d](https://github.com/unicornops/zmail/commit/660557d43952bb6b18db1f5068b538af6843269e))
* **ui:** menu model, native macOS menus, app-menu button and bundled Inter ([#154](https://github.com/unicornops/zmail/issues/154)) ([d160894](https://github.com/unicornops/zmail/commit/d1608945dddd0cf3220314399c5c54b75143de86))
* **ui:** real text input with IME, selection, undo and safe Unicode editing ([#144](https://github.com/unicornops/zmail/issues/144)) ([68682d5](https://github.com/unicornops/zmail/commit/68682d5e3b79697e25682131c66f05289b18da96))
* **ui:** add the core component set ([#145](https://github.com/unicornops/zmail/issues/145)) ([27dfd13](https://github.com/unicornops/zmail/commit/27dfd137348388e755bdc394d2e4c10b4d607a4a))
* **ui:** tokens 2.0, platform style, contrast checks and UI preferences ([#143](https://github.com/unicornops/zmail/issues/143)) ([ca2a4b7](https://github.com/unicornops/zmail/commit/ca2a4b78b788cdc9e22b6362ef62418797870824))

### Bug Fixes

* **store:** begin write transactions immediately so writes wait out a sync ([#165](https://github.com/unicornops/zmail/issues/165)) ([69e414f](https://github.com/unicornops/zmail/commit/69e414f8b858ef39d0d173776d88a21c25555e70))
* **security:** block remote URLs only inside tags, keep them in visible text ([#166](https://github.com/unicornops/zmail/issues/166)) ([13b6733](https://github.com/unicornops/zmail/commit/13b6733614d3b489e243f5cc76762e044c361fef))
* **store:** give each ephemeral store its own directory ([#149](https://github.com/unicornops/zmail/issues/149)) ([3a9005d](https://github.com/unicornops/zmail/commit/3a9005dbddb95601c5ffa661b8efa21a13e6c095))
* **jmap:** render HTML-only bodies through the sanitizer and detect remote content ([#141](https://github.com/unicornops/zmail/issues/141)) ([281c4ec](https://github.com/unicornops/zmail/commit/281c4ec5a6340bf4e91d3fbdde47c034b6dd15ef))

## [0.10.0](https://github.com/unicornops/zmail/compare/v0.9.0...v0.10.0) (2026-10-16)


### Features

* move GPUI to the Zed v1.24.2 stable release ([#125](https://github.com/unicornops/zmail/issues/125)) ([a943d26](https://github.com/unicornops/zmail/commit/a943d26c167a6c353aed0ae714b7adc2f0622cd2))
* **ui:** read real Zed theme colours and follow the system appearance ([#129](https://github.com/unicornops/zmail/issues/129)) ([a1ce599](https://github.com/unicornops/zmail/commit/a1ce599527ba32822d1c13d13a91c437076c2152))
* **ui:** relative dates, sender names and structured participants ([#127](https://github.com/unicornops/zmail/issues/127)) ([916508a](https://github.com/unicornops/zmail/commit/916508a56e2a1c751f53908c0b6ba72be61190ea))

### Bug Fixes

* **ui:** fix banners, hover, mark-read and account setup behaviour ([#128](https://github.com/unicornops/zmail/issues/128)) ([5108dc4](https://github.com/unicornops/zmail/commit/5108dc4228ebe5c4da978e117f9eda8afe795662))
* **ui:** stop rows, panes and forms from overflowing ([#126](https://github.com/unicornops/zmail/issues/126)) ([bd26cfc](https://github.com/unicornops/zmail/commit/bd26cfc8cfe942a684339377930428ed7a3e229c))
* **ui:** remove debug text from the shell and fix plurals ([#124](https://github.com/unicornops/zmail/issues/124)) ([02ce9fa](https://github.com/unicornops/zmail/commit/02ce9faeb52c513f659444bbe962746050d8063d))
* **imap:** render HTML-only bodies through the sanitizer and detect remote content ([#123](https://github.com/unicornops/zmail/issues/123)) ([0e56fc3](https://github.com/unicornops/zmail/commit/0e56fc35d1a2889fb917077089a738772ed3ace1))

## [0.9.0](https://github.com/unicornops/zmail/compare/v0.8.1...v0.9.0) (2026-10-15)


### Features

* warn about lookalike sender domains and Reply-To mismatches ([#108](https://github.com/unicornops/zmail/issues/108)) ([6967868](https://github.com/unicornops/zmail/commit/69678681624b04fb09cf62bb93d1ba7964d7bfef))
* keep a crash log for GUI launches ([#105](https://github.com/unicornops/zmail/issues/105)) ([f5f38d1](https://github.com/unicornops/zmail/commit/f5f38d1b0512c8dd9b3bb545b91bbf82b3534fc2))

### Bug Fixes

* **release:** configure git identity before complete-mode commits ([#110](https://github.com/unicornops/zmail/issues/110)) ([1228b66](https://github.com/unicornops/zmail/commit/1228b6626193d223eecb83a5f3b9c2df90d9b57d))
* **deps:** bump the mail and TLS stacks past the 2026 advisories ([#104](https://github.com/unicornops/zmail/issues/104)) ([636555a](https://github.com/unicornops/zmail/commit/636555a368b98804859a88f1447a7185ce9fb994))

## [0.8.1](https://github.com/unicornops/zmail/compare/v0.8.0...v0.8.1) (2026-10-14)


### Bug Fixes

* **release:** cover workspace commits outside zmail-app in release PRs ([#102](https://github.com/unicornops/zmail/issues/102)) ([9a3c043](https://github.com/unicornops/zmail/commit/9a3c043f761ccab6f9db59e63912af38826aa7ed))

## [0.8.0](https://github.com/unicornops/zmail/compare/v0.7.1...v0.8.0) (2026-10-12)


### Features

* **release:** app icon and Shuffleboard-style DMG with versioned filename ([#100](https://github.com/unicornops/zmail/issues/100)) ([50c1739](https://github.com/unicornops/zmail/commit/50c1739a9ec086d561ed081965da3a37c82735fc))

## [0.7.1](https://github.com/unicornops/zmail/compare/v0.7.0...v0.7.1) (2026-10-11)


### Bug Fixes

* run IMAP body hydration on the background Tokio runtime ([#98](https://github.com/unicornops/zmail/issues/98)) ([afc4493](https://github.com/unicornops/zmail/commit/afc4493c358bd2bb98f08848f74781134199bd48))

## [0.7.0](https://github.com/unicornops/zmail/compare/v0.6.0...v0.7.0) (2026-10-10)


### Features

* cache eviction with configurable per-account disk budgets ([#96](https://github.com/unicornops/zmail/issues/96)) ([ce2464d](https://github.com/unicornops/zmail/commit/ce2464de62ded724a265e649fc486ea145148b67))
* signed, notarized macOS DMG for releases ([#94](https://github.com/unicornops/zmail/issues/94)) ([766b4f0](https://github.com/unicornops/zmail/commit/766b4f0a2fb4c9cf422e507b62a5bd4654351b18))

### Bug Fixes

* **ci:** retry harness image pulls and support Docker Hub credentials ([#95](https://github.com/unicornops/zmail/issues/95)) ([0850318](https://github.com/unicornops/zmail/commit/0850318feaa945d72aeb1b0a2c3802ea1329e839))

## [0.6.0](https://github.com/unicornops/zmail/compare/v0.5.0...v0.6.0) (2026-10-09)


### Features

* **jmap:** authenticate with OAuth2 bearer tokens ([#86](https://github.com/unicornops/zmail/issues/86)) ([2720f52](https://github.com/unicornops/zmail/commit/2720f52b60256dca16d7f358c31a432152ce5c74))

## [0.5.0](https://github.com/unicornops/zmail/compare/v0.4.0...v0.5.0) (2026-10-09)


### Features

* JMAP attachment blobs in the reader, and a required release changelog audit ([#85](https://github.com/unicornops/zmail/issues/85)) ([8bdf250](https://github.com/unicornops/zmail/commit/8bdf250f3ea1a5fb7753a9cbf31522adb659808d))
* OAuth2 token lifecycle, settings-dialog setup, and searchable hydrated bodies ([#83](https://github.com/unicornops/zmail/issues/83)) ([fa265c4](https://github.com/unicornops/zmail/commit/fa265c42af7643cd6cda0362c7f947c58ea4ccfd))

### Bug Fixes

* **release:** match cargo-wix's hyphenated MSI output name ([#82](https://github.com/unicornops/zmail/issues/82)) ([60c77bf](https://github.com/unicornops/zmail/commit/60c77bf74e7c7ad8e6aaba689344f921dde973f6))

## [0.4.0](https://github.com/unicornops/zmail/compare/v0.3.0...v0.4.0) (2026-10-08)


### Features

* **auth:** run the OAuth2 browser flow with PKCE and provider presets ([#73](https://github.com/unicornops/zmail/issues/73)) ([fb46145c84cacf7adb41c0ff167124522337863c](https://github.com/unicornops/zmail/commit/fb46145c84cacf7adb41c0ff167124522337863c))
* hydrate message bodies lazily on open ([#66](https://github.com/unicornops/zmail/issues/66)) ([1fb3b4a55d83a9881ad49fb74cc753c49bf44b05](https://github.com/unicornops/zmail/commit/1fb3b4a55d83a9881ad49fb74cc753c49bf44b05)), closes [#46](https://github.com/unicornops/zmail/issues/46)
* persist and save received attachments ([#64](https://github.com/unicornops/zmail/issues/64)) ([33fac5b5530ef034f50e38a6abe27a2a411872d8](https://github.com/unicornops/zmail/commit/33fac5b5530ef034f50e38a6abe27a2a411872d8)), closes [#43](https://github.com/unicornops/zmail/issues/43)
* raise OS notifications for new mail ([#65](https://github.com/unicornops/zmail/issues/65)) ([5680334d43424a9be45a18992af3d9b6c753637a](https://github.com/unicornops/zmail/commit/5680334d43424a9be45a18992af3d9b6c753637a)), closes [#44](https://github.com/unicornops/zmail/issues/44)
* **release:** build a Windows MSI installer and scaffold opt-in signing ([#74](https://github.com/unicornops/zmail/issues/74)) ([a16b00ac62da5ae252e22c694e16f1deb08799ba](https://github.com/unicornops/zmail/commit/a16b00ac62da5ae252e22c694e16f1deb08799ba))
* sync flags through CONDSTORE CHANGEDSINCE ([#72](https://github.com/unicornops/zmail/issues/72)) ([7cf67d863adc93080476cb1bf3563b84275a47d2](https://github.com/unicornops/zmail/commit/7cf67d863adc93080476cb1bf3563b84275a47d2)), closes [#45](https://github.com/unicornops/zmail/issues/45)

### Bug Fixes

* **deps:** bump rand to the RUSTSEC-2026-0097/0186 patched releases ([#75](https://github.com/unicornops/zmail/issues/75)) ([f0b407411633eb530c1b4bd72c1a238ad1409df5](https://github.com/unicornops/zmail/commit/f0b407411633eb530c1b4bd72c1a238ad1409df5))
* **release:** pin zmail-notify to a concrete version for release-please ([#76](https://github.com/unicornops/zmail/issues/76)) ([e94d0293e7f8ab4c697d9fd38160f18b6ecdc22a](https://github.com/unicornops/zmail/commit/e94d0293e7f8ab4c697d9fd38160f18b6ecdc22a))
* **release:** repair the Linux deb asset path and screenshot GPU stack ([#70](https://github.com/unicornops/zmail/issues/70)) ([4bac30f0086adf4ef5f806eff9b7492844bb0d0a](https://github.com/unicornops/zmail/commit/4bac30f0086adf4ef5f806eff9b7492844bb0d0a))
* **release:** repair the WiX binary path and rewind the 0.4.0 cut ([#77](https://github.com/unicornops/zmail/issues/77)) ([ec793f6d01bfa07ec82c5dcccdcdb9b6606781fc](https://github.com/unicornops/zmail/commit/ec793f6d01bfa07ec82c5dcccdcdb9b6606781fc))
* **release:** use legal WiX identifiers and split the shortcut group ([#79](https://github.com/unicornops/zmail/issues/79)) ([749489b43f1962ae4a1fb64fe8f8cfd8091a3f13](https://github.com/unicornops/zmail/commit/749489b43f1962ae4a1fb64fe8f8cfd8091a3f13))
## [0.3.0](https://github.com/unicornops/zmail/compare/v0.2.0...v0.3.0) (2026-10-07)


### Features

* add a store benchmark harness ([#59](https://github.com/unicornops/zmail/issues/59)) ([017d3ba8f9332dc20187fc9025a3d45df59001b5](https://github.com/unicornops/zmail/commit/017d3ba8f9332dc20187fc9025a3d45df59001b5)), closes [#51](https://github.com/unicornops/zmail/issues/51)
* **auth:** support IMAP XOAUTH2 bearer-token authentication ([#63](https://github.com/unicornops/zmail/issues/63)) ([5bb0f8615fe84593eac416290582dd3e846efa27](https://github.com/unicornops/zmail/commit/5bb0f8615fe84593eac416290582dd3e846efa27))
* dead-letter write-back operations after five failures ([#56](https://github.com/unicornops/zmail/issues/56)) ([e0912cc4bbb879b73d6166cb4a413d63028818e0](https://github.com/unicornops/zmail/commit/e0912cc4bbb879b73d6166cb4a413d63028818e0)), closes [#48](https://github.com/unicornops/zmail/issues/48)
* define the deletion policy with an explicit empty-trash command ([#58](https://github.com/unicornops/zmail/issues/58)) ([5189d0fc0f6d8c9abf394255cee6928fe594fffb](https://github.com/unicornops/zmail/commit/5189d0fc0f6d8c9abf394255cee6928fe594fffb)), closes [#49](https://github.com/unicornops/zmail/issues/49)
* group IMAP messages into conversations ([#54](https://github.com/unicornops/zmail/issues/54)) ([75d969ce1f8ab3a0f4d4b11b66bebccc72961317](https://github.com/unicornops/zmail/commit/75d969ce1f8ab3a0f4d4b11b66bebccc72961317)), closes [#41](https://github.com/unicornops/zmail/issues/41)
* handle mailto URLs on launch ([#55](https://github.com/unicornops/zmail/issues/55)) ([3438ef2063f8daf697ccdbfd87e0b2b922f9e7eb](https://github.com/unicornops/zmail/commit/3438ef2063f8daf697ccdbfd87e0b2b922f9e7eb)), closes [#42](https://github.com/unicornops/zmail/issues/42)
* push new mail for JMAP accounts through the event source ([#62](https://github.com/unicornops/zmail/issues/62)) ([84fac604c74cc3f43acb46ff71c3f44e572dd9dc](https://github.com/unicornops/zmail/commit/84fac604c74cc3f43acb46ff71c3f44e572dd9dc)), closes [#47](https://github.com/unicornops/zmail/issues/47)
* skip unchanged threads during snapshot merges ([#61](https://github.com/unicornops/zmail/issues/61)) ([9d2511aa001351164a9715a88207af513fb1e6df](https://github.com/unicornops/zmail/commit/9d2511aa001351164a9715a88207af513fb1e6df)), closes [#60](https://github.com/unicornops/zmail/issues/60)
* watch accounts added after launch ([#52](https://github.com/unicornops/zmail/issues/52)) ([eb072ffdf63672f09d8bfe4ab45eb96331def7ce](https://github.com/unicornops/zmail/commit/eb072ffdf63672f09d8bfe4ab45eb96331def7ce)), closes [#38](https://github.com/unicornops/zmail/issues/38)

### Bug Fixes

* build the Linux package with cargo-deb's release defaults ([#37](https://github.com/unicornops/zmail/issues/37)) ([afb7b65f03b31d3b85fcb315778ac4c60c3e0042](https://github.com/unicornops/zmail/commit/afb7b65f03b31d3b85fcb315778ac4c60c3e0042))
* capture the release screenshot from the release workflow chain ([#53](https://github.com/unicornops/zmail/issues/53)) ([f51d0701195748a3d6f47afe627f3a4dafd181a6](https://github.com/unicornops/zmail/commit/f51d0701195748a3d6f47afe627f3a4dafd181a6)), closes [#39](https://github.com/unicornops/zmail/issues/39)

## [0.2.0](https://github.com/unicornops/zmail/compare/v0.1.0...v0.2.0) (2026-10-07)


### Features

* add release workflow to capture Linux screenshot ([#10](https://github.com/unicornops/zmail/issues/10)) ([eb523ed](https://github.com/unicornops/zmail/commit/eb523edaa6daa019492d0b613caf2f7681910007))
* add store backup and mbox export ([#34](https://github.com/unicornops/zmail/issues/34)) ([27a47fe](https://github.com/unicornops/zmail/commit/27a47fe23f20696714e29e849cb06d614b41b3a3))
* package installable Linux and macOS release artifacts ([#35](https://github.com/unicornops/zmail/issues/35)) ([a94562a](https://github.com/unicornops/zmail/commit/a94562a76b75a104bdf350c9826ec35d8126cf10)), closes [#18](https://github.com/unicornops/zmail/issues/18)
* persist the local store in the platform data directory ([#23](https://github.com/unicornops/zmail/issues/23)) ([5c21281](https://github.com/unicornops/zmail/commit/5c212811d9aa00fdf6cc2abfcdff9ab8811d6af0)), closes [#13](https://github.com/unicornops/zmail/issues/13)
* **ui:** overhaul desktop shell with icons, theming, and modular views ([#11](https://github.com/unicornops/zmail/issues/11)) ([713d8f5](https://github.com/unicornops/zmail/commit/713d8f5fbe2a93531ca5b305217c2d3799c2a506))
* watch for new mail in the background ([#32](https://github.com/unicornops/zmail/issues/32)) ([2408d01](https://github.com/unicornops/zmail/commit/2408d01979b337054ee3adb8de68f6a46d7163bd)), closes [#17](https://github.com/unicornops/zmail/issues/17)
* **zmail-app:** add launch-imap-fixture command for harness ([eb523ed](https://github.com/unicornops/zmail/commit/eb523edaa6daa019492d0b613caf2f7681910007))
* **zmail-ui:** set window title for release screenshot ([eb523ed](https://github.com/unicornops/zmail/commit/eb523edaa6daa019492d0b613caf2f7681910007))

## 0.1.0 (2026-03-26)


### Features

* bootstrap zmail desktop email client ([f5f9a2c](https://github.com/unicornops/zmail/commit/f5f9a2c74b9ca37e187bfa1764009f65e72c8a59))


### Bug Fixes

* set explicit version 0.0.1 for all crates ([#2](https://github.com/unicornops/zmail/issues/2)) ([be6bbc7](https://github.com/unicornops/zmail/commit/be6bbc7a39f61c70f2a216fb78daeaf503cbff82))
