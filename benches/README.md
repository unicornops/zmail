# Store benchmark harness

`cargo bench -p zmail-store` runs the divan-based benchmarks in
`crates/zmail-store/benches/store.rs`. They are deliberately not part of
CI so the quality job stays fast; run them manually around store or
sync changes.

A second harness, `cargo bench -p zmail-store --bench backfill`
(`crates/zmail-store/benches/backfill.rs`), times one stretch of a
Proton account's older mail written into mirrors of 10,000, 100,000 and
(with `ZMAIL_BACKFILL_SIZES=10000,100000,1000000`) a million messages,
phase by phase, and prints Markdown tables. Its numbers and what they
showed (#478) are in [`docs/performance.md`](../docs/performance.md).

A third, `cargo bench -p zmail-store --bench search_index`
(`crates/zmail-store/benches/search_index.rs`), times live search's
store reads query by query in a 100,000-conversation Inbox (with
`ZMAIL_SEARCH_BENCH_SIZES=100000,1000000`, a million too), and typing
`budget review` a character at a time: keystroke to results as live
search ran before #670 (every pause read the whole text) and as it runs
now (a short last word waits for a longer pause). It prints the
machine's load average with each size. Its numbers are in
[`docs/performance.md`](../docs/performance.md) too.

A fourth, `cargo bench -p zmail-store --bench snapshot`
(`crates/zmail-store/benches/snapshot.rs`), writes the full snapshot an
IMAP or JMAP sync writes into IMAP-shaped mirrors of 10,000, 100,000 and
(with `ZMAIL_SNAPSHOT_SIZES=10000,100000,1000000`) a million
conversations: the first sync, a sync that finds nothing new, and one
that finds changes, while another thread makes a change every 10 ms as
the window does. It prints where the time goes, the write
transactions, the longest of them, and how long the window's changes
waited (#629). Its numbers are in
[`docs/performance.md`](../docs/performance.md).

## What is measured

- `snapshot_first_apply` — applying a snapshot to a fresh store (the
  full insert path, plus the FTS index rebuild).
- `snapshot_no_change_remerge` — re-applying the identical snapshot
  (the steady-state cost of every sync with no server changes).
- `list_threads_paging` — one 50-thread page read.
- `full_text_search` — one FTS5 query.
- `pending_op_queue` — listing and counting write-back queue rows.
- `large_mailbox_page`, `large_mailbox_refresh_counts`,
  `thread_view_stress` — the store side of the UI performance budgets
  over a 100k-thread Inbox (seeded once per run, which takes a few
  seconds). The budgets, the UI-level timings and their baseline are in
  [`docs/performance.md`](../docs/performance.md).

## Baseline (2026-10-07, 12-core Linux dev container, release profile)

After unchanged-thread skipping landed, measured medians:

| Benchmark | 100 threads | 1,000 threads | 5,000 threads |
|---|---|---|---|
| snapshot_first_apply (median) | 38.4 ms | 261 ms | 1.21 s |
| snapshot_no_change_remerge (median) | 25.4 ms | 24.2 ms | **120 ms** |
| list_threads_paging (median) | 642 µs | 641 µs | 644 µs |
| full_text_search (median) | 1.02 ms | 3.4 ms | 12.2 ms |
| pending_op_queue (median) | 1.62 ms | 1.63 ms | — |

For comparison, before skipping (the original 2026-10-07 baseline):

| Benchmark | 100 threads | 1,000 threads | 5,000 threads |
|---|---|---|---|
| snapshot_no_change_remerge (median) | 29.4 ms | 266 ms | 1.38 s |

## Findings

- Thread paging is flat with mailbox size; the index does its job.
- Search scales linearly with the indexed corpus, as expected for FTS5.
- **Unchanged-thread skipping (issue #60) cut the no-change re-merge by
  11.5x at 5,000 threads** (1.38 s to 120 ms) by comparing merged
  values against stored rows and skipping identical rewrites plus the
  search-index rebuild. The remaining ~120 ms is the per-thread
  comparison queries; batching them (one query per mailbox instead of
  per thread) is the next increment if steady-state syncs need to go
  lower.
