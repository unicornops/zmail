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
| Dragging the thread list's scrollbar | 16.7 ms per frame (60 Hz, #242) |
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

Dragging the scrollbar lands every frame on rows the list has not drawn
yet, so it has a 60 Hz budget (decided on #242, 2026-11-30); the wheel
and the keyboard keep 120 Hz.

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

Since #650 the seeded store gets the query planner's statistics before
anything is measured, as the app gathers them a minute after it starts
(`LocalStore::optimize`); the first run, its longest write transaction
and five runs that find nothing to do are reported.
`ZMAIL_PERF_STATISTICS=0` leaves them out, as every store was before:

```sh
ZMAIL_PERF_STATISTICS=0 cargo test --release -p zmail-ui --lib performance_budgets -- --ignored --nocapture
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
  at a time. Since #633 the four dispatched actions are the UI thread's
  time only, as the scroll during sync below is: the change shows in
  that frame, and the sidebar's counts it sets off are read on a
  background thread, which has a row of its own. Since #629 that row
  also holds the change's store write, which a background writer makes;
  and the first 500 conversations of the Inbox, selected, are moved to
  an empty Spam three times, the same way (a row for the UI thread, one
  for the writer and the reads after it). A keystroke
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
(`"gated_on": "max"`); while a sync writes they are reported only. So
is the worst frame of the scroll in the middle of the Inbox with nothing
else running (#660), in which the open conversation is marked read and
the list reads its deep page again; the scroll while a sync writes is
reported only. Which
budgets should become hard gates, and at what tolerance, is still open.

CI runs the 100,000 Inbox, then the 1,000,000 one with the same gate
and one more (#633): the medians of mark read, flag and archive, and
since #629 of moving 500 selected conversations to Spam, must be inside
their 100 ms budget itself (`ZMAIL_PERF_ACTION_GATE=1`). Its
tables are in the same artefact, under `1m`. The 10,000 run is by hand.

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
  before the page limit applies. Tracked in #250; since #670 a short
  last word waits for a pause, see
  [A short last word while typing](#a-short-last-word-while-typing-2026-12-01-670).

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
next one's: a stale anchor costs a walk, never a wrong page. (Since #660
a change moves the anchors instead of dropping them: [Keeping the list's
anchors across a change](#keeping-the-lists-anchors-across-a-change-2026-12-01-660).)
The tests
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
  grows with the mailbox. Not investigated here. Fixed since: see
  [the Flagged count](#the-flagged-count-and-the-sidebars-counts-after-a-change-2026-11-30-633).
- **A frame of about 200 ms every 5 s at a million conversations**, sync
  or not, most likely the periodic refresh, so a scroll at that size
  would stutter once every 5 s. The periodic refresh took 110 ms of it;
  the slowest frame with no sync is the refresh after the open
  conversation is marked read. See [the periodic refresh](#the-periodic-refresh-off-the-ui-thread-2026-11-30-625).
- **Search results at a million conversations:** 183 ms median and
  725 ms p95 after the debounce, against 100 ms. Probably the short
  prefixes #250 describes at 100,000; not looked into here.
- **The scrollbar drag** is still over the 120 Hz budget (#242), and
  grows a little with the mailbox: 7.1 ms at 10,000, 9.8 ms at 100,000,
  12.5 ms at a million. Its budget is now 60 Hz (16.7 ms), which it
  meets at every size.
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
[What misses](#what-misses) above says. #633 [fixed that](#the-flagged-count-and-the-sidebars-counts-after-a-change-2026-11-30-633).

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
  is done here. #633 does both: see the next section.
- **The slowest frame while a sync writes** (112 ms at a million) is no
  longer the refresh: it is the list reading a new page deep in the
  mailbox after a commit dropped the page anchors (#242), which walks
  the index from the top. It comes each time the scroll reaches a new
  page, about every 66 frames here.
- **The frame that shows new mail** takes 20 to 23 ms at both sizes
  while a sync writes: drawing the panes whose counts and rows changed,
  not reading. With nothing new it takes 5 to 7 ms.

## The Flagged count and the sidebar's counts after a change (2026-11-30, #633)

Mark read, flag and archive at a million conversations took 111 to 114
ms against their 100 ms budget, and the slowest frame of a scroll with
no sync took 216 ms: the refresh after the open conversation was marked
read. Both were the refresh after a change, on the UI thread, and 106 to
108 ms of it was one count, Flagged's unread conversations for the
sidebar ([#625's profile](#the-periodic-refresh-off-the-ui-thread-2026-11-30-625)).

The count was not reading the threads table: `idx_threads_flagged`
(0021) already covered it. It was the work done per flagged
conversation. To list each flagged conversation once per account,
preferring its Inbox copy, the Flagged view numbered every flagged
conversation's copies (`ROW_NUMBER()` over the account and the remote
thread id, a sort and a temporary index), whatever it was asked: about
97 SQLite VM steps for each flagged conversation in the store, 51,000 of
them in the benchmark's mailbox. Asking whether Flagged lists one
conversation, which every refresh does while Flagged is shown, cost the
same.

Two changes:

- **The query** (`selection_filter` in `zmail-store`): a flagged copy
  outside Trash and Junk is listed unless another flagged copy of the
  same conversation in its account comes first (the Inbox copy, then the
  oldest). A new partial index, `idx_threads_flagged_conversation` on
  the flagged threads' remote thread id (migration 0048), finds the other
  copies with one lookup. The count takes about 26 steps a flagged
  conversation instead of 97, and whether Flagged lists a conversation
  takes 105 steps at any size (3,551 at 1,000 conversations and 72,445 at
  20,000 before). Opening the Flagged view reads less with it too.
- **Where the counts are read** (`WorkspaceView::read_sidebar_counts`):
  the refresh after a change still reads, on the UI thread, everything
  the change shows in its own frame (the row, the list, the reader, the
  folder counts), but no longer the sidebar's counts (Flagged's unread
  conversations and the Reminders view), which grow with the flagged
  conversations and the reminders in the store. They follow from a read
  on a background thread, as the periodic refresh's do since #625. One
  such read runs at a time; a change made while it runs reads them again
  when it finishes, and a read never replaces the counts of one started
  after it.

`flagged_scale_tests` in `zmail-store` counts VM steps: the count at a
fixed number of flagged conversations costs the same in an Inbox of
1,000 and of 20,000 (2,660 steps for 100 flagged at both sizes), at most
40 steps a flagged conversation in the synthetic mailboxes (one in
twenty flagged), and whether Flagged lists a conversation does not grow
with the mailbox. A reference test checks that the view lists, counts
and says it lists exactly what numbering the copies did, in three
accounts with copies in labels, All Mail, Trash and Junk.
`view_tests/refresh.rs::a_change_reads_the_sidebar_counts_off_the_ui_thread`
flags a conversation with Toggle Flag in an Inbox of 1,000 and of 20,000
conversations: the UI thread ran 15,662 and 195,928 VM steps before,
3,285 at both sizes after, and the flag shows in the list and the reader
before any task runs. (It first measured 6,113: opening the conversation
asked the sync service for its body, and that download's refresh landed
inside the change only when the sync thread was quick enough. The test
now stores every body, as the performance budgets do.)

The count still reads every flagged conversation, so it grows with how
many there are: 25 ms at a million conversations (51,000 flagged), now
on a background thread. It is on the UI thread only while the Flagged
view itself is shown, as that list's own count.

`performance_budgets` now times the four dispatched actions on the UI
thread only, and the sidebar's counts they set off on a row of their
own ([How it is measured](#ui-performance_budgets)). Before #633 the
counts ran on the UI thread, so its numbers are the same either way.

AMD Ryzen 5 3600, release, Rust 1.98.1. `main` at 4d3e9fd (0.60.3)
against this change, the three sizes one after another for each, the
load average 2.8 to 5.7 throughout. In ms:

| Measurement | Budget | 10,000 before | 10,000 after | 100,000 before | 100,000 after | 1,000,000 before | 1,000,000 after |
|---|---|---|---|---|---|---|---|
| Mark read, median | 100 | 6.85 | 3.59 | 16.87 | 4.95 | 112.41 | 4.54 |
| Flag, median | 100 | 6.39 | 3.22 | 16.52 | 4.50 | 112.44 | 3.96 |
| Archive, median | 100 | 8.23 | 4.76 | 18.00 | 5.06 | 114.39 | 5.60 |
| The sidebar's counts after a change (background thread), median | none | (UI thread) | 0.86 | (UI thread) | 2.98 | (UI thread) | 25.24 |
| Slowest scroll frame, no sync | 8.33 | 24.6 | 16.0 | 32.5 | 19.1 | 216.6 | 110.6 |
| Slowest scroll frame, a sync writing | 8.33 | 22.3 | 20.4 | 21.9 | 22.8 | 109.7 | 110.2 |
| The periodic refresh's reads, no sync (background thread), median | none | 4.13 | 1.78 | 13.70 | 3.99 | 113.73 | 26.45 |
| The periodic refresh's reads, a sync writing (background thread), median | none | 8.63 | 4.23 | 27.07 | 18.04 | 205.56 | 130.39 |
| Cold start to the first painted list, median | 500 | 62.5 | 61.7 | 83.0 | 73.9 | 262.2 | 189.4 |
| Search results after the debounce, median | 100 | 9.27 | 9.04 | 25.14 | 25.07 | 186.64 | 187.18 |

Everything else is within the noise of the earlier runs. With
`ZMAIL_PERF_GATE=5` and `ZMAIL_PERF_ACTION_GATE=1`, all three sizes
pass; CI now runs the million too ([In CI](#in-ci)). An earlier run of
this change at a load average of 3 to 12 gave the same picture (mark
read, flag and archive at a million 4.4, 4.1 and 5.8 ms; the slowest
frame with no sync 112 ms).

### What is left

- **The slowest frame with no sync at a million conversations** (done
  in #660, [below](#keeping-the-lists-anchors-across-a-change-2026-12-01-660))
  is now 110 ms, and it is still the refresh after the open conversation
  is marked read, but no longer its counts: timed call by call, the refresh
  read for 0.3 ms and then spent 91 ms reading the list's page again
  (`MessageListView::reload_rows`). Any change to the database drops the
  connection's page anchors (#242), so the page in the middle of the
  Inbox, row 500,000, is found by walking the order index from the top.
  The frame a sync's commit makes the list read a new page (110 ms while
  syncing) is the same walk. Keeping the anchors across a change that
  does not move any row (mark read and flag in a folder, say), or
  reading the page's rows by id after a change and its place in the
  background, would take it away (#660).
- **Search results at a million conversations** are unchanged: 187 ms
  median, 739 ms p95 (#250).

## A short last word while typing (2026-12-01, #670)

Live search ran the search field's whole text at every pause of 150 ms.
A last word of one or two characters is a prefix that matches the
beginning of almost every indexed term, and FTS5 merges all of their
entries before the page limit applies: `budget r` took 90 ms over
100,000 conversations and 913 ms over a million, where `budget` took 21
and 176 ms. A prefix index (#250, PR #584) made those reads fast but
every later sync write 1.8 to 3.3 times slower, so it was not merged.

Now a trailing short prefix is left out while typing
(`zmail_core::search::live_query`): `budget r` searches for `budget`,
which already shows, so nothing is read, and a short word on its own
changes nothing. The whole text runs after a pause of 600 ms
(`SHORT_PREFIX_SETTLE`) or at once on Enter or Down, on a background
thread, and its results are dropped if the field's text has changed by
then. The rules (negated words, `from:`, quoted phrases, punctuation)
are in [Searching as you type](./search.md#searching-as-you-type). The
terminal UI does the same, and reads the whole query on a thread of its
own. Down in the search field used to read on the UI thread; it now
reads in the background and selects the first result when it arrives.

`cargo bench -p zmail-store --bench search_index` (`ZMAIL_SEARCH_BENCH_SIZES=100000,1000000`),
the per-query benchmark from #584's branch without its rebuild code,
times each read (warm median of 11) and types `budget review` a
character at a time. Before is how live search ran (the debounce, then
the whole text); after is how it runs now (the debounce, then the live
query, or nothing; the whole text after the pause). Both come from the
same run on the same store. AMD Ryzen 5 3600, release, Rust 1.98.1, the
container's load average 7.7 (1 min) at the start of the 100,000 run,
6.2 between the sizes and 1.7 at the end of the million.

Keystroke to results, in ms; "unchanged" means the list keeps what it
shows and nothing is read; the last column is when the whole text's
results show if typing stops there.

| Text | 100k before | 100k after | 100k on a pause | 1M before | 1M after | 1M on a pause |
|---|---|---|---|---|---|---|
| `b` | 175 | unchanged | 625 | 353 | unchanged | 803 |
| `bu` | 173 | unchanged | 623 | 336 | unchanged | 786 |
| `bud` | 173 | 173 | | 337 | 337 | |
| `budg` | 173 | 173 | | 336 | 337 | |
| `budge` | 173 | 173 | | 336 | 337 | |
| `budget` | 172 | 171 | | 327 | 327 | |
| `budget ` | 171 | unchanged | | 327 | unchanged | |
| `budget r` | 241 | unchanged | 691 | 1,064 | unchanged | 1,514 |
| `budget re` | 221 | unchanged | 671 | 880 | unchanged | 1,330 |
| `budget rev` | 177 | 178 | | 437 | 436 | |
| `budget revi` | 178 | 178 | | 436 | 435 | |
| `budget revie` | 178 | 178 | | 436 | 436 | |
| `budget review` | 177 | 177 | | 427 | 429 | |

The store reads of the whole typing (one per pause between keystrokes)
took 431 ms before and 201 ms after at 100,000, and 4,082 ms before
and 1,873 ms after at a million. The slowest read while typing went
from 91 to 28 ms at 100,000 and from 914 to 286 ms at a million (`budget
rev`, which a prefix of three letters still costs). Single reads, ms:

| Query | 100,000 | 1,000,000 |
|---|---|---|
| `budget` | 21.3 | 175.9 |
| `budget r` | 90.4 | 913.1 |
| `budget re` | 71.7 | 731.3 |
| `budget rev` | 28.2 | 286.9 |
| `r` | 84.9 | 844.7 |
| `re` | 66.2 | 660.5 |
| `b`, `k`, `f` | 24.5 to 26.6 | 200.2 to 222.0 |
| `from:a` | 11.9 | 180.9 |
| `subject:re` | 20.2 | 272.7 |

What this costs: a search that really is for a short last word shows
its results 600 ms after the last keystroke rather than 150 ms, plus the
same read (Enter skips the wait). At a million conversations every read
of the Inbox, short prefix or not, is still over 100 ms (`budget` 176
ms); that is the folder-scoped FTS5 read itself, not this change.

## Keeping the list's anchors across a change (2026-12-01, #660)

After #633 the slowest frame of a scroll at a million conversations
with no sync was still 110 ms: the refresh after the open conversation
is marked read. The refresh read for 0.3 ms, then the list read the page
on screen again (`MessageListView::reload_rows`) for 91 ms. Each store
connection keeps anchors into a list's order so that a deep page is
found without walking the order index from the top (#242), but any
change to the database dropped them all, so the page at row 500,000 was
found by walking 500,000 index entries. While a sync wrote, every commit
did the same to the next page the scroll read (120 ms at a million).

### What changed

An anchor is now a sort key (`latest_message_at`, `id`) and the number
of rows before it, the rows with a greater key. A page seeks to the key
and walks on from it. The key does not need a row of its own: when its
conversation goes, the rows from its place on are still the rows at or
below the key. Only the count goes stale, and a change says by how much:

- Migration **0049** adds `thread_list_changes`. Triggers on `threads`
  write one row for every conversation added, removed, moved to another
  mailbox, re-sorted (a new latest message), or changed in what a list
  filters on (unread, flagged, has attachments): its mailbox, latest
  message time and marks before and after, in the transaction that made
  the change, whichever connection or process wrote it. A conversation's
  other changes (its preview, its count of unread messages while it
  stays unread) write nothing. A mailbox added or removed, or its role,
  sort order or account changed, writes a row with no conversation,
  which drops every anchor. The table prunes itself to the last 65,536
  changes or so (one write in 1,024 deletes the older ones).
- When a connection's stamp (#242) shows a change, it reads the changes
  it has not applied and moves each anchor by the conversations that
  came into the list above it less those that left from above it. This
  works for the lists whose rows depend only on each conversation's own
  row: a folder, and the Unified views (each account's first mailbox
  with the role), with or without a filter. Flagged and Reminders also
  depend on a conversation's other copies and its reminder, so their
  anchors still go at any change.
- A connection drops its anchors, and the next deep page walks from the
  top as before, when more than 20,000 changes are waiting (applying
  them would cost more than the walk to the middle of a large mailbox)
  or when some of them have been pruned.
- New mail above a page moves the anchor that was at its row a few rows
  down. The page then walks back up from that anchor (`ORDER BY … ASC`
  from its key) when that is shorter than walking down from the anchor
  above it.

The window itself is unchanged: the page is still read again on the UI
thread in the change's own frame, so the change and the row it moved
show at once. Reading it off the UI thread (#635's pattern) was the
other option; with the anchors kept it costs about a page's read
anywhere in the list, so there is nothing left to move.

Rows stay right: `src/list_page_tests.rs` compares pages read this way
with the `OFFSET` query under random changes from this thread, another
connection and another thread, now including commits of more changes
than a connection applies; and pages read after a pruned change, or too
many changes, are checked the same way.

### Tests

Deterministic, in SQLite VM steps:

- `zmail-store/src/list_anchor_scale_tests.rs`: in an Inbox of 20,000
  conversations (anchors every 5 rows in the store's tests), the page of
  120 rows on screen is read, then a conversation on it is marked read,
  flagged, a conversation above it archived, or another thread commits
  fifty new conversations spread through the Inbox, and the page is read
  again, in a folder and the Unified Inbox. Before: 6,016 steps at row
  100 and 62,716 at row 19,000 in the folder (7,681 and 196,681 in the
  Unified Inbox). After: 5,751 to 6,575 at both rows (6,657 to 7,776).
  The same with the Unread filter, where marking a conversation above the
  page read moves it up a row: 12,786 and 110,895 before, 10,392 and
  10,478 after. The test requires the deep page to cost at most 1.5
  times the one near the top.
- `zmail-ui/src/view_tests/refresh.rs::a_change_reads_a_deep_page_again_without_walking_to_it`:
  the window on the same Inbox, scrolled to row 2,000 or 19,000, marks
  the open conversation read with Toggle Read. The UI thread ran 42,631
  and 93,608 steps before, 39,761 and 39,740 after. The row must show
  read before any task runs, and the cached page must be the rows the
  store has there.

### Numbers

`performance_budgets`, release, AMD Ryzen 5 3600, `main` (d52381a7)
against this change, three sizes back to back for each. Load average
1.9 to 5.6 before; 1.9 to 8.0 for the first run after, and 1.9 to 6.2
for a second with `ZMAIL_PERF_GATE=5` and `ZMAIL_PERF_ACTION_GATE=1`,
which passed at all three sizes. Times in ms; two values after are the
two runs:

| Measurement | Budget | 10k before | 10k after | 100k before | 100k after | 1M before | 1M after |
|---|---|---|---|---|---|---|---|
| Slowest scroll frame, no sync | 8.33 | 11.63 | 11.65, 11.59 | 14.25 | 12.00, 11.61 | 104.88 | **12.04, 12.20** |
| Slowest scroll frame, a sync writing | 8.33 | 13.29 | 13.46, 13.89 | 22.96 | 13.06, 13.63 | 119.84 | **23.91, 13.48** |
| Scrollbar jump, median | 16.67 | 4.43 | 4.48, 4.50 | 7.09 | 7.02, 7.09 | 11.41 | 11.11, 10.52 |
| Scrollbar jump, max | 16.67 | 6.24 | 6.25, 6.22 | 8.37 | 8.80, 8.52 | 13.11 | 12.38, 11.43 |
| Mark read, median | 100 | 3.20 | 3.23, 3.25 | 4.09 | 5.05, 4.14 | 3.75 | 3.74, 3.90 |
| Flag, median | 100 | 2.81 | 2.85, 2.87 | 3.65 | 4.25, 3.73 | 3.29 | 3.37, 3.34 |
| Archive, median | 100 | 4.54 | 4.20, 4.33 | 4.49 | 4.88, 4.35 | 4.89 | 4.93, 4.81 |
| Sync write of 1,024 messages (its own thread), median | none | 183.1 | 191.2, 190.1 | 181.6 | 206.2, 193.0 | 213.1 | 225.6, 225.5 |

The slowest frame at a million is now what it is at 10,000: drawing,
not the store. The scrollbar drag is unchanged and inside its 60 Hz
budget at every size. The triggers add a few per cent to a sync's
writes (one small row for each conversation it files), on the sync's
own thread.

The worst frame of the scroll with no sync is now gated in CI, like the
periodic refresh's, at five times the frame budget (41.7 ms), at 100,000
and at a million. The frames while a sync writes are still reported
only: they also draw the new mail, and CI's runners are slower.

## Taking mail out of the address history (2026-12-02, #629)

After #624 three writes still rebuilt the address history (recipient
autocomplete) from every message of the account, holding the store's
write lock while they did: a conversation deleted for good, one moved
into or out of Spam (both marked the history stale, and the next sync
write rebuilt it), and a Proton event that removes mail (which rebuilt
it at once). A full snapshot, which IMAP and JMAP syncs write, rebuilt
it too whenever mail changed. At a million messages each of those held
the lock for 7 to 8.6 s, and a change made in the window meanwhile
waited for it on the UI thread.

### What changed

- The history's counts are sums, so they move by the message rows a
  write adds and takes away. Its last use and display name are maxima,
  which taking a row away can lower, so migration **0050** adds
  `address_history_times`: for each address, how many of its uses there
  are at each time (to the second, as the history writes it) under each
  name. Each address a write touches reads its newest use and newest
  name back through that table's primary key, two index steps whatever
  the mirror holds. The history stays exactly what the rebuild gives.
- Every write hands what it added and took away to the history: a
  delete for good and a move into or out of Spam in the window
  (`follow_local_changes`, which never rebuilds on the UI thread), a
  Proton delta's removed messages and mailboxes, and a full snapshot's
  pruned conversations and removed mailboxes (`apply_mirror_changes`).
  The two triggers that marked the history stale on a delete and on a
  junk move are gone.
- A delta that removes mail no longer counts the threads of the
  mailboxes it touched; their counters move by the threads it emptied
  or changed in whether they have unread messages.
- What still rebuilds: the first sync write after a change to the
  account's own addresses, after a send that stopped without being sent,
  after the account moves to another server, or after a write found a
  use the history never counted. The migration marks every account
  stale, so the first sync write after the upgrade rebuilds once and
  fills the new table. The rebuild now writes only the rows of
  `address_history_times` that differ.
- Every store connection waits 30 s for the write lock (#627): the
  plaintext store opened to encrypt it set 5 s of its own, and now goes
  through the same constructor.

### Tests

- `merge::incremental_tests::taking_mail_away_costs_the_same_in_a_small_and_a_large_mirror`
  counts SQLite VM steps in Proton-shaped mirrors of 2,048 and 32,768
  messages: a delete for good from the Trash, a move into Spam and one
  out (each with the stretch written after it), and a delta of one
  message deleted on the server. The larger may take at most a quarter
  more. After: 1,059,050 against 1,061,796 steps for the delete, and
  1,475 against 1,475 for the delta. Rebuilding on each of them, as
  before, takes 1.9 to 2.7 million steps in the smaller mirror and 12.5
  to 13.2 million in the larger, and the test checks that too.
- `any_sequence_of_writes_matches_counting_and_rebuilding_every_time`
  now compares the history, and `address_history_times`, with a store
  that rebuilds after every write after each step, the user's deletes
  and Spam moves included (they used to be checked only after the next
  sync), and requires no rebuild but those a change of the account's
  addresses asks for.
- `connection::tests::every_store_connection_waits_as_long_for_the_write_lock`
  checks the timeout of the store's connections, and that no other code
  in the crate opens one.

### Numbers

`cargo bench -p zmail-store --bench backfill` with
`ZMAIL_BACKFILL_SIZES=10000,100000,1000000`, release, AMD Ryzen 5 3600,
Rust 1.98.1, the same bench (with this change's new table) on `main`
(bfb9b171) and on this branch, one after the other. Load average 5.5
falling to 2.8 for the run on `main` (a build had just finished), 5.2
falling to 1.8 for the branch. Times in ms; for the window's changes,
the change itself, then the address history phase and the whole of the
stretch written after it:

| Mirror | Write | before | after |
|---|---|---|---|
| 10,000 | delete for good from the Trash: the change / its next stretch | 1.3 / 212 (history 82) | 1.4 / 179 (history 12) |
| 100,000 | the same | 1.5 / 876 (history 664) | 1.4 / 268 (history 19) |
| 1,000,000 | the same | 1.5 / 7,404 (history 7,219) | 1.6 / 285 (history 38) |
| 1,000,000 | move into Spam: the change / its next stretch | 1.6 / 7,462 | 1.8 / 326 |
| 1,000,000 | move out of Spam: the change / its next stretch | 1.7 / 7,528 | 1.9 / 329 |
| 10,000 | `apply_mail_delta`, one message deleted on the server | 125 | 2.7 |
| 100,000 | the same | 775 | 3.4 |
| 1,000,000 | the same | 8,632 | 3.2 |
| 10,000 | `replace_account_snapshot`, the whole mirror and one new message | 1,676 (history 110) | 1,549 (history 0.5) |
| 10,000 | a stretch after an address is added (still rebuilds) | 254 | 319 |
| 100,000 | the same | 885 | 1,124 |
| 1,000,000 | the same | 7,341 | 9,882 |
| 10,000 | `merge_account_snapshot`, a stretch of 1,024 new messages | 190 | 207 |
| 100,000 | the same | 219 | 280 |
| 1,000,000 | the same | 202 | 294 |
| 1,000,000 | `apply_mail_delta`, 1,024 messages new to the mirror | 202 | 314 |
| 1,000,000 | `apply_mail_delta`, 1,024 messages held, unchanged | 210 | 207 |

The writes that took mail away held the lock for 7.4 to 8.6 s at a
million messages and now hold it for about a third of a second, of
which the change is under 4 ms; what is left is the stretch itself.
The window's change pays for its own share (under 2 ms here). A full
snapshot no longer rebuilds (110 ms at 10,000 messages, about 0.65 s at
100,000 and 7 s at a million before, on every IMAP or JMAP sync that
changed mail).

### What it costs

- **Every write that adds mail records its uses**: one more row written
  for each address of each new message row, in a table keyed by
  address, so a stretch dirties about one more page per address it
  touches. A stretch of 1,024 new messages costs about 60 ms more at
  100,000 messages and 90 ms more at a million (the address history
  phase 7 to 48 ms, the commit 70 to 135 ms), and the backfill of a
  large account takes that much longer per stretch.
- **The rebuild that is left is slower**: 9.6 s at a million against
  7.2 s, as it groups the messages by time too and reads the new table
  to compare. It runs once per account after the upgrade (writing every
  row of the new table, about 13 s at a million), then only after a
  change to the account's addresses, a send that stopped without being
  sent, or a move to another server. The failed send is the one a user
  can meet without changing settings; it is not changed here (see the
  next section).
- **Disk**: one row per address, time and name, so about one per
  message row the history counts (some 2 million at a million
  messages), each the address, the time, the name and a count.

## A send that stops without being sent (2026-12-02, #629)

The last address history rebuild a user could meet without changing
settings: a send that stopped without being sent (it failed, was put
back for a retry, or was interrupted) marked the history stale, and the
next sync write rebuilt it from every message of the account, about
10 s at a million messages, holding the write lock that window changes
wait for on the UI thread.

### Why the history was marked stale

A mirrored message with the Message-ID of a draft this device is
sending or has sent counts nothing in the history (#205): the outbox
counts the send itself once it is made, and the Sent copy that syncs
back is the same message. While a draft is sending, a copy can already
have synced (a JMAP server keeps it in Sent before submitting, or an
earlier attempt reached the server). When the send stops without being
sent, that copy counts again, so the history had to add it back, and it
had no way to find it short of reading every message: `messages` has no
index on `message_id_header`, and that column sits after the bodies in
each row. The retry that starts sending again had the opposite problem
and did nothing, so a copy that synced between attempts stayed counted
while the rebuild would leave it out (the property test below finds
that drift as soon as it has an outbox).

### What changed

- Migration **0051** adds `draft_copies`: each message row whose
  Message-ID is that of a draft not yet sent, kept as the row is written
  (a trigger on `messages`, which finds the draft through a new index on
  `drafts(message_id_header)`; syncs never write `drafts`) and as its
  headers are read again. A row goes with its message (foreign key) or
  its draft, and a draft's rows go once it is sent, as its copies never
  count again. The table is empty unless a send is in flight or stopped.
- The outbox reads its draft before changing its state and follows the
  change after (`DraftSend`): stopping adds the copies' uses back,
  through `follow_local_changes` as the window's changes do, and a retry
  starting takes them away. Junk copies count for nothing either way.
  The cost follows the draft's copies, not the mirror.
- A draft that already had a Message-ID and was not sent at the upgrade
  has no copies kept, so for it the old behaviour stays: a change marks
  the history stale. The migration reads only `drafts`.
- The sync writes each message row with a statement prepared once per
  connection, not once per message. That one used to compile the
  `messages` triggers for every row; with the new trigger it would have
  cost a stretch of 1,024 messages about 12 to 25 ms more. Now the
  stretch is about 20 ms cheaper than before.

### Tests

- `merge::incremental_tests::a_send_that_stops_costs_the_same_in_a_small_and_a_large_mirror`
  counts SQLite VM steps in Proton-shaped mirrors of 2,048 and 32,768
  messages, with a send whose Sent copy synced while it was sending: the
  send failing, and its retry starting, each with the stretch written
  after it. The larger may take at most a quarter more: 1,105,181
  against 1,102,138 steps for the failure, 1,098,215 against 1,102,652
  for the retry. Rebuilding instead, as before, takes 1.7 to 2.0 million
  steps in the smaller mirror and 9.3 to 9.7 million in the larger, and
  the test checks that too.
- `any_sequence_of_writes_matches_counting_and_rebuilding_every_time`
  now has an outbox: drafts are queued and claimed, fail, are retried
  later, interrupted and put back, resumed and sent, while their copies
  reach the server and are moved, deleted and listed again like any
  other mail. After every step the history matches a store that
  rebuilds after every write, and no step rebuilds. Across the seeds 33
  sends stop or start again with a copy in the mirror. Leaving out the
  retry's adjustment, or marking the history stale as before, fails it.
- `address_history` tests: the copy of a failed send counts at once and
  its retry takes it away again without a rebuild; a send put back or
  interrupted counts its copy, and a copy in Spam counts for nothing; a
  draft from before the upgrade still marks the history stale; and
  `draft_copies` follows inserts, a changed Message-ID, removal and the
  send being made, with the draft lookup going through the index.

### Numbers

`cargo bench -p zmail-store --bench backfill` with
`ZMAIL_BACKFILL_SIZES=10000,100000,1000000`, release, AMD Ryzen 5 3600,
Rust 1.98.1, the same bench (with this change's new rows) on `main`
(2603e7ee) and on this branch, one after the other. Load average 4.2
falling to 2.0 for the run on `main`, 2.0 to 2.2 for the branch (other
work on the machine). Times in ms; for the outbox's changes, the change
itself, then the whole of the stretch written after it, with its address
history phase:

| Mirror | Write | before | after |
|---|---|---|---|
| 10,000 | a send that stopped without being sent, its copy synced: the change / its next stretch | 0.25 / 361 (history 155) | 0.48 / 192 (history 13) |
| 100,000 | the same | 0.25 / 1,176 (history 900) | 0.72 / 256 (history 18) |
| 1,000,000 | the same | 0.25 / 10,214 (history 9,934) | 0.60 / 272 (history 39) |
| 1,000,000 | the same send retried and claimed again: the change / its next stretch | 2.6 / 800 | 3.3 / 261 |
| 10,000 | `merge_account_snapshot`, a stretch of 1,024 new messages | 206 (compare and write 95) | 186 (74) |
| 100,000 | the same | 278 (96) | 258 (78) |
| 1,000,000 | the same | 360 (106) | 345 (85) |
| 1,000,000 | `apply_mail_delta`, 1,024 messages new to the mirror | 319 (103) | 291 (77) |
| 1,000,000 | `apply_mail_delta`, 1,024 messages held, unchanged | 206 | 207 |
| 1,000,000 | a stretch after an address is added (still rebuilds) | 10,387 | 10,595 |

The write after a failed send held the lock for about 10 s at a million
messages and now holds it for what any stretch does; the failure itself
takes under a millisecond. The retry's stretch on `main` (800 ms) was
one slow sample; the retry did no history work there.

### What it costs

- **Every message a sync writes runs the trigger**: a lookup of its
  Message-ID in the new `drafts` index, which holds one entry per draft
  ever sent from this device and is nearly always a miss. Measured with
  the statement prepared once, it adds 1 to 2 ms to a stretch of 1,024
  messages (about 2,300 message rows), which the statement no longer
  being prepared for every row more than pays for.
- **A send that stops or starts again** reads its copies through
  `draft_copies` and adjusts their addresses: under 4 ms here.
- **Disk**: the `drafts` index, about one entry of a Message-ID per
  message sent from this device; `draft_copies` holds rows only while a
  send has not been made. No index on `messages`: one on
  `message_id_header` would have been another entry for every message
  row a sync writes, and building it at the upgrade would read every
  message's bodies.

## A full snapshot in short transactions (2026-12-02, #629)

IMAP and JMAP syncs write the whole mailbox listing with
`replace_account_snapshot`, and it was one transaction: the store's
write lock was held for the whole of it, about 4 s at 100,000
conversations for a sync that found nothing new and 42 s at a million,
while a change made in the window (mark read, archive) waited for it on
the UI thread. Past the 30 s busy timeout the change failed with
"database is locked".

### What changed

- **Short transactions** (`crates/zmail-store/src/merge/snapshot.rs`).
  The snapshot is planned in a read transaction, which takes no lock:
  the stored threads of each listed mailbox, matched to the snapshot's
  by remote thread id. Then the identities and mailboxes are written in
  one small transaction, the threads are compared and written chunk by
  chunk, then the planned threads the snapshot does not hold are
  removed, then the mailboxes it does not list, their threads first.
- **How long a transaction runs.** While no connection of the process
  has waited for the lock in the last 2 s, a transaction aims at 250 ms,
  commit included, and takes no more rows than the last ones committed
  in 100 ms. After a wait it aims at 16 ms, a 60 Hz frame, for 2 s, as
  the user is busy. The rows are set from how long the last
  transactions took (32 to 100,000), as a thread rewritten costs far
  more than one compared, and more in a larger mirror. Long
  transactions keep commits few: a commit writes every page its
  transaction changed, and at a million conversations a first sync in
  16 ms transactions spent 210 of its 266 s committing.
- **Consistent between transactions.** Each one moves its mailboxes'
  counters by the threads it added, removed or changed in whether they
  are unread, adjusts the address history by the rows it wrote and
  removed (the incremental history of #706 made this possible), and
  re-indexes its threads for search; the list-anchor triggers of 0049
  see each row as it is written. Additions come before removals, so a
  conversation the server moved between two mailboxes is briefly in
  both, never in neither.
- **Stopping part way.** A sync that fails or is quit part way leaves a
  consistent mirror with some of the snapshot applied and nothing
  removed. The next sync writes its snapshot again: what is already
  written compares equal, and the removals are planned again from what
  is stored then.
- **Other writers between transactions.** The queued write-backs and
  identities are read again in every transaction, so a conversation the
  user marks read meanwhile keeps its state. A conversation that was in
  a mailbox when the snapshot began and is gone from it when its turn
  comes was moved or deleted by the user: it is not written back. Only
  the threads planned at the start are removed, and only from the
  mailbox they were in, so one the user moved in meanwhile stays. The
  next sync, after the write-back, brings it up to date. The server
  settings are checked in every transaction (#469).
- **Letting the window in.** SQLite's lock is not fair, and its busy
  timeout tried again after 1, 2, 5, 10 ... then every 100 ms, so a
  writer committing and beginning again at once kept it. Every store
  connection now polls for the lock every millisecond (still giving up
  after 30 s) and counts its waits; a snapshot transaction that sees a
  wait commits at the next thread, however long it was meant to run,
  and the next one begins only once the waiting connection has had the
  lock. That works within the process (the window and the sync share
  it). A second process, such as a terminal UI open beside the window,
  cannot be seen waiting: after every transaction the snapshot pauses
  2 ms, two of its polls, so it gets the lock after one transaction.
- **Checkpoints off the lock.** The snapshot's connection checkpoints
  the write-ahead log itself after a commit, so a transaction's time is
  its lock's alone: at 1,000 frames, as SQLite would, before letting a
  waiting change in, so the change's commit has none to make, and
  otherwise at 8,000, as a checkpoint copies each page once however
  many transactions changed it. When changes come between nearly every
  transaction the log cannot start again from its beginning; at 32,000
  frames the checkpoint then takes the lock without waiting for it, so
  the log starts again.
- **Cheaper comparisons.** Each stored thread and its messages are read
  once per comparison instead of three times, and every statement of the
  merge is prepared once per connection (each connection keeps 64, up
  from SQLite's 16). That is most of why a sync that finds nothing new
  is four times faster.

### Tests

- `incremental_tests::any_sequence_of_writes_matches_counting_and_rebuilding_every_time`
  writes every full snapshot in transactions of five rows, and compares
  the whole store (mailboxes and counters, threads, messages with their
  read and flag state, queued write-backs, the address history) after
  every step with a store that writes each snapshot in one transaction.
  Half of the snapshots are first stopped after a random number of
  transactions and then written again whole, as the next sync does.
  Every other store test also writes its snapshots five rows at a time.
- `merge::snapshot::tests::a_change_made_between_transactions_stands`:
  over random sessions, the user marks read, moves or deletes a
  conversation between two random transactions of a full snapshot.
  After every transaction the counters are the threads counted and the
  history is what a rebuild gives. The result is that of the snapshot
  then the change, or the change then the snapshot, each in one
  transaction, except that a conversation moved or deleted before the
  snapshot reached it keeps what it held and is where the user put it;
  after the next sync every store is the same. Across the seeds, 56
  changes, 53 of them made during the snapshot, 3 of them a conversation
  that kept what it held.
- `the_largest_transaction_of_a_snapshot_does_not_grow_with_the_mirror`
  counts SQLite VM steps of the largest write transaction in mirrors of
  400 and 6,400 conversations (the first sync, nothing new, a fifth
  changed): at most 9,866, 1,647 and 9,811 steps in the smaller and
  13,257, 1,647 and 11,106 in the larger, with 60 rows a transaction.
  The search index merges a little more for each level a larger index
  has (9,866, 10,555, 13,257 and 20,226 steps for the first sync of
  400, 1,600, 6,400 and 25,600), so the bound is 1.5 times. In
  one transaction, as before, the larger mirror takes about 15 times the
  steps (297,055 against 4,517,020 for the first sync), which the test
  checks too.
- `a_window_change_does_not_wait_for_the_whole_snapshot`: a change made
  between two transactions is saved before the snapshot goes on, and
  one made in the middle of a transaction ends it early and is saved
  before the next, with well over a hundred to go.
- `connection::tests` check that every store connection polls for the
  lock (and gives up after 30 s).

### Numbers

`cargo bench -p zmail-store --bench snapshot` (new, `benches/README.md`)
with `ZMAIL_SNAPSHOT_SIZES=100000,1000000`, release, AMD Ryzen 5 3600,
Rust 1.98.1, encrypted store on disk. `main` is 143f36b7. The machine
is shared with other work: load average 2.6 to 5.5 for the branch's
final runs (19:37 to 19:58), 2.7 to 3.2 for `main`; a run of the first
version below at a load average of 15 took a third longer. The mirror
is IMAP-shaped (headers and previews, an Inbox, Archive and Sent, one
conversation in five of two to four messages, 2,000 correspondents);
a million conversations are 1.4 million messages. Times in ms.

The write alone (`ZMAIL_SNAPSHOT_CHANGE_MS=0`): `main` (one
transaction), the first version of this change (16 ms transactions
throughout) and this one, with its transactions, the longest of them
and how much of it was its commit:

| Conversations | snapshot | `main` | 16 ms throughout | now | transactions | longest (commit) |
|---|---|---|---|---|---|---|
| 100,000 | first sync | 8,251 | 20,683 | 8,165 | 27 | 455 (151) |
| 100,000 | nothing new | 4,100 | 858 | 836 | 6 | 222 (0.05) |
| 100,000 | 1% read changed, 0.1% gone, 0.1% new | 4,986 | 1,635 | 1,484 | 9 | 347 (98) |
| 1,000,000 | first sync | 89,199 | 266,375 | 152,899 | 595 | 346 (281) |
| 1,000,000 | nothing new | 41,750 | 9,410 | 9,448 | 37 | 250 (0.06) |
| 1,000,000 | 1% read changed, 0.1% gone, 0.1% new | 51,320 | 18,328 | 17,028 | 54 | 453 (97) |

How long a change took while the snapshot was written, longest / 99th
percentile / median, for a change from the window (another thread of
the process) every 3 s, so that most find the snapshot in its long
transactions; every 10 ms, so that it is in its short ones throughout;
and every 10 ms from another process. On `main` a change waited for the
whole write, and past 30 s failed with "database is locked" (1,000,000
conversations: two failed in the first sync, one in each other).

| Conversations | snapshot | `main` | window, every 3 s | window, every 10 ms | another process, every 10 ms |
|---|---|---|---|---|---|
| 100,000 | first sync | 7,634 | 139 / 139 / 66 | 90 / 43 / 10 | 560 / 359 / 0.5 |
| 100,000 | nothing new | 4,133 | 1.4 / 1.4 / 1.4 | 3.5 / 3.5 / 1.8 | 220 / 220 / 0.6 |
| 100,000 | 1% read changed, 0.1% gone, 0.1% new | 4,833 | 1.4 / 1.4 / 1.4 | 166 / 32 / 1.9 | 479 / 479 / 0.6 |
| 1,000,000 | first sync | failed after 30 s | 159 / 159 / 68 | 365 / 57 / 10 | 537 / 292 / 0.6 |
| 1,000,000 | nothing new | failed after 30 s | 1.9 / 1.9 / 1.8 | 13 / 2.2 / 1.8 | 359 / 249 / 0.6 |
| 1,000,000 | 1% read changed, 0.1% gone, 0.1% new | failed after 30 s | 60 / 60 / 13 | 167 / 31 / 3.9 | 584 / 388 / 0.6 |

With the window changing something every 10 ms the snapshot stays in
16 ms transactions and takes as long as the first version (the first
sync of a million conversations 452 s, nothing new 14.6 s); every 3 s
it is in long transactions most of the time (207 s and 10.4 s).

### What it costs

- **The first sync of a million conversations writes for 1.7 times as
  long** (153 s against 89 s); at 100,000 it is as long as before (8.2
  s against 8.3 s). Rows land on different pages of the address
  history (keyed by address) and the indexes in each transaction, so
  even 250 ms transactions write many more pages in all than one did:
  of the 153 s, 60 s is commits and 42 s checkpoints, against 9 s of
  commit on `main`. While the user keeps changing things it takes as
  long as with 16 ms transactions throughout (452 s), as latency comes
  first. That is once per account (and after a move to another
  server); the IMAP download of a million headers takes far longer.
- **A first change after a quiet spell waits for a commit**: the
  transaction it ends early commits what it had written, up to about
  100 ms of commit as the last ones went, so the change waits 60 to 70
  ms in the median and up to 160 ms here; the changes after it, within
  2 s, wait for 16 ms transactions.
- **Another process waits for one transaction**: up to 584 ms here,
  250 to 480 ms at the 99th percentile. Its commit may also make a
  checkpoint the snapshot has left for later (up to 8,000 frames).
- **Where the long transactions come from**: their commit (281 of 346
  ms in the longest of the first sync at a million), not the work
  before it, and not checkpoints, which run outside the transactions
  (the ones that take the lock to have the log start again were none
  or few, though one took 215 to 358 ms when changes came every 10 ms).
  Not the search index's merges either: with the search index not
  updated at all the longest commits were as long (200 ms of 230), and
  turning off its automatic merging made them longer. They are the
  commit writing its pages, and the disk under it, which this machine
  shares; the pace cannot foresee one.
- **Partial writes are visible.** A conversation the server moved is
  for a moment in both mailboxes (Unified views can show it twice); a
  sync that stops part way leaves the mirror part updated until the
  next sync. A conversation the user moves or deletes during the write
  keeps what it held until the next sync.
- **Busy polling**: a connection waiting for the lock wakes every
  millisecond instead of backing off to every 100 ms; for a stuck lock
  that is 30,000 wake-ups before it gives up.

### What is left

- **A rebuild of the address history** still runs in one transaction:
  after a change to the account's own addresses, a move to another
  server, or the one-off fill after #706's upgrade (9.6 s at a million
  messages). Moving to another server also removes the old mirror in
  one transaction.
- **Proton writes** (a stretch of 1,024 messages, about 0.2 to 0.3 s;
  an event batch) are still one transaction each.
- **The window still writes on the UI thread** (part 3): a change waits
  for the transaction in progress to commit, and a large change of its
  own (500 conversations into Spam, about a second) holds the lock
  itself.

## Window changes off the UI thread (2026-12-02, #629)

A change made in the window (mark read or unread, flag, archive, move,
delete, Spam, snooze, a reminder, a batch over a selection, and their
undo) was written on the UI thread. It waited there for the store's
write lock while a sync held it (up to about 0.16 s since #711), and a
delete for good or a Spam move adjusts the address history, about 1.5
to 2 ms a conversation at a million conversations, so moving a
select-all of 500 to Spam held the window for about a second. Now the
UI thread writes nothing: the change shows in the frame it is made in,
and a background writer writes it after, in order.

### What changed

- **A background writer** (`crates/zmail-ui/src/mail_actions.rs`). The
  window's `MailActions` queues each conversation change as a job; one
  background task at a time drains the queue, running each job with the
  undo stack, so jobs run one at a time in the order they were made and
  the others queued do not hold the executor's threads. The undo stack
  lives with the writer: an Undo pressed before the change it undoes has
  been written is queued after it and undoes it, and the toast's Undo
  undoes its own change only if it is still the latest when its turn
  comes. A job's `MailEvent`s (the toast, the refresh) are emitted when
  it lands, and jobs land in the order they were queued.
- **Shown at once** (`crates/zmail-ui/src/mail_actions/pending.rs`).
  When a change is queued, the window reads each conversation's place
  and marks (one read by id, `thread_marks`) and works out how the
  change leaves it: the account's archive, trash, Snoozed or Inbox
  mailbox, as the store decides, or gone for a delete from the trash.
  The shell applies that at once: the mailboxes' and the list's counts,
  the sidebar's Flagged count, the list's cached rows (a row that leaves
  the list goes, the selection moves to the next row), the open
  conversation in the reader, the search results and the multi-row
  selection. The list keeps its cached page with the new counts, so it
  reads nothing again.
- **No flash of the old state.** Until a change lands, every read from
  the store is patched with the changes still queued: a refresh on the
  UI thread (opening a folder), a page of rows read as the list scrolls
  (it reads as many rows more as the changes take out, so the page is
  still full), a filtered count, the open conversation, the selection's
  marks and search results. A background read (the periodic refresh,
  the sidebar's counts) that was started before a change was queued, or
  during which part of one was saved, is dropped, and the store is read
  again in the background once the queue has landed, for what the
  changes did beyond what the window showed (a conversation moved into
  the list shown, the Reminders view).
- **Failure.** A job that fails lands with its error: the store is read
  again on the UI thread, which shows what was saved before the failure
  (the conversations before the one that failed stand, as one at a time
  would have), the selection goes back to the conversation if the user
  has not moved it, and the error banner shows the error, as before.
- **Quitting** writes whatever is still queued before the app exits,
  after the job running: the `on_app_quit` callback writes them itself,
  on the UI thread, before the app's 200 ms wait for its quit tasks
  begins. Closing the window does not cancel
  the writer's task. A process killed outright loses the jobs queued and
  not yet written, a few milliseconds' worth.
- **Batches in short transactions** (`ThreadBatch::spent`,
  `crates/zmail-store/src/thread_changes.rs`). A change to many
  conversations was written 200 to a transaction; a Spam move of 200 at
  a million conversations held a sync up for about 400 ms. A
  transaction now also ends after about 50 ms, or at the next
  conversation once another connection of the process (a sync) has
  begun to wait for the lock, as #711's snapshot does, and the waiting
  connection has the lock before the next transaction begins. Between
  transactions nobody waited for, the writer pauses 2 ms so a terminal
  UI beside the window gets in. The terminal UI writes through the same
  `zmail-actions` code, so its batches are paced the same way.
- **Draft and outbox changes** (autosave, Send Later, Undo Send, retry)
  are still written on the UI thread, through a second `zmail-actions`
  service, so they never wait for a conversation change.

### Tests

- `view_tests/writes.rs::every_change_is_written_off_the_ui_thread`:
  Toggle Read, Toggle Flag, Archive, Delete and a move to Spam in an
  Inbox of 1,000 conversations. Each shows in the list and the reader
  before any task runs, the UI thread commits no transaction
  (`count_commits_on_this_thread`, new), the background does, and the
  store has the change after. The UI thread ran 107, 107, 371, 456 and
  309 VM steps.
- `a_batch_of_500_into_spam_is_written_off_the_ui_thread`: the first
  500 of an Inbox of 1,000 and of 10,000 selected and moved to Spam.
  The 500 leave the list before any task runs, the UI thread commits
  nothing and runs 54,884 and 54,857 VM steps at the two sizes (the
  selection's marks were read again from the store, 14,000 and 86,000
  steps, until the selection was taken from the change), and the writer
  commits in 5 transactions.
- `changes_land_in_the_order_they_were_made`: Toggle Flag twice, then
  Archive and Undo, all before any task runs: the second toggle sees
  the first (the flag is off again), the Undo undoes the archive, and
  the store and the undo stack end as one at a time would leave them.
- `a_change_whose_write_fails_is_taken_back`: a sync removes the
  Archive after the user archived and before the write; the archive
  fails, the conversation is listed and open again and the error shows.
- `a_refresh_before_the_write_lands_does_not_show_the_old_state`: a
  periodic refresh whose read began before an archive, and a refresh on
  the UI thread after it; after every task until the archive lands, the
  list and the counts show it archived.
- `quitting_writes_the_changes_still_queued`: an archive and a flag
  queued, then the app quits before any task runs: the store has both.
- `a_sync_writing_while_a_batch_waits_keeps_both`: a sync writes new
  mail while an archive of the whole selection waits; both stand.
- `zmail-actions`'
  `a_sync_waiting_in_the_middle_of_a_batch_has_the_lock_at_the_next_conversation`:
  a sync that begins to wait during a batch's transaction writes between
  conversations 50 and 51; without the early commit it wrote after 200.
- `mail_actions::pending::tests` check the patching itself, and
  `view_tests/refresh.rs` the existing measures: Toggle Flag now runs
  106 VM steps on the UI thread at 1,000 and 20,000 conversations (3,388
  before), and marking read deep in the list 107 (it was 39,766; the test
  now stores every body, as the flag test does, so a body download's
  refresh no longer lands inside it).

### Numbers

`performance_budgets`, release, AMD Ryzen 5 3600, Rust 1.98.1. `main`
is f3f0123f (0.65.6) with this change's measurement added (the Spam
mailbox and the batch). The machine is shared: load average 5.2 to 4.4
for `main` at 100,000 and 3.2 to 3.8 at a million, 3.4 to 2.6 and 2.6
to 2.2 for this change, which also passed `ZMAIL_PERF_GATE=5` and
`ZMAIL_PERF_ACTION_GATE=1` at both sizes. Medians (max for the scroll
and the refresh frame), in ms; the UI thread's time is the action's
handler and the foreground tasks after it, frames included:

| Measurement | Budget | 100,000 before | 100,000 after | 1,000,000 before | 1,000,000 after |
|---|---|---|---|---|---|
| Mark read (UI thread) | 100 | 5.10 | 3.84 | 3.79 | 3.98 |
| Flag (UI thread) | 100 | 4.37 | 3.75 | 3.38 | 3.77 |
| Archive (UI thread) | 100 | 5.02 | 4.56 | 4.97 | 4.97 |
| The write and the reads after them (background thread) | none | 2.97 | 6.35 | 24.45 | 29.79 |
| Move 500 selected to Spam (UI thread) | 100 | 213.24 | 11.18 | 462.27 | 30.13 |
| Its write and the reads after it (background thread) | none | 2.96 | 188.07 | 33.76 | 367.51 |
| Slowest scroll frame, no sync (gated, 41.7) | 8.33 | 12.60 | 11.11 | 13.28 | 11.37 |
| Slowest frame a periodic refresh lands in, no sync | 8.33 | 4.05 | 11.11 | 4.35 | 11.37 |

The batch's 500 Spam moves took 188 ms at 100,000 and 368 ms at a
million on the writer, in transactions of about 50 ms; on `main` the UI thread
did them (a frame of 213 and 462 ms). At a million its UI thread still
reads the conversations' marks (500 by id) and a page of 550 rows to
find the row that takes the selection's place, about 30 ms: within the
budget, and the same at any size of mailbox (the view test above). The
other changes' UI thread was already a few milliseconds and stays so;
what it no longer does is wait for the lock (up to 160 ms behind a
sync's transaction since #711, and behind the batch's own write before
this change).

The frame a periodic refresh lands in now counts one more refresh: the
read after the open conversation is marked read during the scroll,
which used to be the scroll's slowest frame on the UI thread and now
lands as a background read (the same 11 ms frame, moved from one row to
the other). The first version of this change looked up the open
conversation's row for every change, which when the list was scrolled
away from it read the start of the mailbox for it (37 ms at 100,000,
53 ms at a million in that frame); a change now looks it up only when
it takes the open conversation out of the list.

Everything else is within the noise of these runs.

### What it costs

- **A change's write is later.** It lands a moment after the frame
  (milliseconds, or as long as the sync's transaction it waits for), and
  the toast with Undo shows when it lands.
- **The work after a change moved, it did not go**: the background row
  holds the write and the reads after it, about twice what it was.
- **Gaps in what shows at once**, filled when the change lands: a
  conversation moved into the list shown (an undo, a move from a search
  result into the folder shown) appears then; the Reminders view's
  counts and a Has attachments filter's count move then; the Unified
  views take every mailbox with the role, and Flagged every flagged copy,
  where the store lists one copy of a conversation filed in several
  mailboxes; and rows read for a page deep in the list while a change
  waits are off by the conversations it removed above that page.
- **Reads while a change waits** are patched with it: a read that
  overlaps the moment a part of the change is saved may count it twice
  for a frame, until the read after it lands.

### What is left

- **Draft and outbox changes** (autosave, creating and discarding a
  draft, Send Later, Undo Send, retry, forgetting a recipient's keys)
  and **settings writes** (preferences, sender warnings, remote-content
  choices, templates, identities and accounts) are still written on the
  UI thread, and can wait for a sync's transaction.
- **The terminal UI** writes on its own thread through `zmail-actions`,
  waiting for the lock as before; its batches are now paced. Writing off
  its thread would need a writer thread of its own and the same patching
  of what its screens read.
- **One long transaction**: an address-history rebuild (9.6 s at a
  million, after a change to the account's own addresses or a server
  move) and removing the old mirror on a server move. The window no
  longer waits for them, but its writes land after them.

## Sent mail, outbox names and Message-IDs read again (2026-12-03, #709)

Three loose ends of the incremental address history (#706, #708).

- **Sync cost and mail sent from this device.** For every message row a
  write adds or takes away, the history asks whether its Message-ID is
  one this device sent (`SENT_FROM_HERE`): the outbox counts those sends,
  so their copies in the mirror count nothing. Before #708 that question
  read every draft of the account through `idx_drafts_account_updated`,
  so each sync write cost more with every message ever sent from the
  device. #708's index on `drafts(message_id_header)` was expected to
  turn it into a lookup, but that was checked only in a standalone
  SQLite, not measured in the store.
- **Outbox display names.** A send from the outbox wrote the name the
  user gave a recipient over the history's display name, where it stayed
  until a sync next touched that address; a rebuild put the mirror's
  newest name back. Which name the user saw depended on what had
  happened since.
- **Message-IDs read again.** When a message's headers are read again (a
  body fetched, or a JMAP account's headers read for mail stored before
  Zmail kept them) and its Message-ID changes, it can become, or stop
  being, a copy of a send from here. `draft_copies` followed that, the
  history did not.

### What changed

- The probe is a plain lookup (`SENT_FROM_HERE_PROBE`): the drafts with
  that Message-ID, then the account and state. Its plan is pinned by a
  test, and the planner already took the index for the old form too, so
  #708's index is what fixed the cost; this change measures it and keeps
  it.
- The name shown for an address is the newest named use, whether that is
  a message in the mirror or a send from the outbox, and of two equally
  new the greater, as the mirror's own uses are chosen (`shown_name`).
  The outbox counts a send in place of its Sent copy, which the mirror
  leaves out (#205), so the name the user typed is a use like the copy's
  would be: a rebuild here, or on another device that counts the copy as
  ordinary mail, gives the same name. Migration **0052** keeps the
  outbox's newest name and its time apart (`outbox_display_name`,
  `outbox_named_at`); the sync's upsert, the rebuild and the outbox all
  apply the same rule. A name the outbox gave before the upgrade (a row
  sent to from the outbox whose name is not the mirror's newest) is kept
  as the outbox's, as of its last send; the migration reads only rows
  sent to from this device, and leaves stale accounts to their rebuild.
  It marks nothing stale, so no account rebuilds for it.
- Writing a message's headers reads the row first and, only when its
  Message-ID changes, takes the row as it was away from the history and
  adds the row as it is, through `follow_local_changes` (never a rebuild;
  `MessageIdChange`). `set_message_headers` now writes in one
  transaction, as `hydrate_message_body` already did.

### Tests

- `the_sent_from_here_probe_looks_the_message_id_up_in_the_index`:
  `EXPLAIN QUERY PLAN` of the probe searches `idx_drafts_message_id` and
  never scans `drafts` or uses `idx_drafts_account_updated`, in a new
  store and with 5,000 sent drafts after `ANALYZE`.
- `the_outbox_name_and_the_mirrors_are_the_newer_of_the_two_as_a_rebuild_gives`:
  a named send, an unnamed one, newer mail under another name, a write
  that does not touch the address and that mail deleted, each shown as a
  rebuild gives it. It fails with the outbox writing its name as before.
  `the_upgrade_keeps_a_name_the_outbox_gave_as_the_outboxs` runs the
  migration's update on rows made as before.
- `a_message_id_read_again_moves_its_message_into_or_out_of_the_sent_from_here`:
  a Sent copy listed without headers counts, stops counting once its
  headers name a send from here, and counts again under another
  Message-ID, through both header writes, without a rebuild or a stale
  mark.
- `any_sequence_of_writes_matches_counting_and_rebuilding_every_time`:
  the outbox's drafts now give names (or none), recorded at a time that
  moves twelve hours with each write through the mirror's dates and past
  them, so either side wins; one write in about twelve reads a message's
  headers again under one of the outbox's Message-IDs, another or none,
  half of them with its body. After every step the history also matches
  a rebuild of the store itself. Across the seeds 21 header reads move a
  message into or out of the outbox's Message-IDs; 51 step ends show an
  outbox name and 107 a newer mirror name for an address the outbox
  named. Leaving out the Message-ID follow-up, or writing the outbox's
  name as before, fails it.

### Numbers

`cargo bench -p zmail-store --bench backfill` with
`ZMAIL_BACKFILL_SIZES=100000` and `ZMAIL_BACKFILL_SENT_DRAFTS=0,1000,10000`
(new: at the largest size, the account sends that many drafts from the
outbox, to fifty people, and three stretches of 1,024 new messages are
merged at each count), release, AMD Ryzen 5 3600, Rust 1.98.1, the same
bench on the commit before #708 (2603e7ee), on `main` (f5959eab) and on
this branch, one after the other. Load average 3.5 falling to 1.7 over
the three runs. Medians of three stretches, in ms; the address history
phase, then the whole stretch:

| Drafts sent from this device | before #708 | `main` | this branch |
|---|---|---|---|
| 0 | 18.6 / 279 | 17.9 / 218 | 17.7 / 211 |
| 1,000 | 464 / 732 | 19.0 / 234 | 18.9 / 227 |
| 10,000 | 4,998 / 5,249 | 22.5 / 214 | 21.9 / 214 |

| | before #708 | `main` | this branch |
|---|---|---|---|
| `record_outbox_sent`, with 10,000 sent (median) | 0.26 | 0.28 | 0.28 |
| a stretch of 1,024 new messages, no drafts sent (median) | 278 | 219 | 216 |

Before #708 the history phase grew by about 0.5 ms per draft sent: a
user who had sent 10,000 messages from Zmail paid 5 s of write lock on
every stretch of new mail. With the index it grows by about 4 ms
between none and 10,000 (one index step a message row, a little deeper
as the index grows), within the noise of the stretch. Recording a send
costs the same with the outbox name kept apart.

### What it costs

- **Disk**: two columns on `address_history`, empty except for
  addresses sent to from this device with a name.
- **A send** reads each recipient's newest mirror name through the
  primary key of `address_history_times` (one step a recipient).
- **A header write** reads its row (by id) before writing; only a
  changed Message-ID adjusts the history, which then costs what any
  write of one message row costs.

## The query planner's statistics (2026-12-03, #650)

#628's slowdown came from SQLite choosing a walk of every conversation
for the Reminders count, because the store had no `ANALYZE` statistics;
#630 pinned that query's join order. #650 asked for both of the
follow-ups (decided 2026-11-30): gather the statistics, and test every
folder's count and first page for a plan that grows with the mailbox,
with and without them. Gathering them showed the second was needed
first: with statistics SQLite chose worse plans for several of the
queries the window runs most.

### What changed

- **Statistics are gathered** (`LocalStore::optimize`,
  `crates/zmail-store/src/planner_statistics.rs`), by the process that
  holds the sync lock, on a thread of its own, which quitting does not
  wait for: a minute after it starts (or takes the sync over), then every
  hour, and again a minute later when another connection held the write
  lock
  (`crates/zmail-sync/src/maintenance.rs`; the window and the terminal UI
  start it). `PRAGMA optimize = 0x10003` lists the tables that need it
  (an index with no statistics, or a tenfold change in size since), empty
  tables are left out, and each index is analysed in a write transaction
  of its own, never waiting for the lock and letting a writer that waited
  in between. Most runs find nothing to do.
- **Not on close.** SQLite's advice for connections that stay open as
  long as the app is `PRAGMA optimize` when they start and every so
  often, not on close. A store's connections are kept per thread
  (`connection.rs`) and close only when the app quits, on whichever
  thread held them, the UI thread among them, where the work would hold
  up quitting; a short-lived command (`zmail-app sync`) does not run it.
- **Counts, not samples.** `PRAGMA analysis_limit = 1000000` for the
  run: the counts in `sqlite_stat1` are exact up to a million rows an
  index, and no `sqlite_stat4` samples are gathered. With samples (a plain
  `ANALYZE`) the first run took 3.0 s rather than 2.5 s at a million
  conversations, and SQLite prepares a statement again whenever it binds a
  value it has samples for: moving 200 conversations to Spam ran 5% more
  VM steps, and the 500 of the performance runs took 245 ms rather than
  192 at 100,000. A small limit is no cheaper and its counts are wrong
  where it matters: at 400 (SQLite suggests 100 to 1,000) it put 401
  conversations in each mailbox of a store where a million share one, and
  the planner then walked the whole Inbox to find 500 selected
  conversations by id: 215 ms on the UI thread rather than 27.
- **The plans the window depends on are named**, so they are the same
  with statistics, without them, and with statistics that are out of
  date:
  - a folder's or a Unified view's count, first page and deep pages
    (and the walk that finds a deep page's anchor, #660) read
    `idx_threads_mailbox_order`, and Flagged (the view and the filter)
    `idx_threads_flagged` (`threads_source` in `lib.rs`);
  - Flagged's lookup of a conversation's other copies reads
    `idx_threads_flagged_conversation`, then each copy's mailbox, in that
    order (`CROSS JOIN`); with statistics it read every mailbox for each
    flagged conversation, about twice the steps;
  - the Reminders view reads each reminder's account's mailboxes by
    `idx_mailboxes_account_sort`; with statistics it read every mailbox
    in the store for each reminder;
  - a multi-row selection's marks (`thread_marks`) and "does the folder
    list this conversation" read the conversations by id (`NOT
    INDEXED`): without statistics the marks of 500 conversations walked
    the folder, 166,043 steps in a 20,000-conversation Archive;
  - a search in one folder walks the folder newest first
    (`idx_threads_mailbox_order`), as SQLite chose without statistics.
    With them it looked up every match of the full-text index and sorted
    them: cheaper for a rare word, but the prefixes the field searches
    while the user types match thousands, and a keystroke's results took
    a median of 141 ms rather than 18 at 100,000 conversations and 1.5 s
    rather than 175 ms at a million. Wider searches are left to the
    planner, which statistics only helped (`is:flagged` in one account,
    116,944 VM steps to 2,891).
- Two first pages that grew with the mailbox before any statistics now
  read their index in order: the Flagged filter in a folder walked the
  folder for its few flagged conversations, and the Unread and Has
  attachments filters in a Unified view read and sorted the folders
  through `idx_threads_mailbox_remote`.

### Tests

- `virtual_folder_scale_tests` (new): a small and a large store of two
  accounts with the same folders, the Inbox four times larger in the
  large one, the Archive twenty, Snoozed, Drafts, Spam and Trash the
  same; 3,360 and 28,960 conversations. For each of one account's Inbox
  and Drafts, the seven Unified views, Flagged and Reminders, under each
  filter (All, Unread, Flagged, Has attachments): the count must cost a
  few VM steps per conversation it has to read (at most 40, 300 for
  Reminders) and as many in both stores, give or take half again; the
  first page, "does it list this conversation" and the marks of 500
  selected conversations must cost the same in both. Once without
  statistics and once with them, as the app gathers them. Every count is
  checked against the same filter read with no index. On `main` it fails
  without statistics on 11 rows (the Flagged filter's first page in a
  folder, the Unread and Has attachments first pages and the marks in the
  Unified views) and with them on 25 (among them every count of
  Snoozed, Drafts, Junk and Trash, which scanned the store).
- `statistics_make_no_search_dearer` (new): 40 searches (a rare word, a
  common one, `from:`, `is:unread`, `has:attachment`, `is:flagged`) in a
  folder, the Unified Inbox, Flagged, one account and every account, in
  the large store, without statistics and then with them: none may cost
  more than a fifth more. On `main` the three common-word searches in a
  folder cost 2.2 times as much.
- The scale tests of #628, #633, #660, #187, #478, #629 and #711
  (`follow_ups_scale_tests`, `flagged_scale_tests`,
  `list_anchor_scale_tests`, `write_back_scale_tests`,
  `merge/incremental_tests` and `merge/snapshot_tests`) now measure with
  statistics too: on the same stores after the first measurement where
  they only read, and in mirrors seeded again where they write.
  `counting_flagged_takes_a_few_steps_per_flagged_conversation` failed
  with statistics (49 steps a flagged conversation, against 40 allowed)
  until the copy lookup's join order was named.
- `planner_statistics::tests`: the first run analyses the tables and
  gathers exact counts and no samples, the next finds nothing to do, a
  table that grows tenfold is analysed again, and a run while another
  connection holds the write lock returns at once, leaving the work to
  the next. `maintenance::tests`: the sync service gathers them in the
  background; the sync lock test checks it is deferred to the holder.
- Also tried, not kept: every store test with statistics gathered after
  every snapshot and merge. Nothing failed but tests that count the
  steps of a write, whose count then included the analysis.

### Numbers

VM steps in the large store of `virtual_folder_scale_tests`: the
queries of `main` without statistics and with the app's, and this
change, which costs the same with or without them.

| Query | `main` | `main`, statistics | This change |
|---|---|---|---|
| Unified Snoozed count (20 conversations) | 356 | 231,987 | 356 |
| Unified Inbox count (4,000) | 34,870 | 258,541 | 34,870 |
| Flagged, first page | 4,818 | 148,813 | 4,740 |
| Unified Archive, Flagged filter, first page | 1,230 | 101,171 | 1,218 |
| One account's Inbox, Flagged filter, first page | 10,878 | 1,078 | 1,054 |
| Unified Inbox, Unread filter, first page | 31,177 | 10,551 | 4,741 |
| Unified Archive, Unread filter, first page | 143,499 | 4,181 | 4,630 |
| Marks of 500 selected in the Unified Archive | 166,043 | 13,019 | 13,013 |
| Reminders count (40 reminders) | 7,682 | 11,222 | 7,680 |
| Search "quarterly" in one account's Inbox | 146,530 | 321,290 | 146,751 |

`performance_budgets`, release, AMD Ryzen 5 3600, Rust 1.98.1. `main`
is a83193e8 (0.65.10) without statistics, this change with them
gathered after seeding, one after the other: 100,000 at load average 7.3
to 5.3 (the build had just finished), a million at 5.3 to 2.2. Medians,
in ms:

| Measurement | 100,000 `main` | 100,000 this change | 1,000,000 `main` | 1,000,000 this change |
|---|---|---|---|---|
| Gathering the statistics, the first run (every table) | none | 243.6 | none | 2,520.2 |
| Its longest write transaction (one index) | none | 49.8 | none | 647.8 |
| A run with nothing to do | none | 0.03 | none | 0.03 |
| Cold start to the first painted list | 62.5 | 63.5 | 176.6 | 192.9 |
| Open folder (the Inbox) | 10.8 | 12.1 | 11.0 | 11.0 |
| Mark read (UI thread) | 3.82 | 3.73 | 4.03 | 4.08 |
| The write and the reads after a change (background) | 6.24 | 6.17 | 29.17 | 29.21 |
| Move 500 selected to Spam (UI thread) | 10.67 | 11.37 | 27.43 | 13.14 |
| Its write and the reads after it (background) | 194.5 | 199.1 | 289.9 | 309.9 |
| Search keystroke, results | 17.2 | 18.9 | 173.2 | 174.0 |
| Periodic refresh's reads (background) | 3.96 | 3.94 | 26.89 | 26.31 |
| Sync write of 1,024 messages | 181.4 | 186.7 | 165.1 | 180.6 |

Moving 500 selected conversations to Spam at a million now reads their
marks by id rather than walking the Inbox (27 ms to 13 on the UI
thread). Its write is 7% slower at a million and 2% at 100,000 in these
runs, as it was with every kind of statistics tried; one run each, three
moves, so that is about the size of the noise here, and not looked into
further. The cold start at a million took 179 and 180 ms in two earlier
runs of this change with statistics (176.7 and 176.6 on `main`), and the
sync write differs by as much between two runs of `main` (183.6 and
165.1 ms). The rest is within the noise of these runs.

Earlier runs of this change before the plans were named, at a million:
with statistics gathered at `analysis_limit` 400 the search keystroke's
median was 1,514 ms (p95 4,568) and the 500-conversation move's UI
thread 215 ms.

### What it costs

- **Once per store, and after a tenfold change**: the first run reads
  every index, 0.24 s at 100,000 conversations and 2.5 s at a million
  (5.4 GB), on a background thread. The longest single index holds the
  write lock for 50 ms and 0.65 s: a sync, or a change the window's
  writer saves, that wants the lock then waits for it once.
- **Every hour**: a run that finds nothing to do, 0.03 ms.
- **Disk**: `sqlite_stat1`, a row an index.
- Statistics gathered later reach the connections already open at their
  next start (`ANALYZE` does not change the schema's version); the first
  run's do at once, as it creates `sqlite_stat1`.

### What is left

- A search in one folder still walks the folder for a rare word (41,011
  steps in a 2,000-conversation Inbox of the large store, against 1,892
  for the full-text index first); the prefixes typed before it
  cost more the other way. A plan by the word's frequency would need a
  query to ask it first.
- A search in a Unified view reads the views' folders whole to list
  their conversations (130,401 steps for a rare word in the large
  store's Unified Inbox), with or without statistics.
- The 7% on a 500-conversation Spam move's write at a million, if
  later runs keep showing it.
