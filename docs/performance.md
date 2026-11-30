# Performance budgets

UI plan Phase 8 item 5 (#122) and #137 set numeric budgets for the
interactions that should feel immediate, measured against a mailbox of
100,000 conversations, and #137 measures them at 10,000 and 1,000,000
too. This page lists the budgets, how each is measured, and the latest
numbers.

## Budgets

| Interaction | Budget |
|---|---|
| Scrolling the thread list, 100k threads | 8.3 ms per frame (120 Hz) |
| Archive, flag, mark read or unread | 100 ms from the action to the visible change |
| Opening a folder | 100 ms |
| Opening a conversation (the next one, from the list) | 100 ms |
| A keystroke in the search field | 100 ms |
| Opening the reader on a heavy conversation | 100 ms |
| Scrolling the reader down a long body | 8.3 ms per frame (120 Hz) |
| Cold start to the first painted list | 500 ms (proposed in #137, not agreed) |
| Scrolling the thread list while a sync writes | 8.3 ms per frame (120 Hz) |
| Memory at idle with 1,000,000 messages | none yet |

"Opening a folder" is the mailbox switch: choosing another folder in the
sidebar until its list is drawn. #137 proposed 50 ms for it.

Which budgets become hard CI gates, and with what tolerance, is still open
(see #137). The last three rows are measured and reported, not gated.

## How it is measured

### UI: `performance_budgets`

```sh
cargo test --release -p zmail-ui --lib performance_budgets -- --ignored --nocapture
```

`crates/zmail-ui/src/view_tests/perf.rs` opens the real `WorkspaceView` in a
GPUI test window, the same harness as the view tests, over a store on
disk in a temporary directory. The store is unlocked as the app unlocks
it (`LocalStore::unlock`), with its key in a keychain of files in that
directory (`FileKeychain`), seeded once, closed, and opened again for the
runs. It holds:

- an Inbox of 100,000 one-message conversations from
  `SyntheticMailboxSpec` (every body stored), plus the three
  `reader_stress_threads` from `zmail-test-support`: 100 unread messages
  of about 2 KB each, one message whose only body is 1 MB of HTML, and one
  message with 60 attachments;
- an Archive of 20,000 conversations and an empty Trash.

`ZMAIL_PERF_THREADS` changes the Inbox's size. #137's synthetic mailboxes
are 10,000, 100,000 (the default) and 1,000,000 conversations:

```sh
ZMAIL_PERF_THREADS=10000 cargo test --release -p zmail-ui --lib performance_budgets -- --ignored --nocapture
ZMAIL_PERF_THREADS=1000000 cargo test --release -p zmail-ui --lib performance_budgets -- --ignored --nocapture
```

`ZMAIL_PERF_REMINDERS` sets a follow-up reminder ("Remind Me If No
Reply…") on that many Inbox conversations, spread evenly through it, all
due long after the run (default none). #628 measured 100:

```sh
ZMAIL_PERF_REMINDERS=100 cargo test --release -p zmail-ui --lib performance_budgets -- --ignored --nocapture
```

On the machine below, seeding takes about 4 s for 10,000, 14 s for
100,000 and 3 minutes for 1,000,000, whose store is 5.4 GB on disk (the
database and its write-ahead log) and whose seeding snapshot takes about
2 GB of memory; a whole 1,000,000 run takes about 4 minutes. The
Archive stays at 20,000 conversations whatever the Inbox's size.

The window is 1440 × 920, the app's default, in the three-pane layout.

The test window uses the platform's real text system (cosmic-text on
Linux, Core Text on macOS, DirectWrite on Windows) instead of the test
platform's no-op one, so text is shaped and glyphs are rasterised as in
the app. Each sample is the wall time of one step on the main thread: the
input event or action, its handlers and store reads, then one window frame
(render, layout, prepaint and paint into the scene), until the executor is
idle. Background tasks (the search read) run on the same thread under the
test dispatcher, so their time is included.

That is the CPU side of a frame. The test platform has no GPU, so a sample
leaves out drawing the scene, presenting it, and the platform's event
delivery: it is a lower bound on the time to a visible change. "Frame
time" below means this CPU time, not a measured frame rate.

- **List scroll:** 120 scroll-wheel events of 64 px over the thread list
  (one second of a fast flick at 120 Hz) near the top, the middle and the
  end of the Inbox; and 100 frames that each jump far down the list, as
  dragging the scrollbar does.
- **Actions:** Select Next (opens the next conversation), Toggle Read,
  Toggle Flag and Archive, dispatched as the key bindings do, 30 times
  each; opening the Archive and the Inbox from the sidebar's handler, 30
  times each (the mailbox switch); and typing three queries a character
  at a time. A keystroke
  shows in the search field in its own frame; the results follow after
  the deliberate 150 ms `SEARCH_DEBOUNCE` pause, so the "results" row
  times the work after the pause, not the pause.
- **Reader open:** each stress conversation opened 10 times, from another
  conversation each time so it loads and lays out from scratch.
- **Reader scroll:** 240 scroll-wheel events of 64 px down the 1 MB HTML
  body, which the reader lays out a chunk of the body per conversation
  list item.
- **Cold start:** five times, a fresh process of the test binary
  (`cold_start_child`) unlocks the closed store as the app does, starts
  the sync service, binds the keymaps and opens the workspace window, and
  times the unlock and then the window until its first frame shows the
  Inbox's rows. Not timed: what the app does before it unlocks (starting
  the process, the GPUI platform, fonts, menus and the background
  runtime) and after the window opens (starting sync, which the harness
  never does). The keychain is files, not the OS keychain (Secret Service,
  Keychain or Credential Manager, each a round trip to another process),
  and the database was written moments before, so the OS has it in its
  file cache: a start after a reboot reads it from disk. The app also
  checks on the unlock every 100 ms (`store_unlock::POLL_INTERVAL`) and
  opens the window at the first check after it finishes, which this
  leaves out; see [what that adds](#cold-start-memory-and-scrolling-during-sync-2026-11-30-137).
- **Memory at idle (Linux only):** the same five processes' resident set
  (`VmRSS` in `/proc/self/status`) before the store opens, and once the
  first frame is drawn and the test clock has moved six seconds, so the
  deferred work and the workspace's first periodic store refresh (every
  5 s) have run. The test platform has no GPU, so the app's GPU buffers
  and glyph atlas textures are not in it, and nothing syncs. Elsewhere
  the table says it was not measured.
- **Scroll during sync:** 1,200 scroll-wheel events of 64 px from the
  middle of the Inbox, the test clock moving one 120 Hz frame before each
  so the workspace's periodic store refresh runs twice, inside the frame
  it falls in, as in the app; first with nothing else running, then while
  another thread writes stretches of 1,024 messages
  (`proton_mirror_stretch`: Inbox, Archive, Sent, Trash, Spam, All Mail and
  labels) into the account with `merge_account_snapshot`, one after
  another with no pause, as a sync catching up does. The writer's time
  per stretch is reported too. A write commits on another connection, so
  each one drops the list's page anchors (#242), and the next refresh
  shows the new mail. Since #625 these frames are the UI thread's time
  only: the test dispatcher runs background tasks on the test's thread
  too, so the harness moves the clock on and runs the tasks one at a
  time, the background ones apart (`advance_clock_split` in
  `view_tests/refresh.rs`), and leaves the background ones out.
- **Periodic refresh** (#625): of the frames above, the ones the
  workspace's periodic store refresh landed in (two a run), on the UI
  thread, and the refresh's reads on its background thread. The harness
  applies the refresh's result in the frame its read started in; the app
  applies it in a later frame, so the frame is an upper bound. A
  conversation marked read after the mark-read delay refreshes too, on
  the UI thread as every change does; those frames are not counted here.

### In CI

The `Performance budgets` job in `.github/workflows/ci.yml` runs
`performance_budgets` on Linux for pull requests that touch `zmail-ui`,
`zmail-store`, `zmail-core`, `zmail-test-support` or the lock file, and
for every push to `main`. It writes the tables to the job summary and
uploads them, with `performance.json`, as the `performance` artefact
(kept 90 days, so `main`'s runs form the trend).

The job reports; it is not the budget. Shared runners vary from run to
run, so a median only fails the job when it is more than five times its
budget (`ZMAIL_PERF_GATE=5`): it catches regressions of the
order-of-magnitude kind the baseline below found. Every measurement #122
set a budget for is gated; the cold start, memory and scroll during sync
rows from #137 are reported only, and `performance.json` marks each
result `"gated": true` or `false`. The frames the periodic refresh lands
in with nothing else running (#625) are gated by the worst of them, not
the median: the same five times the frame budget, 41.7 ms
(`"gated_on": "max"`); while a sync writes they are reported only. Which
budgets should become hard gates, and at what tolerance, is still open. CI runs the 100,000 Inbox only:
the 10,000 and 1,000,000 runs are by hand.

### Store: `cargo bench -p zmail-store`

The divan benchmarks in `crates/zmail-store/benches/store.rs` (see
[`benches/README.md`](../benches/README.md)) include the store side of the
budgets over the same 100k Inbox: a list page at three depths
(`large_mailbox_page`), the first deep page after a change, when its
anchor has to be found again (`large_mailbox_page_first`), the pages a
scrollbar drag reads, each 7,919 rows on from the last as in
`performance_budgets` (`large_mailbox_page_jump`), the counts every
refresh after a change reads (`large_mailbox_refresh_counts`), and
loading each stress conversation (`thread_view_stress`).

```sh
cargo bench -p zmail-store --bench store -- large_mailbox thread_view_stress
```

## Baseline (2026-10-20)

AMD Ryzen 5 3600 (6 cores, 12 threads), Linux dev container, release
profile, Rust 1.98.1, `main` at 6b2ced9 (0.14.0). The container is shared:
other builds and test runs were going on at the same time (load average
about 9), so treat differences under about 30% as noise. An earlier run
of the same code gave medians 10–40% lower for the actions and the same
picture everywhere else.

### UI

| Measurement | n | Median | p95 | Max | Budget | Over budget |
|---|---|---|---|---|---|---|
| Scroll frame, flick (top) | 120 | 4.81 ms | 15.34 ms | 18.03 ms | 8.33 ms | 19 |
| Scroll frame, flick (middle) | 120 | 903 ms | 1,216 ms | 1,314 ms | 8.33 ms | 120 |
| Scroll frame, flick (end) | 120 | 1,798 ms | 1,894 ms | 2,276 ms | 8.33 ms | 120 |
| Scroll frame, scrollbar jump | 100 | 1,099 ms | 2,752 ms | 3,425 ms | 8.33 ms | 100 |
| Open thread (Select Next) | 30 | 11.36 ms | 15.58 ms | 34.48 ms | 100 ms | 0 |
| Mark read / unread | 30 | 162.63 ms | 236.68 ms | 302.41 ms | 100 ms | 30 |
| Flag / unflag | 30 | 135.17 ms | 232.42 ms | 234.36 ms | 100 ms | 29 |
| Archive | 30 | 106.76 ms | 126.80 ms | 186.87 ms | 100 ms | 30 |
| Open folder (20k Archive) | 30 | 17.10 ms | 24.91 ms | 57.30 ms | 100 ms | 0 |
| Open folder (100k Inbox) | 30 | 26.80 ms | 36.82 ms | 51.19 ms | 100 ms | 0 |
| Search keystroke, shows in the field | 32 | 1.42 ms | 2.39 ms | 13.48 ms | 100 ms | 0 |
| Search keystroke, results after the debounce | 32 | 214.75 ms | 338.11 ms | 388.09 ms | 100 ms | 31 |
| Open reader, 100 unread messages | 10 | 7.97 ms | 12.09 ms | 12.09 ms | 100 ms | 0 |
| Open reader, 1 MB HTML body | 10 | 447.90 ms | 665.48 ms | 665.48 ms | 100 ms | 10 |
| Open reader, 60 attachments | 10 | 12.97 ms | 14.08 ms | 14.08 ms | 100 ms | 0 |

Seeding the store took 14.1 s.

### Store

| Benchmark | Median |
|---|---|
| `large_mailbox_page` at row 0 | 1.14 ms |
| `large_mailbox_page` at row 50,000 | 40.58 ms |
| `large_mailbox_page` at row 99,850 | 85.09 ms |
| `large_mailbox_refresh_counts` | 25.31 ms |
| `thread_view_stress`, long conversation | 1.25 ms |
| `thread_view_stress`, 1 MB HTML body | 17.38 ms |
| `thread_view_stress`, 60 attachments | 0.76 ms |

### What missed

- **Scrolling away from the top of a large mailbox.** Frames took about a
  second in the middle of the Inbox and almost two at its end. A page of
  rows was read with `LIMIT … OFFSET` joined to every skipped row (40 ms
  at row 50,000), and every scroll frame read four pages: the list
  renders row 0 to measure the row height, which evicted the cached page
  on screen, and the frame renders twice (the row under the pointer
  changes).
- **Archive, flag and mark read** took 100–160 ms: the store refresh after
  each change counted the Flagged virtual mailbox by scanning every thread
  (45–65 ms), and read store-wide totals nothing showed (8 ms).
- **Search results** took about 200 ms of work, on top of the 150 ms
  debounce: a folder-scoped search listed the folder's 100k threads as an
  `IN` list, then read and sorted every match before the first page.
- **Opening a 1 MB HTML body** took about 450 ms, of which loading the
  thread (and converting the HTML to text) was 17 ms.

## After the fixes (2026-10-20)

The same runs with the fixes in #122's second PR:

- The list reads a page's threads from `threads` alone, so skipping to a
  deep page walks the mailbox's order index (a page at row 99,850: 85 ms
  to 8 ms), and the list keeps row 0 in its own cache, so a scroll frame
  reads the store only when it reaches a new page.
- A partial index over the flagged threads (migration
  `0021_flagged_threads_index`) covers the Flagged count, and the refresh
  no longer reads the store totals.
- A folder-scoped search filters on the thread's mailbox directly, so it
  walks the folder's newest-first index and stops at the page.

This run had a higher load on the shared container (load average about
12) than the baseline. An earlier, quieter run of the same fixes gave
scroll medians of 4.4 ms, 32–40 ms for read, flag and archive, and 13 ms
per scrollbar jump.

| Measurement | n | Median | p95 | Max | Budget | Over budget |
|---|---|---|---|---|---|---|
| Scroll frame, flick (top) | 120 | 5.83 ms | 8.08 ms | 52.75 ms | 8.33 ms | 5 |
| Scroll frame, flick (middle) | 120 | 6.37 ms | 8.78 ms | 13.93 ms | 8.33 ms | 8 |
| Scroll frame, flick (end) | 120 | 6.49 ms | 7.68 ms | 18.26 ms | 8.33 ms | 2 |
| Scroll frame, scrollbar jump | 100 | 18.27 ms | 22.61 ms | 27.07 ms | 8.33 ms | 100 |
| Open thread (Select Next) | 30 | 10.01 ms | 11.63 ms | 33.58 ms | 100 ms | 0 |
| Mark read / unread | 30 | 54.25 ms | 67.46 ms | 84.62 ms | 100 ms | 0 |
| Flag / unflag | 30 | 47.56 ms | 55.89 ms | 61.70 ms | 100 ms | 0 |
| Archive | 30 | 60.93 ms | 84.55 ms | 94.68 ms | 100 ms | 0 |
| Open folder (20k Archive) | 30 | 19.33 ms | 28.37 ms | 31.72 ms | 100 ms | 0 |
| Open folder (100k Inbox) | 30 | 27.87 ms | 48.71 ms | 69.45 ms | 100 ms | 0 |
| Search keystroke, shows in the field | 32 | 1.21 ms | 1.92 ms | 11.53 ms | 100 ms | 0 |
| Search keystroke, results after the debounce | 32 | 30.09 ms | 86.10 ms | 108.12 ms | 100 ms | 1 |
| Open reader, 100 unread messages | 10 | 6.22 ms | 6.80 ms | 6.80 ms | 100 ms | 0 |
| Open reader, 1 MB HTML body | 10 | 435.21 ms | 599.18 ms | 599.18 ms | 100 ms | 10 |
| Open reader, 60 attachments | 10 | 12.77 ms | 13.44 ms | 13.44 ms | 100 ms | 0 |

| Store benchmark | Median |
|---|---|
| `large_mailbox_page` at row 0 | 1.30 ms |
| `large_mailbox_page` at row 50,000 | 4.85 ms |
| `large_mailbox_page` at row 99,850 | 7.93 ms |
| `large_mailbox_refresh_counts` | 8.73 ms |

## After the reader chunking (2026-10-21)

The reader lays out a paragraph longer than 2 KB in pieces of whole
lines, and an expanded message whose body is longer than about 6 KB
takes one conversation list item per chunk of pieces, so the list lays
out only the part on screen (#249). Opening the 1 MB HTML message went
from about 450 ms to under 40 ms, and the CI job now gates it like every
other measurement.

`main` at dfd386a, the same machine, release profile. The shared
container's load average was about 5 when the run started and about 11
when it finished (other agents were building), so treat differences under
about 30% as noise.

| Measurement | n | Median | p95 | Max | Budget | Over budget |
|---|---|---|---|---|---|---|
| Scroll frame, flick (top) | 120 | 5.41 ms | 8.80 ms | 14.19 ms | 8.33 ms | 11 |
| Scroll frame, flick (middle) | 120 | 4.61 ms | 7.33 ms | 12.94 ms | 8.33 ms | 4 |
| Scroll frame, flick (end) | 120 | 4.96 ms | 7.18 ms | 14.49 ms | 8.33 ms | 3 |
| Scroll frame, scrollbar jump | 100 | 15.54 ms | 21.59 ms | 23.45 ms | 8.33 ms | 100 |
| Open thread (Select Next) | 30 | 6.12 ms | 7.59 ms | 24.42 ms | 100 ms | 0 |
| Mark read / unread | 30 | 33.82 ms | 43.70 ms | 53.24 ms | 100 ms | 0 |
| Flag / unflag | 30 | 32.42 ms | 33.56 ms | 33.70 ms | 100 ms | 0 |
| Archive | 30 | 38.30 ms | 39.73 ms | 40.60 ms | 100 ms | 0 |
| Open folder (20k Archive) | 30 | 22.63 ms | 28.46 ms | 32.73 ms | 100 ms | 0 |
| Open folder (100k Inbox) | 30 | 32.52 ms | 40.86 ms | 44.57 ms | 100 ms | 0 |
| Search keystroke, shows in the field | 32 | 1.18 ms | 1.58 ms | 14.84 ms | 100 ms | 0 |
| Search keystroke, results after the debounce | 32 | 30.80 ms | 93.58 ms | 105.73 ms | 100 ms | 1 |
| Open reader, 100 unread messages | 10 | 7.21 ms | 8.20 ms | 8.20 ms | 100 ms | 0 |
| Open reader, 1 MB HTML body | 10 | 38.60 ms | 41.45 ms | 41.45 ms | 100 ms | 0 |
| Open reader, 60 attachments | 10 | 11.02 ms | 11.58 ms | 11.58 ms | 100 ms | 0 |
| Reader scroll frame, 1 MB HTML body | 240 | 1.23 ms | 2.12 ms | 8.12 ms | 8.33 ms | 0 |

Seeding the store took 15.3 s. With `ZMAIL_PERF_GATE=5`, as in CI, the run
passes.

## What still misses

From the run above (`main` at dfd386a):

- **Dragging the scrollbar** across a 100k mailbox: 15.5 ms a frame
  (median; p95 21.6 ms) against 8.3 ms. Each frame lands on a new page,
  and finding a page still walks the mailbox's order index up to its row
  (about 8 ms at the end). Wheel and keyboard scrolling stay within budget
  at any depth, apart from a frame now and then that reads the next page
  (p95 7–9 ms). Tracked in #242, which proposes seeking pages by a
  position index; see [Seeking deep pages from anchors](#seeking-deep-pages-from-anchors-2026-11-29-242)
  for what that changed.
- **A short word typed after a full one** in a 100k folder: `budget r`
  took 107.6 ms after the debounce (the store read alone 102 ms, and
  `budget re` 82 ms), against 100 ms; it is the only search sample over
  budget, and every other keystroke took 25–45 ms. FTS5 expands `r*`
  into every indexed term starting with `r` and merges their doclists
  before the page limit applies. Fixed in #250 with prefix indexes,
  built in the background (see
  [Short words after a full one](#short-words-after-a-full-one-2026-11-30-250)).

Everything else in the tables is within its budget.

## The encrypted store (2026-10-21)

The store is a SQLCipher database from #139 (ADR 0005): every page is
decrypted and its MAC checked when read, and encrypted when written.
On its own that cost 10–35% on mark read, flag and archive, and 1.5–2×
on the scrollbar jump. The same change made each thread keep its store
connections, with a 16 MiB page cache each, so a call no longer opens a
connection and reads every page cold. The net result, from
`performance_budgets` on the development container (two runs each,
medians):

| Measurement | Budget | Before (plaintext) | Encrypted |
|---|---|---|---|
| Scroll frame, flick (top / middle / end) | 8.33 ms | 4.4 / 4.4 / 4.3 ms | 4.4 / 4.4 / 4.4 ms |
| Scroll frame, scrollbar jump | 8.33 ms | 12.2–12.5 ms | 10.7–11.0 ms |
| Open thread (Select Next) | 100 ms | 6.0–6.1 ms | 4.5–5.0 ms |
| Mark read / unread | 100 ms | 33.1–33.6 ms | 17.4–18.7 ms |
| Flag / unflag | 100 ms | 31.7–31.9 ms | 17.2–17.5 ms |
| Archive | 100 ms | 38.3–38.4 ms | 18.6–18.9 ms |
| Open folder (20k / 100k) | 100 ms | 13.6–13.8 / 20.6–21.3 ms | 7.5 / 14.6 ms |
| Search keystroke, results | 100 ms | 30.3 ms | 24.9–25.0 ms |
| Open reader (100 unread / 1 MB HTML / 60 attachments) | 100 ms | 7.2 / 36.4–36.6 / 11.0–11.4 ms | 4.9–5.0 / 33.3 / 9.5 ms |

ADR 0005 §5 has the measurements without the connection cache and the
store benchmarks. Re-measured with the whole of #139 in place (encrypted
attachment files too, `main` at cc1ab3b against the stack's last PR, two
runs each on a busier container, load 9–20): mark read 17.8–19.3 ms
against 34.2–36.1 ms, archive 18.7–21.1 ms against 39.1–43.1 ms, the
scrollbar jump 11.1–12.8 ms against 12.7–13.2 ms, and every other median
within noise of the table above.

## Writing a stretch of older Proton mail (2026-11-16, #478)

A Proton account's older mail arrives in stretches of 1,024 messages
(8 pages of 128, metadata only), each written with
`LocalStore::merge_account_snapshot`, or with
`LocalStore::apply_mail_delta` while the history is listed again after a
refresh request (ADR 0004). #478 reported the download slowing down as
the mirror grew. This is what one stretch costs to write, and where the
time goes.

### How it is measured

```sh
ZMAIL_BACKFILL_SIZES=10000,100000,1000000 cargo bench -p zmail-store --bench backfill
```

`crates/zmail-store/benches/backfill.rs` grows a synthetic account in an
encrypted store on disk to each size in turn and writes the next
stretches into it, timing each phase of the write
(`zmail_store::merge_profile`). The account is shaped like a Proton
mailbox (`zmail_test_support::proton_mirror_stretch`): every message is
in All Mail and in one of Inbox, Archive, Sent, Trash or Spam, one in
four also carries one of six labels, so a million messages are 2.25
million message rows in 2.03 million threads; a fifth of the messages
are in conversations of two to six, some of which straddle two
stretches; mail comes from 4,000 contacts (a few of them most of the
time) and 20,000 bulk senders, and 12% of it is sent mail to one to
three contacts. Messages are metadata only, as the backfill lists them:
no bodies. Without `ZMAIL_BACKFILL_SIZES` it runs 10,000 and 100,000,
which takes about 20 seconds; the million takes about three minutes
(over six before the fix).

AMD Ryzen 5 3600 (6 cores, 12 threads), Linux dev container, release
profile, Rust 1.98.1. All times are milliseconds for one stretch of
1,024 messages; the merge is the median of three stretches, the deltas
one run each. The container was quiet for the "after" run (load
average under 2) and shared with a compile for part of the "before"
run; treat differences under about 20% as noise (the commit alone
varied between 60 and 130 ms).

### Before (`main` at ff1de94, 0.34.2, with the timing added)

`merge_account_snapshot`, 1,024 messages new to the mirror:

| Mirror | match stored threads | compare and write | mailbox counters | address history | search index | commit | other | total |
|---|---|---|---|---|---|---|---|---|
| 10,000 | 10.2 | 78.5 | 5.2 | 47.2 | 10.9 | 71.3 | 1.1 | 224 |
| 100,000 | 73.3 | 76.8 | 125 | 610 | 11.5 | 81.4 | 7.7 | 985 |
| 1,000,000 | 840 | 79.2 | 1,500 | 6,438 | 11.3 | 72.2 | 175 | 9,115 |

`apply_mail_delta`, the same kind of stretch as a relist writes it:

| Mirror | 1,024 messages new to the mirror | 1,024 messages already held, unchanged |
|---|---|---|
| 10,000 | 273 | 196 |
| 100,000 | 976 | 268 |
| 1,000,000 | 9,277 | 1,208 |

Three steps read the whole mirror on every stretch, and each grew in
step with it:

- **The address history rebuild**, #478's main suspect: 62% of the write
  at 100,000 messages and 71% at a million. It grouped every message of
  the account by its address headers.
- **The mailbox counters**: 13% and 16%. Each changed mailbox's threads
  were counted twice, once for the total and once for unread, and a
  stretch changes the largest mailboxes (All Mail, Archive, Inbox).
- **Matching the stored threads**: 7% and 9%, which #478 did not list.
  The merge loaded the id of every thread in each mailbox it touched to
  find the few it needed. Most of "other" at a million was dropping that
  map. It is also all of the growth of the unchanged relist, which
  skips the other two.

Writing the messages, the search index and the commit did not grow.
The write of a stretch took about 0.13 s plus 9 s per million messages
mirrored, so a backfill was quadratic: about 2.2 hours of writing in all
for 1.32 million messages.

### After

`merge_account_snapshot`, 1,024 messages new to the mirror:

| Mirror | match stored threads | compare and write | mailbox counters | address history | search index | commit | other | total |
|---|---|---|---|---|---|---|---|---|
| 10,000 | 3.1 | 77.0 | 0.06 | 4.6 | 10.6 | 74.9 | 0.7 | 171 |
| 100,000 | 3.4 | 78.4 | 0.07 | 6.5 | 10.7 | 82.9 | 0.7 | 183 |
| 1,000,000 | 3.4 | 78.2 | 0.06 | 5.6 | 10.7 | 109 | 0.7 | 208 |

`apply_mail_delta`:

| Mirror | 1,024 messages new to the mirror | 1,024 messages already held, unchanged |
|---|---|---|
| 10,000 | 190 | 193 |
| 100,000 | 187 | 192 |
| 1,000,000 | 246 | 195 |

A stretch now costs about 0.2 s to write whatever the mirror holds
(9.1 s to 0.2 s at a million messages), about four and a half minutes in
all for 1.32 million. The only phase that still moved between 10,000
and a million is the commit (75 to 109 ms, within its run-to-run
spread). The store's other calls of one backfill sync (status,
progress, checkpoints, the mailbox list) take 1.5 ms together at every
size.

What changed (ADR 0004 has the reasoning): stored threads are found one
by one through the index; counters move by what the write added; and
the address history adds the addresses of the added message rows
instead of rebuilding, which gives the same rows because its counts are
sums and its last use and display name are maxima. A write that removes
or changes mail still counts and rebuilds.

### In CI

`merge::incremental_tests` in `zmail-store` runs with the ordinary
tests, so on every pull request:

- `writing_a_stretch_costs_the_same_in_a_small_and_a_large_mirror`
  counts the SQLite virtual machine steps of writing a stretch into
  mirrors of 2,048 and 32,768 messages, for the merge and for both
  kinds of delta, and fails if the larger takes more than a quarter
  more. It counts work, not time, so it does not depend on the runner:
  the same build gives the same counts (821,965 and 817,408 steps for
  the merge). Counting and rebuilding on every stretch, as before, takes
  1.37 million and 4.24 million steps, and the test checks that too, so
  the measure is known to see the regression it guards against.
- `any_sequence_of_writes_matches_counting_and_rebuilding_every_time`
  applies random sequences of stretches, event batches (new mail,
  moves, deletions, read changes, a message back under a new id, a
  changed sender, removed mailboxes, changed addresses), full resyncs
  and local deletes, moves and read changes to two stores, one of which
  counts and rebuilds after every write as before, and compares the
  counters and every address history row after each step.

### What this does not show

- **The download rate of a real account.** #478's figures (57 to 66
  seconds for each stretch between 65,000 and 265,000 messages) are far
  more than the write cost measured here: about 0.7 s at 65,000 and
  2.5 s at 265,000 before the fix, on this machine and this synthetic
  data. So at those sizes most of each stretch was spent elsewhere,
  which leaves the requests (a stretch is the event poll, the addresses,
  the labels and 8 metadata pages, one after another) and their retries;
  nothing here measures them (the next section does). The write would have reached about 12 s
  a stretch by 1.32 million messages. Real mail has longer headers than
  the synthetic account and some stored bodies, so its rebuild was
  probably slower than measured here, but not by the factor of 20 the
  observed times would need.
- **Full snapshots.** `replace_account_snapshot`, which IMAP and JMAP
  syncs and a Proton first sync use, still rebuilds the address history
  and counts the mailboxes when mail changed; #478 does not change it.
  Writing a mirror of about 104,000 messages again with one new message
  took 8.6 s here, of which the rebuild was 0.63 s and comparing every
  stored thread with the snapshot 7.7 s (one set of queries per thread,
  as `benches/README.md` notes).
- **A write that removes mail** (a message moved or deleted on another
  device arrives as an event) still rebuilds the address history, about
  6.5 s at a million messages, and counts the threads of each mailbox
  the message left, as before.


## Fetching a stretch of older Proton mail (2026-11-28, #478)

The write still does not grow. Two runs of the bench on `main` at
e62cca4 (0.39.0), same machine, shared with other work (load average 4
to 9), milliseconds for one stretch:

| Mirror | merge, run 1 | merge, run 2 | delta of new mail, run 1 | run 2 | unchanged relist, run 1 | run 2 |
|---|---|---|---|---|---|---|
| 10,000 | 173 | 170 | 185 | 185 | 192 | 193 |
| 100,000 | 233 | 181 | 468 | 190 | 201 | 194 |
| 1,000,000 | 208 | 209 | 250 | 247 | 195 | 196 |

The two outliers at 100,000 are the commit (101 and 335 ms against 83
and 61 ms in the other run), which is noise on a busy machine; every
other phase matches the "After" table above.

The write is about 0.2 s of a stretch. #478 observed 57 to 66 s
for each stretch, so nearly all of it is the requests, and nothing timed
them. Now each stretch keeps what it cost in the account's checkpoint,
and the terminal UI shows it under the account's sync details (Setup →
Accounts) while older mail arrives:

```text
Last stretch : 1,016 messages in 16.6 s, writing 0.2 s; about 3,331 a minute
Its requests : 13 in 16.1 s: events 0.3 s, addresses and labels 12.5 s, 8 pages 3.3 s; 1 rate limited, 12.0 s waiting to retry
```

- **Last stretch** is the whole sync that fetched and wrote it, from the
  event poll to the stored checkpoint. The rate divides its messages by
  that time plus the time since the stretch before ended (the 1.5 s
  pause and anything else the sync service did in between), so it is
  the download rate as it runs. It is left out after a gap of more than
  ten minutes (Zmail was closed) and for the first stretch.
- **Its requests** splits the requests into the event poll the sync
  starts with, the addresses and the three label types the stretch
  places its messages with, and the metadata pages. A request retried
  after rate limiting or a dropped connection counts once; a page Proton
  answers as stale and that is asked for again counts again, so more
  than 8 pages means stale answers. "Rate limited" counts 429 and 503
  answers; the wait is the time spent before retries (`Retry-After`, or
  10 s plus up to 10 s of jitter without one, at most a minute each).

The counts come from `zmail_proton_api::tally`, which counts the
requests of the future it runs in a task-local, so a message opened or
another account syncing on the same connection at the same time is not
in them. `a_backfill_stretch_records_its_requests_and_rate_limiting`
in `zmail-sync` runs a stretch against the mock Proton server, with one
429, and checks what is stored.

### What to expect

A stretch with the default paging is 13 requests (one event poll, the
addresses, three label types, eight pages of 128) for 1,016 new
messages (each page repeats the cursor message), then a write of about
0.2 s and the 1.5 s pause, one after another. So a stretch takes about
1.7 s plus its requests, and 1,000,000 messages are 985 stretches:

| Time per request | Rate limited answers per stretch | Stretch | Messages a minute | 1,000,000 messages |
|---|---|---|---|---|
| 0.25 s | none | 5.0 s | about 12,300 | 1.4 hours |
| 0.5 s | none | 8.2 s | about 7,400 | 2.2 hours |
| 1 s | none | 14.7 s | about 4,100 | 4.0 hours |
| 0.5 s | 1, waiting 15 s on average | 23.7 s | about 2,600 | 6.5 hours |
| 0.5 s | 3 | 54.7 s | about 1,100 | 15 hours |

The times per request are assumptions, not measurements: nothing here
reaches Proton. The observed 57 to 66 s a stretch fit either three or
four rate-limited answers a stretch, or 4.3 to 4.9 s for each request
with none; the sync details now say which. The live figure for a large
account is still to be recorded here.

What is left to decide once it is (#478): not reading the addresses and
labels again for every stretch (4 of the 13 requests; label and address
changes arrive as events), more pages per stretch, or a shorter pause.
Bridge's own metadata stage lists sequential pages of 128 too, so
listing in parallel is out. None of these is changed yet.

## Seeking deep pages from anchors (2026-11-29, #242)

A page of the thread list deep in a large mailbox found its first row
with `LIMIT … OFFSET`, which walks the mailbox's order index entry by
entry up to it: about 3 ms at row 100,000 on the encrypted store, paid on
every frame of a scrollbar drag, since each frame lands on a new page.

Each store connection now keeps the sort key (`latest_message_at`, `id`)
of rows at multiples of 1,000 of each list it reads, per selection and
filter: its anchors (`crates/zmail-store/src/list_anchors.rs`). A page at
row N seeks to the anchor at row ⌊N/1000⌋ × 1000 and walks fewer than
1,000 rows from there. An anchor is found the first time a page needs
it, by one walk from the nearest anchor above it or from the top, so the
first deep page costs what the `OFFSET` walk did and later ones less. No
schema or UI change.

The anchors are kept only while the database is exactly as it was when
they were found. Each read takes a stamp of two counters SQLite keeps for
the connection: `PRAGMA data_version`, which changes when any other
connection, in this process or another, commits, and `total_changes()`,
the rows the connection has changed itself. Any difference, from a change
to any table, drops every anchor the connection holds. The stamp is the
first read of the read transaction that then finds the anchor and reads
the page, and a read transaction sees one snapshot from its first read,
so a sync write that lands meanwhile shows in this read's stamp or the
next one's: a stale anchor costs a walk, never a wrong page. The tests
compare pages read this way with the `OFFSET` query under random
changes written from the same thread, another connection and another
thread (`src/list_page_tests.rs`).

An anchor takes about 72 bytes (the timestamp string and the id), so a
100,000-thread list holds about 7 KB of them once every anchor is found;
a connection keeps the anchors of at most eight lists.

`main` at 874a17e against the change, the same machine, release profile,
run alternately twice each with the load average between 2.6 and 4.4:

| Measurement | Budget | Before | After |
|---|---|---|---|
| Scroll frame, scrollbar jump: median | 8.33 ms | 12.13–12.31 ms | 10.01–10.95 ms |
| Scroll frame, scrollbar jump: p95 | 8.33 ms | 14.07–14.68 ms | 11.65–12.16 ms |
| Scroll frame, scrollbar jump: max | 8.33 ms | 16.27–23.17 ms | 13.08–20.54 ms |
| Scroll frame, flick (top / middle / end): median | 8.33 ms | 4.9–5.1 ms | 4.8–5.6 ms |

| Store benchmark | Before | After |
|---|---|---|
| `large_mailbox_page` at row 0 | 0.22 ms | 0.21 ms |
| `large_mailbox_page` at row 50,000 | 1.62 ms | 0.22 ms |
| `large_mailbox_page` at row 99,850 | 3.04 ms | 0.28 ms |
| `large_mailbox_page_first` at row 50,000 / 99,850 | (as above) | 1.62 / 3.07 ms |
| `large_mailbox_page_jump` | 2.49 ms | 1.21 ms |

The drag is still over budget: about 2 ms faster, at 10–11 ms a frame.
Finding the page's first row now takes about 0.15 ms of a frame. What is
left, measured with a temporary trace of the store call in
`performance_budgets`: about 3 ms reading the page's 110 rows (the
visible rows and 50 either side) with their latest message and mailbox
from database pages not yet in the cache, so decrypted on the way, and
about 7 ms rendering a list whose rows are all new (a wheel-scroll frame,
which mostly redraws rows already laid out, takes 5 ms in all).

## Changing thousands of conversations at once (2026-11-29, #187)

Select All followed by Archive, Delete, Move, Flag or Mark Read ran one
store transaction per conversation, and every message's write-back was
folded into the queue (`enqueue_message_op`) by a lookup that read every
change already queued for the account, so the time grew with the square
of the selection: 43 seconds to delete 5,000 conversations.

Two changes:

- `MailActions` writes a change 200 conversations to a transaction
  (`LocalStore::thread_batch`), so the sync runtime, which needs the same
  write lock, waits at most for one batch. Each conversation's change is
  still atomic on its own (a savepoint), the undo entry and the events
  are the same, and a change that fails part way keeps the conversations
  before it, as one at a time did.
- Migration `0037_pending_ops_by_message` indexes the write-back queue by
  account, remote id and state, so the fold reads the message's own
  queued changes. `write_back_scale_tests.rs` checks that unflagging one
  conversation takes about the same SQLite steps with 1,000 changes queued
  as with 20 (it took 20 times as many before).

`large_selection_timings` in `crates/zmail-actions/src/tests.rs` times
each change on an ephemeral (encrypted, on disk) store whose Inbox holds
the conversations, two messages each, one after another as listed:

```bash
cargo test --release -p zmail-actions --locked large_selection_timings -- --ignored --nocapture
```

AMD Ryzen 5 3600, release, Rust 1.98.1, `main` at 632ed8f against this
change, and each half of it alone:

| Conversations, change | Before | Batches only | Index only | Both |
|---|---|---|---|---|
| 1,000, archive | 0.97 s | 0.47 s | 0.73 s | 0.19 s |
| 1,000, undo archive | 0.86 s | 0.44 s | 0.63 s | 0.15 s |
| 1,000, flag | 0.89 s | 0.61 s | 0.45 s | 0.13 s |
| 1,000, undo flag | 1.54 s | 1.15 s | 0.63 s | 0.18 s |
| 1,000, mark read | 1.87 s | 1.58 s | 0.49 s | 0.14 s |
| 1,000, delete | 2.15 s | 1.69 s | 0.75 s | 0.19 s |
| 1,000, undo delete | 0.87 s | 0.49 s | 0.63 s | 0.13 s |
| 5,000, archive | 10.7 s | 8.5 s | 3.8 s | 1.1 s |
| 5,000, undo archive | 10.2 s | 8.2 s | 3.3 s | 0.86 s |
| 5,000, flag | 14.1 s | 13.0 s | 2.5 s | 1.0 s |
| 5,000, undo flag | 26.8 s | 24.9 s | 3.4 s | 1.2 s |
| 5,000, mark read | 38.5 s | 37.5 s | 2.6 s | 1.1 s |
| 5,000, delete | 42.9 s | 41.6 s | 3.9 s | 1.2 s |
| 5,000, undo delete | 11.8 s | 9.8 s | 3.3 s | 1.0 s |

The rest is linear, about 0.2 ms a conversation. A change to thousands
of conversations still runs on the UI thread, as every `MailActions`
change does, so the window waits about a second for 5,000.

## Cold start, memory and scrolling during sync (2026-11-30, #137)

#137 asked for the synthetic mailboxes at 10,000, 100,000 and 1,000,000
conversations, and for four measurements `performance_budgets` did not
have: cold start to the first painted list, the mailbox switch, scroll
frames during a background sync, and memory at idle with a million
messages. The mailbox switch is "Opening a folder", which was already
measured. The other three are new; [How it is measured](#ui-performance_budgets)
says how and what each leaves out. They are reported, not gated.

AMD Ryzen 5 3600 (6 cores, 12 threads), 128 GB, Linux dev container,
release profile, Rust 1.98.1, `main` at cdb05f9 (0.58.0) with this
change. The three sizes ran one after another; the container's load
average was 2–4 (other agents were working), so treat differences under
about 30% as noise. The 1 MB HTML reader's p95 (105–326 ms) is one slow
open in ten, which earlier runs on this machine did not show at 100,000;
its median is unchanged.

### The new measurements

| Measurement | Budget | 10,000 | 100,000 | 1,000,000 |
|---|---|---|---|---|
| Cold start to the first painted list: median (max of 5) | 500 ms, proposed | 61 (62) ms | 77 (85) ms | 257 (292) ms |
| of which unlocking the store | none | 6.7 ms | 13.9 ms | 96.1 ms |
| of which the workspace to its first frame | none | 54.0 ms | 63.2 ms | 160.9 ms |
| Scroll frame, no sync: median / p95 / max | 8.33 ms | 4.77 / 5.30 / 19.1 ms | 4.74 / 5.25 / 30.7 ms | 4.78 / 5.33 / 216.7 ms |
| Scroll frame, a sync writing: median / p95 / max | 8.33 ms | 4.60 / 5.27 / 29.6 ms | 4.87 / 5.45 / 50.3 ms | 4.90 / 5.67 / 337.4 ms |
| Scroll frames over budget, of 1,200: no sync / syncing | | 4 / 11 | 4 / 20 | 4 / 20 |
| Sync write of a 1,024-message stretch (its thread): median | none | 226 ms (27 written) | 185 ms (34) | 227 ms (35) |
| The first such write after the actions | none | 308 ms | 796 ms | 5,847 ms |
| Resident set at idle, the list painted (median of 5) | none | 45.3 MiB | 45.8 MiB | 49.0 MiB |
| of which before the store opens | none | 16.9 MiB | 16.9 MiB | 16.9 MiB |
| Opening a folder, the Inbox (the mailbox switch) | 100 ms (#137 proposed 50) | 14.9 ms | 14.9 ms | 15.1 ms |

### Everything else at each size

Medians (p95 in brackets where it says more):

| Measurement | Budget | 10,000 | 100,000 | 1,000,000 |
|---|---|---|---|---|
| Scroll frame, flick (top / middle / end) | 8.33 ms | 4.6 / 4.6 / 4.7 ms | 4.7 / 4.7 / 4.7 ms | 4.7 / 4.7 / 4.7 ms |
| Scroll frame, scrollbar jump | 8.33 ms | 7.07 (8.57) ms | 9.77 (11.71) ms | 12.53 (13.94) ms |
| Open thread (Select Next) | 100 ms | 4.86 ms | 4.85 ms | 4.83 ms |
| Mark read / unread | 100 ms | 6.67 ms | 16.36 ms | 111.75 ms |
| Flag / unflag | 100 ms | 6.21 ms | 16.11 ms | 111.20 ms |
| Archive | 100 ms | 7.96 ms | 17.35 ms | 113.18 ms |
| Open folder (20k Archive) | 100 ms | 7.61 ms | 7.67 ms | 7.77 ms |
| Search keystroke, shows in the field | 100 ms | 1.29 ms | 1.31 ms | 1.33 ms |
| Search keystroke, results after the debounce | 100 ms | 8.90 (21.69) ms | 25.24 (73.64) ms | 183.06 (725.44) ms |
| Open reader, 100 unread messages | 100 ms | 5.11 ms | 5.21 ms | 5.10 ms |
| Open reader, 1 MB HTML body | 100 ms | 41.92 (105.13) ms | 42.17 (125.79) ms | 42.29 (325.59) ms |
| Open reader, 60 attachments | 100 ms | 9.88 ms | 9.78 ms | 9.99 ms |
| Reader scroll frame, 1 MB HTML body | 8.33 ms | 3.08 ms | 3.13 ms | 3.02 ms |

With `ZMAIL_PERF_GATE=5`, as in CI, all three sizes pass.

### What this shows

- **Cold start** is well inside the proposed 500 ms at every size: 77 ms
  at 100,000 and 257 ms at a million, of which the unlock (opening the
  database, its migrations check and identity) is 96 ms and the
  workspace's first frame 161 ms. In the app, add up to 100 ms on top:
  the window opens at the first 100 ms check after the unlock finishes
  (`store_unlock::POLL_INTERVAL`), so a start whose unlock takes 14 ms
  still waits about 100 ms for it. Add the OS keychain's answer and, after
  a reboot, reading the database from disk.
- **Memory at idle** barely grows with the mailbox: 49 MiB with a million
  conversations against 45 MiB with 10,000, about 32 MiB of it the store
  and the workspace (the process before the store opens, with the fonts
  loaded, is 17 MiB). The list reads a page at a time, and each store
  connection's page cache is capped at 16 MiB. The app's GPU buffers and
  glyph atlas, and anything sync holds, come on top.
- **Scrolling while a sync writes** costs nothing measurable per frame at
  any size: the medians and p95s match the scroll with no sync. The sync
  writes on its own connection and thread, and the list reads committed
  pages without waiting for it. What does show is the maximum: most
  likely the frames the workspace's periodic refresh (every 5 s, twice
  in each run) lands in, which read the counts and the page again:
  19–31 ms at 10,000 and 100,000 with no sync, about 200 ms at a million
  with or without it, and up to 337 ms at a million while the sync adds
  mail. That would be the same work as the refresh after a mark read,
  flag or archive (below).

### What misses

- **Mark read, flag and archive at a million conversations:** 111–113 ms
  against 100 ms, from 16–17 ms at 100,000. The refresh after the change
  grows with the mailbox. Not investigated here.
- **A frame of about 200 ms every 5 s at a million conversations**, sync
  or not, most likely the periodic refresh, so a scroll at that size
  would stutter once every 5 s. The periodic refresh took 110 ms of it;
  the slowest frame with no sync is the refresh after the open
  conversation is marked read. See [the periodic refresh](#the-periodic-refresh-off-the-ui-thread-2026-11-30-625).
- **Search results at a million conversations:** 183 ms median and
  725 ms p95 after the debounce, against 100 ms. Probably the short
  prefixes #250 describes at 100,000; see
  [Short words after a full one](#short-words-after-a-full-one-2026-11-30-250)
  for the store reads at a million with the prefix indexes.
- **The scrollbar drag** is still over budget (#242), and grows a little
  with the mailbox: 7.1 ms at 10,000, 9.8 ms at 100,000, 12.5 ms at a
  million.
- **The first partial sync write after a local Archive** takes 0.8 s at
  100,000 and 5.8 s at a million, against 0.2 s for the next one. It is
  the Archive that does it (a single mark read or flag before it does
  not), and the cost grows with the mirror, as a pass over the whole
  account would. It runs on the sync's thread, so the window does not
  wait for it, but it holds the store's write lock for that long, and a
  connection waits at most 5 s for the lock (`busy_timeout`): at a
  million, a change made in the window during it would wait and could
  then fail. Not tried, and not investigated here.

## The refresh after a change and the Reminders view (2026-11-30, #628)

#618 (follow-up reminders) made mark read, flag and archive 2.6 times
slower at 100,000 conversations and almost 5 times slower at a million.
Every refresh after a change counts the Reminders view, to show or hide
its row in the sidebar. The view's filter was written to start from the
reminders, but with plain joins, and no statistics in the store, SQLite
walked every thread in the store (by `idx_threads_mailbox_remote`) and
looked each one's reminder up instead: 16 VM steps a conversation, even
with no reminders at all. The filter now uses `CROSS JOIN`, which holds
SQLite to the intended order: each reminder, its account's mailboxes,
then the conversation's copy in each by index. The count takes 71 steps
with no reminders at any size, and about 100 per reminder. Opening the
Reminders view read the same way and is fixed with it.

`follow_ups_scale_tests` in `zmail-store` pins this: the count, a list
page's reminder lookups and the Reminders view's first page, each in a
1,000 and a 20,000 conversation Inbox, with no reminders and with 100,
must cost no more than 1.5 times as many VM steps in the large one.

AMD Ryzen 5 3600 (6 cores, 12 threads), Linux dev container, release
profile, Rust 1.98.1. `main` at 57eb609 (0.59.0, with #618), the same
with #618 reverted, and this change; one run each, one after another,
container load average 1–6. Medians, in ms (Toggle Read / Toggle Flag /
Archive):

| Build | 100,000 | 1,000,000 |
|---|---|---|
| `main` with #618 reverted | 16.5 / 16.1 / 17.6 | 112.0 / 110.9 / 113.0 |
| `main` (57eb609) | 45.1 / 44.5 / 45.8 | 540.4 / 539.8 / 541.3 |
| This change | 17.4 / 16.7 / 17.6 | 111.2 / 110.1 / 112.2 |
| This change, 100 reminders (`ZMAIL_PERF_REMINDERS=100`) | 17.2 / 16.9 / 18.3 | 111.3 / 110.8 / 112.3 |

The workspace's periodic refresh (every 5 s) reads the same count, so
the slowest scroll frame at a million conversations, most likely the
frame a refresh lands in, grew with #618 too: 706 ms with no sync and
925 ms while a sync wrote, against 284 and 349 ms with #618 reverted.
This change brings it back to 292 and 384 ms (282 and 388 ms with 100
reminders). Every other measurement is within the noise noted above.

Mark read, flag and archive at a million conversations are back where
they were before #618, so still just over the 100 ms budget, as
[What misses](#what-misses) above says.

## The periodic refresh off the UI thread (2026-11-30, #625)

Every 5 s the workspace reads the store again (`refresh_from_store`), so
that mail a sync wrote shows up. It read on the UI thread. Timed call by
call at a million conversations, on #630's branch, the refresh took 107
to 110 ms, and 106 to 108 ms of it was one count: Flagged's unread
conversations for the sidebar. That count numbers each flagged
conversation's copies to list it once (`ROW_NUMBER()` over the account
and the remote thread id), so it reads every flagged conversation from
the threads table: 51,000 of them in this mailbox, where one in twenty
is flagged, spread over all of its pages. Everything else the refresh
read took about 1 ms. While a sync wrote, the frame it landed in also
read the list's page again from the top of the mailbox, as each commit
drops the page anchors (#242): 330 to 340 ms in all.

The periodic refresh now reads on a background thread and applies what
it read on the UI thread (`crates/zmail-ui/src/workspace/store_refresh.rs`):

- What the refresh reads and decides (accounts, folders, counts, drafts
  and outbox, which account, folder and conversation stay open, the
  list's selection) is one function of the store and the window's
  selection, shared with the refresh after a change, which still reads
  on the UI thread so the change shows in its frame.
- The background read also reads the open conversation, the list's
  cached rows (the page on screen and row 0) and its filtered count, so
  the panes take them with the new counts instead of reading them again.
  The list takes the rows only if its pages are still the ones they were
  read for.
- What was read is dropped if the window moved on meanwhile: another
  refresh ran, or another account, folder, conversation, list mode or
  selection was chosen. The next periodic refresh reads again. One read
  runs at a time.

`view_tests/refresh.rs` counts the SQLite VM steps of the periodic
refresh's foreground tasks (the UI thread) and background tasks apart,
in an Inbox of 1,000 and of 20,000 conversations: 7,518 and 97,651 on
the UI thread before, 24 and 24 after, with the reads (7,506 and 97,639
steps) in the background. It also opens another folder while the read
runs and checks that it stays open, and that mail written on another
thread shows after the refresh.

AMD Ryzen 5 3600, release, Rust 1.98.1, #630's branch at 6ecc63a against
this change, two runs each, one after another; the container's load
average was 4 to 7 in the second run and up to 16 in the first. The
second run, in ms:

| Measurement | 100,000 before | 100,000 after | 1,000,000 before | 1,000,000 after |
|---|---|---|---|---|
| Frame the periodic refresh lands in, no sync (UI thread) | not picked out | 4.9 / 7.1 | 114 / 121 | 4.8 / 6.9 |
| Frame the periodic refresh lands in, a sync writing (UI thread) | not picked out | 20.5 / 21.7 | 334 / 342 | 20.1 / 23.1 |
| The periodic refresh's reads, no sync (background thread) | (on the UI thread) | 13.8 / 14.4 | (on the UI thread) | 114 / 117 |
| The periodic refresh's reads, a sync writing (background thread) | (on the UI thread) | 32.5 / 32.8 | (on the UI thread) | 225 / 248 |
| Slowest scroll frame, no sync | 32.7 | 34.4 | 220 | 216 |
| Slowest scroll frame, a sync writing | 53.9 | 25.6 | 350 | 112 |
| Mark read / flag / archive, median | 16.7 / 16.5 / 18.0 | 17.0 / 16.9 / 18.3 | 110 / 110 / 112 | 112 / 111 / 113 |
| Search results after the debounce, median | 26.9 | 26.3 | 190 | 186 |

The before refresh frames at a million are from the call-by-call timing
above (the harness did not pick them out before this change); at
100,000 the slowest frames show the same picture. The first run gave
the same refresh frames (7.0 and 8.2 ms with no sync, 15 to 23 ms while
syncing, at both sizes) and slowest frames while syncing (22.5 and 133
ms after, 61.7 and 340 ms before); its other times at a million were
up to 1.5 times slower on the busier container.

### What this does not fix

- **The slowest frame with no sync** (216 ms at a million, 34 ms at
  100,000) is the refresh after the open conversation is marked read,
  which runs on the UI thread as every change's does, and the reader
  laying the conversation out again. Its 110 ms are the same Flagged
  count; it is the same cost as mark read, flag and archive at a million
  (110 to 113 ms, still over the 100 ms budget). Reading the sidebar's
  counts after a change in the background as well, or making the count
  cheaper (an index that covers it), would take most of it away; neither
  is done here.
- **The slowest frame while a sync writes** (112 ms at a million) is no
  longer the refresh: it is the list reading a new page deep in the
  mailbox after a commit dropped the page anchors (#242), which walks
  the index from the top. It comes each time the scroll reaches a new
  page, about every 66 frames here.
- **The frame that shows new mail** takes 20 to 23 ms at both sizes
  while a sync writes: drawing the panes whose counts and rows changed,
  not reading. With nothing new it takes 5 to 7 ms.

## Short words after a full one (2026-11-30, #250)

In a 100k-thread folder most live-search keystrokes returned their first
page in about 25 ms after the debounce, but a short word typed after a
full one did not: `budget r` took about 90 ms for the store read alone,
and `budget re` about 70 ms. A word is matched as a prefix, so
`budget r` is the FTS5 query `"budget"* AND "r"*`, and FTS5 answered
`"r"*` by merging the doclists of every indexed term that starts with
`r` before the page limit applied.

The search index now keeps one- and two-character prefix indexes
(`prefix='1 2'`), so such a term reads one prepared doclist. Results do
not change: a prefix index is FTS5's own shortcut for the same lookup.
FTS5 fixes a table's prefix indexes when it is created, so a store
indexed by an older Zmail needs its index built again: about 12 s at
120,000 conversations in one go, longer at a million. It is never done
while the store opens, and the long part of it never holds the store's
write lock.

### The background rebuild

`crates/zmail-store/src/search_rebuild.rs` has the details;
`crates/zmail-sync/src/search_index.rs` runs it.

- **Migration `0047_search_prefix_index`** only creates an empty prefix
  index in the store (`search_documents_next`), the rebuild's state
  (`search_index_rebuild`) and a log of changed threads
  (`search_rebuild_changes`). A store whose index is empty (a new store)
  switches at once.
- **Copy, outside the store.** The new index is built in a scratch
  database beside the store, `<store>.search-rebuild`, encrypted with the
  store's key and attached only to the rebuild's own connection. Each
  step reads the next 32 documents (about 64 KiB) from the index in use,
  a read that neither waits for nor blocks a writer, and writes them, and
  up to 64 pages of FTS5 merging (16 segments at a time), into the
  scratch database, under its lock alone. FTS5 stops a merge only between terms, and a one-letter
  prefix's doclist covers most documents, so these merges take longer as
  the index grows (seconds at a million): here they hold up nobody.
- **Move.** Once everything is copied, the scratch index is frozen and its
  tables are copied row for row into the store's empty index, which has
  the same definition, so it becomes the same index: each step one short
  write transaction of 64 rows and about 64 KiB (512 of the tables whose
  rows are a few bytes).
- **Catch up and switch.** Every writer re-indexes the threads it changed
  before it commits, and while a rebuild is pending it also logs their
  ids. Copy steps re-copy logged threads they already copied, but the
  copy ends as soon as every document is copied, whatever the log still
  holds; after the move, each step applies 16 logged changes to the new
  index in the store, with only the shortest pause between these steps so
  they outrun new writes. The step that applies the last of them also
  renames the old
  index to `search_documents_retired` and the new one to
  `search_documents`, so the two hold the same documents at that commit.
  Readers see one index or the other, never a mix.
- **Retire.** The scratch database is deleted, and each step deletes 64
  rows (about 64 KiB; 512 small rows) of the old index's tables and then
  of the change log, and finally drops what is left. On a store compacted
  once (below), steps also give the freed pages back, 64 at a time.
- **Never waiting, never long.** No step waits for a lock: when one it
  needs is held, it does nothing, and the rebuild backs off for 250 ms.
  The steps that write the store do the same amount of work whatever its
  size (`steps_that_write_the_store_are_bounded_whatever_its_size`
  counts SQLite VM steps, FTS5's own included, for stores of 400 and
  3,200 conversations: equal for each kind, and none over 40,000).
- **Polite with the disk.** The rebuild checkpoints the write-ahead logs
  itself, passively (it waits for no one) and in small pieces: the
  store's just before and after every step that writes it, so no user
  commit ever copies the rebuild's pages and the second checkpoint
  counts only the step's, and the scratch database's every four copy
  steps. Each checkpoint copies under 2 MiB
  (`each_checkpoint_writes_a_bounded_amount_whatever_the_store_size`).
  After each step it sleeps for the longer of nine times the step's time
  (at least 50 ms, so it works at most a tenth of the time) and the time
  what it wrote takes at 2 MB a second, each page counted twice, into the
  log and into the database. It
  waits while any account syncs or body indexing runs (rechecked every
  second), until the user
  has been idle for 2 s (both frontends report key presses, clicks and
  scrolls), while background indexing is off, and on battery power unless
  indexing may run on battery (rechecked every 30 s; Zmail can tell only
  on Linux so far). It runs on a thread of its own, `zmail-search-index`,
  only in the process that syncs the store; Settings → Mail says
  "Optimising search… 40%" until the new index is in use.
- **Room on the disk.** Before the copy and before the move it checks the
  free space on the store's disk (Unix; elsewhere it cannot tell and does
  not wait): it needs 1.2 times what it is about to write (the index,
  estimated from the number of documents and a sample of their text,
  then the scratch database itself) plus 500 MB. When that is not there,
  it waits, checking again every minute, and the Settings line says
  "Optimising search… needs 2.4 GB free"; `zmail-app index --search`
  stops with that message instead.
- **Resumable and disposable.** Each step commits its progress, so a crash
  or quit loses at most the step in flight. The scratch database is only a
  cache of work: when it is missing, cannot be read (the store's key was
  rotated, say) or belongs to another rebuild, the copy starts again.
  Backups (`VACUUM INTO`) do not include it, and a restored backup simply
  rebuilds. A store that never runs the rebuild keeps searching its old
  index, with the same results; `zmail-app index --search` finishes it in
  the foreground.

### Compacting the store

SQLite keeps deleted pages as free pages inside the file and reuses them
as the store grows; it gives them back only with `VACUUM`, which rewrites
the whole file, takes minutes on a large store and makes other writers
wait. Zmail never does that by itself: Settings → Mail → Compact Store
and `zmail-app compact` run it when the user asks. Sync pauses for it:
the app starts no sync, outbox send, body indexing or rebuild step, and
waits for those running to end first (`SyncService::pause_sync`), then
syncs every account once it is over; the command line holds the sync
lock, so no other Zmail starts syncing, and stops with an error while
one does. That `VACUUM` also
turns on incremental auto-vacuum, after which the rebuild gives the old
index's pages back as it removes it. The temporary database `VACUUM`
builds goes to a file rather than memory (it would need as much memory
as the store is large), and SQLCipher encrypts it with the store's key:
`compacting_writes_no_plaintext_temporary_file` reads it while it exists,
on Linux.

### How it is measured

`cargo bench -p zmail-store --bench search_index`
(`crates/zmail-store/benches/search_index.rs`). For each size, an
encrypted store on disk holds the `performance_budgets` dataset (an Inbox
of that many one-message conversations with 600-byte bodies, every body
stored, the reader stress conversations, and a 20,000-conversation
Archive), indexed as an older Zmail indexed it, and opened with this one,
which leaves the rebuild pending. Store reads are the search field's: the
Inbox's folder scope, the first page of 100, the warm median of 11.

The rebuild runs through the app's own loop (`run_search_index_rebuild`,
paced as the app paces it), with its gate always open: it never waits
for an idle user or a finished sync, the worst case for the app. Meanwhile
the bench takes one sample of each latency every 40 ms: a user action
(marking a conversation read), a sync write (storing a body, which
re-indexes its conversation, so every sample also logs a change the
rebuild has to catch up with) and a scroll (a page of 100 at a random
offset). 3,000 samples of each with nothing else running come first, the
idle baseline. The bench notes what the rebuild was doing when each
sample over 50 ms began, what each kind of step wrote, and times a sync
write of 1, 64 and 1,024 new messages before the rebuild (old index) and
after it (new index).

AMD Ryzen 5 3600 (6 cores, 12 threads), 128 GB, Linux dev container,
release profile, Rust 1.98.1. Other agents were building and testing in
the container; the load average is given with each run.

### 100,000 conversations (120,003 with the Archive), paced as the app runs it

Load average: median 7.5, from 0.6 to 16.9; 9 to 13 while the idle
baseline was taken.

| Query | Before (old index) | After (rebuilt) |
|---|---|---|
| `budget` | 20.7 ms | 21.8 ms |
| `budget r` | 94.2 ms | 27.2 ms |
| `budget re` | 71.3 ms | 26.8 ms |
| `budget rev` | 33.1 ms | 28.4 ms |
| `r` | 95.4 ms | 20.7 ms |
| `re` | 74.6 ms | 20.8 ms |
| `b` / `k` / `f` | 26.7 to 29.9 ms | 18.7 to 18.9 ms |
| `from:a` | 14.8 ms | 7.3 ms |
| `subject:re` | 20.7 ms | 12.9 ms |

| Size | Before | After |
|---|---|---|
| Search index with its documents (`dbstat`) | 164.5 MB | 242.8 MB |
| Store file | 344.4 MB | 619.7 MB |
| Free pages in the file | 1.4 MB | 189.8 MB |

The rebuild took 6,054 s (1 hour 41 minutes), 438.5 s of it working (a
duty cycle of 7.2%), and its checkpoints wrote about 6.6 GB, 1.1 MB a
second over the run. The catch-up wrote 2.9 GB of that: the bench's
sync write every 40 ms for 100 minutes logged some 124,000 changes, far
more than an app whose rebuild waits for idle time and finished syncs
would see.

| Step | Holds the store's write lock | Count | Median | p99 | Longest | Written |
|---|---|---|---|---|---|---|
| Copy (scratch database only) | no | 3,934 | 16.1 ms | 436.5 ms | 7.42 s | 1,996 MB |
| Freeze | yes | 1 | 11.2 ms | | | 4 MB |
| Move | yes | 3,847 | 2.9 ms | 32.8 ms | 66.4 ms | 867 MB |
| Catch up | yes | 3,691 | 6.4 ms | 37.3 ms | 235.7 ms | 2,929 MB |
| Switch | yes | 1 | 20.4 ms | | | 1 MB |
| Retire | yes | 2,595 | 2.6 ms | 32.0 ms | 87.4 ms | 841 MB |
| Contended (did nothing) | no | 578 | 0.1 ms | 0.3 ms | 4.4 ms | |
| Checkpoint | no | 11,119 | 9.1 ms | 124.3 ms | 3.09 s | |

| Latency: median / p95 / p99 / p99.9 / max | Idle (n = 3,000) | During the rebuild (n = 124,112) |
|---|---|---|
| Action (mark read) | 0.7 / 2.1 / 25.3 / 545.8 / 2,724 ms | 0.7 / 3.1 / 27.4 / 229.5 / 3,808 ms |
| Sync write (store a body) | 0.9 / 4.3 / 266.9 / 1,570 / 2,394 ms | 0.8 / 2.2 / 28.5 / 321.4 / 6,534 ms |
| Scroll (page of 100) | 2.8 / 9.5 / 15.3 / 36.6 / 189.8 ms | 3.0 / 8.0 / 14.2 / 67.0 / 327.1 ms |

Of the 1,833 samples over 50 ms during the rebuild, 1,681 began while
the rebuild was asleep between steps, 76 during a copy step, 46 during a
step that holds the store's write lock and 30 during a checkpoint.

A sync write of new mail, median, on the old index before the rebuild
and on the new one after:

| New messages | Before | After | Ratio |
|---|---|---|---|
| 1 | 0.9 ms | 3.0 ms | 3.27 |
| 64 | 35.6 ms | 65.5 ms | 1.84 |
| 1,024 | 553.6 ms | 1,286.4 ms | 2.32 |

### 1,000,000 conversations (1,020,003 with the Archive), paced, the first 45 minutes

`ZMAIL_SEARCH_BENCH_STOP_AFTER_SECS=2700`: the rebuild got to 14% of the
copy in 45 minutes, 164.5 s of it working (6.1%), and its checkpoints
wrote 3.0 GB (1.1 MB a second). At that rate the whole rebuild would
take about five and a half hours of open gate. Load average: median 1.4,
from 0.5 to 40.9 (other agents' builds, for minutes at a time).
Opening the store after the upgrade took 1.5 s this time; the migration's
own work does not grow with the store
(`the_migration_does_the_same_work_whatever_the_store_size`), and other
runs measured 17 and 41 ms.

| Step | Holds the store's write lock | Count | Median | p99 | Longest | Written |
|---|---|---|---|---|---|---|
| Copy (scratch database only) | no | 7,129 | 10.0 ms | 102.2 ms | 5.69 s | 2,995 MB |
| Checkpoint | no | 1,782 | 6.8 ms | 87.7 ms | 758 ms | |

| Latency: median / p95 / p99 / p99.9 / max | Idle (n = 3,000) | During the copy (n = 56,959) |
|---|---|---|
| Action (mark read) | 0.7 / 2.0 / 26.1 / 341.8 / 838.3 ms | 0.6 / 0.9 / 18.7 / 126.1 / 5,742 ms |
| Sync write (store a body) | 0.9 / 4.1 / 303.7 / 2,298 / 3,217 ms | 0.7 / 1.3 / 47.4 / 595.5 / 5,246 ms |
| Scroll (page of 100) | 3.4 / 9.2 / 22.0 / 193.9 / 295.9 ms | 3.1 / 3.9 / 5.4 / 12.0 / 93.6 ms |

Of the 857 samples over 50 ms, 816 began while the rebuild was asleep,
28 during a copy step and 13 during a checkpoint. The longest copy step,
5.7 s, matches the longest action: FTS5 merges a term's whole doclist at
once, and at a million conversations a one-letter prefix's runs to tens
of megabytes. Outside the store's lock, it still has to reach the disk,
and an app write that lands then waits for the disk behind it.

### Where this stands against the bar

The bar set for this change: during the rebuild, the p99 of an action
and of a sync write within a few milliseconds of the idle baseline, and
their maximum within 50 ms of the idle maximum.

- **The p99 is met at 100,000**: actions 27.4 ms during against 25.3 ms
  idle, sync writes 28.5 ms against 266.9 ms, scrolls 14.2 ms against
  15.3 ms.
- **At a million (the first 45 minutes, the copy), the p99 is met too**:
  actions 18.7 ms against 26.1 ms idle, sync writes 47.4 ms against
  303.7 ms.
- **The maximum is not met.** It was 3.8 s for an action
  and 6.5 s for a sync write during the rebuild, against 2.7 s and 2.4 s
  idle. Both sides are dominated by the machine: the idle baseline was
  taken at a load average of 9 to 13, and its own maxima are seconds.
  92% of the slow samples began while the rebuild was asleep, and the
  longest any step held the store's write lock was 236 ms (p99 37 ms).
  Each maximum is a single sample out of 124,112 during the rebuild
  against 3,000 idle, so it says little either way. At a million, on a
  quieter machine (load median 1.4), the maximum was 5.7 s against 0.8 s
  idle, and it lines up with a 5.7 s copy step: FTS5's merge of one
  long doclist, written in one burst to the scratch database. That burst
  is outside the store's lock but not outside the disk, and neither the
  disk budget (which paces between steps) nor the small checkpoints can
  split a single merge. Meeting the maximum at that size would need the
  scratch index built without merging its largest levels while copying
  (more segments, and one bounded merge pass at the end), or a disk
  scheduler Zmail does not control.
- **Writing new mail is slower after the rebuild**: a sync write of 1, 64
  and 1,024 new messages took 3.3, 1.8 and 2.3 times as long as before.
  This is over the 1.5 times allowed, and not fixed here. Part of it is
  what prefix indexes cost on every write: each word is indexed with its
  one- and two-letter prefixes too, which the first version measured at
  1.7 times for re-indexing 1,024 conversations. Part is the state the
  rebuild leaves the index in: the catch-up adds a small segment per step
  with merging off (3,691 of them in this run), and the first writes after
  the switch pay for merging them. The second part can be fixed with a
  bounded merge-down phase before the rebuild ends; the first is the price
  of the feature.

### What this leaves

- **The bar above.** It needs a measurement on a quiet machine, and a
  decision on the write cost of prefix indexes.
- **Time.** At 100,000 conversations the rebuild took 1 hour 41 minutes
  of open gate, much of it catching up with the bench's own writes. At a
  million it would take many hours of idle time.
- **Space while it runs.** The scratch database is about the size of the
  new index until the switch. The store file then keeps the old index's
  space as free pages until Compact Store, or later rebuilds on a
  compacted store, give it back.
