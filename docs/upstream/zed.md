# Zed Upstream Record

Zmail's UI is built on GPUI, Zed's UI framework. GPUI is not consumed from
crates.io: the workspace pins it to a Zed commit through a git dependency.
ADR 0003 says that commit is a **Zed stable release tag**, and a scheduled
workflow proposes a bump whenever Zed ships a newer stable release (issue
#113). **For now Zmail deviates from that**: see below.

## Deviation From ADR 0003: Zed PR #62379

Since October 2026 the `gpui` and `gpui_platform` lines pin GPUI by commit
to the head of [Zed PR #62379](https://github.com/zed-industries/zed/pull/62379)
("native window composition"), an unmerged pull request from a fork. Since
November 30, 2026 the pin is the pull request's last head, after it closed
unmerged (see "Pull request #62379 closed" below). Rob
decided this for ADR 0006: the web renderer for HTML mail needs GPUI to
place a native web view (`WKWebView` on macOS, a WebView2 visual on
Windows) between its base and overlay surfaces, which no Zed release can
do yet. Zmail is alpha software, so the renderer
ships in normal releases built on this pin instead of a preview build.

| | |
| --- | --- |
| Pull request | [zed-industries/zed#62379](https://github.com/zed-industries/zed/pull/62379), closed without being merged on November 21, 2026 |
| Repository | [`huacnlee/zed`](https://github.com/huacnlee/zed), branch `window-composition-tree` |
| Commit | [`91d0a514a558fd0894d936c0b20469d51675e22b`](https://github.com/huacnlee/zed/commit/91d0a514a558fd0894d936c0b20469d51675e22b) (committed 2026-11-18, the pull request's last head, based on Zed `main` of that time) |
| Rust toolchain (the PR's `rust-toolchain.toml`) | `1.98.1`, the same as `v1.24.2` |

What changes while the pin is on the pull request:

- `Cargo.toml`: both lines use `git = "https://github.com/huacnlee/zed"`
  with the same `rev`. `deny.toml` allows the fork.
- `[patch.crates-io]` follows the PR's root manifest at that commit:
  `async-task` at `41fd3359c75e`, `calloop` at `3759371fee14` and
  `khronos-egl` at `42214b36347b` (Zed's fork, which stops a failed EGL
  call that reports `EGL_SUCCESS` from panicking in wgpu's GL backend).
- Only `crates/zmail-render-web` uses the composition API
  (`Window::enable_window_composition`,
  `WindowComposition::create_native_surface`, and on Windows
  `WindowComposition::reparent` and the surfaces' compositor-recreated
  callback), on macOS and Windows, and `create_native_surface` on Linux
  X11 (an X11 child window holding the WebKitGTK view). On Wayland the
  page is drawn by GPUI as images, so no native surface is used.
- The app's diagnostics strip shows the Zed tag as `untagged` (the pin has
  no tag) and the PR commit.
- The weekly `zed-upstream` workflow does not move the pin back to a
  stable tag: `scripts/bump-zed-gpui.sh` sees the PR pin and asks GitHub
  whether #62379 is merged and which commit it merged as. While it is
  unmerged, or merged but in no stable release yet, the script stops with
  a notice. Once a Zed stable release contains the merge commit, it bumps
  to that release as usual, which ends the deviation; then delete this
  section and the `deny.toml` entry for the fork. A pull request closed
  without being merged makes the script stop with a warning instead, since
  no release will ever contain it.
- The weekly `git-pins` workflow ([git-pins.md](./git-pins.md)) reports
  the pull request's state, whether its head is still the pinned commit,
  Zed's latest release and any RustSec advisory for `gpui`, in one issue
  updated in place.

### Pull request #62379 closed

The weekly `git-pins` check found #62379 closed without being merged
(November 21, 2026; the Zed community bot closed it because the author's
self-review notice was still in place), its head at `91d0a514a558`
instead of the then pinned `840e095addda`. Zed has also started a
standalone GPUI repository,
[zed-industries/gpui](https://github.com/zed-industries/gpui), but as of
November 30, 2026 it holds only a README, so there is nothing to pin there
yet (issue #556 has the investigation).

As an interim step (issue #556) the pin moved to that last head,
`91d0a514a558`, on November 30, 2026. It brings in about seven weeks of Zed
`main` (September 26 to November 18) with the composition API unchanged.
The GPUI API changes Zmail had to follow:

- `ScrollWheelEvent` is now `ScrollEvent`, with a `source`
  (`ScrollSource::Pointer` or `Touch`); `PlatformInput::ScrollWheel` is
  `PlatformInput::Scroll`, and `on_scroll_wheel` is `on_scroll`.
- `IntoElement` has a blanket implementation for every `Element`, so the
  hand-written identity implementations went.
- Key handling takes the host operating system: `KeyContext::new_with_defaults`,
  `KeybindingKeystroke::unparse` and `Keystroke::parse_with_os` take a
  `gpui::OperatingSystem` (Zmail passes `Platform::current().gpui_os()`),
  `Modifiers::secondary` and `Modifiers::secondary_key` take the `App`,
  and `KeyBinding::load` takes the `App` instead of the keyboard mapper.
  `KeyBinding::new` and `Keystroke::parse` no longer accept `secondary-`:
  GPUI now panics on it at startup, so the built-in bindings spell it at
  compile time with the `secondary!` macro in `zmail-ui`'s `components`.

Where GPUI goes next is still open: a replacement for #62379 (in Zed or in
the standalone repository once it has code), a fork Zmail maintains, or a
stable tag without native window composition (which the web renderer of
ADR 0006 needs on macOS, Windows and X11). Until then
`scripts/bump-zed-gpui.sh` stops with a warning.

### Windows composition issues at this pin

The Windows web renderer (`crates/zmail-render-web/src/platform/windows_host.rs`)
uses native surfaces on Windows too. A native surface's platform handle is its
DirectComposition visual, an `IUnknown` from the `windows` 0.62 crate that
`zmail-render-web` also uses, so the handle downcasts directly. Two bugs in the
pull request's Windows backend were found on CI (windows-latest) and are worked
around in Zmail. Rob decided (October 26, 2026) not to report them upstream for
now; drop the workarounds once the pin moves to code that fixes them. Both are
still present, unchanged, at `91d0a51` (checked November 30, 2026: the body of
`set_surface_order` is identical to `840e095`'s, and `set_visible` still casts
to `IDCompositionVisual3`), so the workarounds stay.

1. **Nested native surfaces break the second tree rebuild.**
   `DirectComposition::set_surface_order`
   (`crates/gpui_windows/src/directx_renderer.rs:1367` at `91d0a51`) empties the
   root visual (line 1420) and GPUI's own visuals (line 1426), then adds every
   surface to its parent's visual (`container.AddVisual(visual, true, previous)`,
   line 1437). A native parent's visual is never emptied, so a native surface
   reparented under another native surface (`WindowComposition::reparent`) is
   still attached at the next rebuild, and DirectComposition refuses to add a
   visual that already has a parent: `AddVisual` returns E_INVALIDARG
   (0x80070057, "The parameter is incorrect"). The rebuild stops part-way, with
   the root emptied and the surfaces after the failing one (GPUI's overlay
   surface among them) not added back; in `Window::present` the error is only
   logged. Repro: enable composition, create native surfaces A and B,
   `reparent(B, Some(A))`, then create another surface or `set_bounds` any
   surface and present. The canary (`tests/canary.rs`, Windows) checks on every
   run that DirectComposition still refuses the re-add. A fix upstream would
   empty a native parent of the surfaces GPUI added (not of everything: an
   embedder's own visuals, such as WebView2's inside its root visual target,
   live there too), or `RemoveVisual` from the old parent first.
   Workaround: `detach_children` removes the viewport surface's children
   (`IDCompositionVisual::RemoveAllVisuals`) right before anything that makes
   GPUI rebuild: creating or reparenting a surface, and the end of any frame
   in which a surface's bounds changed.
2. **A native surface cannot be hidden.** `DirectCompositionPortal::set_visible`
   (line 1486) and `rebind_portal` (line 1337) cast the surface's visual
   to `IDCompositionVisual3` for `SetOpacity2`, but the device comes from
   `DCompositionCreateDevice` (`get_comp_device`, line 1855), whose visuals do
   not implement it, so the call fails with E_NOINTERFACE (0x80004002, "No such
   interface supported"). Repro: `create_native_surface()`, then
   `platform_surface()?.set_visible(false)`. `remove_surface` and the rebind
   after a lost device hit the same cast. Workaround: each page is hidden
   through WebView2 (`ICoreWebView2Controller::put_IsVisible`); GPUI's
   `set_visible` is still called.

To follow a new head of the pull request by hand: change the `rev` on both
lines, run `cargo update -p gpui -p gpui_platform`, compare the PR's root
`[patch.crates-io]` and `Cargo.lock` entries for `async-task`, `calloop` and
`khronos-egl` with ours, check `deny.toml`'s `allow-git` against the git
sources in `Cargo.lock`, update the table above, and fix any API breakage in the same
pull request.

## Current Pin

<!-- zed-pin:start -->
| | |
| --- | --- |
| Zed pull request | [#62379](https://github.com/zed-industries/zed/pull/62379) (closed unmerged; see the deviation above) |
| Commit | [`91d0a514a558fd0894d936c0b20469d51675e22b`](https://github.com/huacnlee/zed/commit/91d0a514a558fd0894d936c0b20469d51675e22b) |
| Last stable tag before it | [`v1.24.2`](https://github.com/zed-industries/zed/releases/tag/v1.24.2) (`fb69067729cb16a7f6135e2c1600c26a28c59659`, 2026-10-14) |
| Rust toolchain (the PR's `rust-toolchain.toml`) | `1.98.1` |
<!-- zed-pin:end -->

The table between the `zed-pin` markers is rewritten by
`scripts/bump-zed-gpui.sh` when it bumps to a stable release; keep the
markers. `Cargo.lock` is the source of
truth for the exact commit, and the app's diagnostics strip reads the tag and
commit from it at build time (`crates/zmail-app/build.rs`).

Other upstream inputs:

- Theme schema used by Zmail: `https://zed.dev/schema/themes/v0.2.0.json`,
  implemented by the local compatibility layer in `crates/zmail-theme`.

## What The Pin Consists Of

- `Cargo.toml` `[workspace.dependencies]`: `gpui` and `gpui_platform`, both
  `git = "https://github.com/zed-industries/zed"` with the same `tag` (on
  the #62379 pin: the fork's URL with the same `rev`).
  `gpui_platform` is the crate that now picks the OS backend
  (`gpui_platform::application()`); since Zed #49277 the platform code lives
  in `gpui_macos`, `gpui_windows`, `gpui_linux` and `gpui_wgpu`, and an app
  can no longer start from `gpui::Application::new()`.
- `Cargo.toml` `[patch.crates-io]`: Zed's root manifest patches some
  crates.io crates, but `[patch]` only applies to the workspace that
  declares it. Zmail repeats the three that change GPUI's runtime
  behaviour, `async-task` (GPUI's executor), `calloop` (the Linux event
  loop) and `khronos-egl` (EGL error handling under wgpu's GL backend), at
  the revisions Zed uses. The bump script re-syncs them.
- `rust-toolchain.toml` and `rust-version`: the toolchain Zed pins at that
  tag. GPUI follows new stable Rust quickly (v1.24.2 needs at least 1.95
  for `std::hint::cold_path`), so tracking Zed's toolchain keeps the
  build on what upstream tests. CI reads the channel from
  `rust-toolchain.toml`.
- `deny.toml` `allow-git`: exactly the git repositories the pinned graph
  uses (Zed itself, its `font-kit`, `xim-rs` and `oo7` forks, the `wgpu`
  revision `gpui_wgpu` uses, and the three patch sources).

## Why Stable Release Tags

- crates.io stopped tracking GPUI: `gpui 0.2.2` (2025-10-22) is still the
  newest release a year later, and lacks AccessKit screen-reader support,
  system notifications, Mica, `WindowButtonLayout` and the wgpu Linux
  renderer that the UI plan needs.
- Arbitrary `main` commits are not tested as a release; a stable tag is what
  Zed ships to its own users, gets a changelog, and is followed by patch
  releases when something breaks.
- The third-party `gpui-pre` crate (weekly snapshots republished by someone
  outside Zed) was rejected as a supply-chain risk.

## Automatic Bumps

`.github/workflows/zed-upstream.yml` runs every Monday and on demand
(`workflow_dispatch`, optionally with a specific tag). It calls
`scripts/bump-zed-gpui.sh`, which:

1. reads the latest Zed release from
   `gh api repos/zed-industries/zed/releases/latest` (never a draft or
   pre-release) and stops when it is not newer than the pinned tag;
2. moves the `gpui`/`gpui_platform` tag, `rust-toolchain.toml`,
   `rust-version` and the mirrored patches to what Zed uses at the new tag;
3. runs `cargo update -p gpui -p gpui_platform`, falling back to a full
   `cargo update` only when the targeted update cannot resolve;
4. rewrites the pin table above.

The workflow then force-pushes the result to the `chore/zed-gpui-bump`
branch and opens, or updates, a single pull request titled
`chore(deps): bump Zed GPUI to vX.Y.Z` with links to the release notes of
every stable release since the current pin. `chore` keeps these bumps out of
the release changelog; a bump that needs real code changes should be merged
with a `feat`/`fix` title instead.

The workflow pushes and opens the PR with `secrets.RELEASE_PLEASE_TOKEN`
when it is set, like `release-please.yml`. Without it, it falls back to the
default `GITHUB_TOKEN`, and pull requests opened with that token do not
trigger CI: close and reopen the PR, or push to its branch, to run the
checks. The bump never edits `.github/workflows`, so the token needs no
`workflows` scope.

## Bumping Manually

```bash
scripts/bump-zed-gpui.sh            # latest stable release
scripts/bump-zed-gpui.sh v1.25.0    # a specific stable tag
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny check licenses advisories bans sources
cargo build -p zmail-app --release --locked
```

The script needs an authenticated `gh` CLI, `cargo` and Python 3.11 or
newer. Then launch the app (or run `scripts/capture-release-screenshot.sh`
under Xvfb) to check that it still renders, and fix any GPUI API breakage on
the same branch.

## History

- **Phase 0 (March 20, 2026):** the crates.io `gpui 0.2.2` release. This
  record previously named Zed commit `30ceb9176cb751b0f4f60516a3248f4ded99b082`
  (February 27, 2026) as the GPUI reference, but that commit only declared
  the same crate version; the published crate's `.cargo_vcs_info.json` shows
  it was built from
  [`69e2130295c2649963eb639fc70b4f2ee8ea1624`](https://github.com/zed-industries/zed/commit/69e2130295c2649963eb639fc70b4f2ee8ea1624)
  ("gpui 0.2.2", October 22, 2025). That is the code Zmail ran until the
  move to Zed tags.
- **October 2026 (issue #113):** moved to the Zed `v1.24.2` stable tag.
  The decision, the API churn and the build-time and size deltas are
  recorded in [ADR 0003](../adr/0003-gpui-zed-stable-pin.md).
- **October 2026 (ADR 0006):** moved off the stable tag to the head of Zed
  PR #62379 (`huacnlee/zed@840e095`) for the macOS web renderer, which
  the Windows web renderer uses too; see "Deviation From ADR 0003" above.
- **November 30, 2026 (issue #556):** #62379 closed unmerged and the
  standalone `zed-industries/gpui` repository has no code yet, so the pin
  moved to the pull request's last head (`huacnlee/zed@91d0a51`) as an
  interim step; see "Pull request #62379 closed" above.
