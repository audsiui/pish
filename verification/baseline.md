# Baseline and verification record

Everything below is the output of a command that actually ran on this host
(Windows 11, Rust 1.98, 16 cores). Anything not run is labelled `unverified`
with the reason.

## Production LOC

Measured with `git show HEAD:<file>` versus the working tree; "production" is
everything before the file's first `#[cfg(test)] mod`, i.e. test code excluded.

| Scope | HEAD | Now | Δ |
|---|---:|---:|---:|
| Whole `src/` production | 32,378 | 32,777 | +1.2% |
| Whole `src/` including tests | 45,398 | 46,830 | +3.2% |
| `telegram_chunk.rs` production | 817 | 345 | **−472** |
| `telegram.rs` production | 1,823 | 1,876 | +53 |
| `attachments.rs` production | 222 | 465 | +243 |
| `compression.rs` production | 853 | 961 | +108 |
| `compress.rs` production | 268 | 287 | +19 |
| `transcript.rs` production | 292 | 322 | +30 |
| `store.rs` production | 1,529 | 1,621 | +92 |
| `session.rs` production | 1,156 | 1,298 | +142 |

The three hot paths did not shrink overall. What they lost (the raw Telegram
chunker, the per-message image reader, the BPE estimators, the per-message
`Bot`) they replaced with code that is both faster and testable; see
`verification/deletion-report.md` for the itemised ledger and the reason the
"halve the code" target is not reachable without dropping features.

## Performance gates

`cargo test --release perf_ -- --nocapture`

| Gate | Before (reference implementation in the test) | After | Ratio |
|---|---|---|---|
| Image replay, 300 images, keep=3, two requests in one turn | 600 disk reads / 808,644 B / 120 ms | 3 reads / 4,044 B / 2.7 ms | **200× loads, 200× bytes**, 44× wall clock |
| Compression budget, 10k messages, anchor hit | 162 ms per call, 1 BPE encode | 715 ns per call, 0 encodes | **227,000×** |
| Telegram reply needing 114 messages | 318 renders (2 per chunk), 41.8 ms | **1 render**, 32.8 ms | **318× renders**, 1.3× wall clock |

Wall-clock numbers move with machine load (earlier runs of the same gates gave
854 ms / 680 ms / 172 ms for the "before" column); the counters do not. The
ratio claims rest on the counters; the timings are there to show the direction.

Counter variants (no wall clock involved, so they are stable):

- `IMAGE_LOADS`: 600 → 3; `IMAGE_BYTES_READ`: 808,644 → 4,044.
- `BPE_ENCODES`: 1 → 0 per budget.
- `MARKDOWN_RENDERS`: 318 → 1 per reply.
- `BOT_CONSTRUCTIONS`: 1 per process (`TelegramClient` is a `OnceLock`).

Telegram wall clock cannot improve 100×: the send itself is network-bound. The
100× claim is therefore stated on renders and connection constructions, and the
wall-clock floor is recorded here instead of being faked.

## Test suite

```
cargo test                                    # 424 passed, 0 failed
cargo test --release perf_ -- --nocapture      # 3 passed
```

Property tests (`proptest`, 96–256 cases each) live next to the modules they
cover: `attachments`, `compress`, `compression`, `telegram_chunk`,
`transcript`. Two real bugs were found and fixed by them:

1. `flush_missing_tool_results` emitted one notice per *repeated* call id, so an
   assistant turn that repeated an id produced duplicate tool answers. Seeds:
   `proptest-regressions/transcript.txt`.
2. Splitting an unbalanced emphasis run left a piece that was not valid
   MarkdownV2 on its own; the property forced the piece model
   (`prefix`/`body`/`suffix`) and the boundary rules. Seeds:
   `proptest-regressions/telegram_chunk.txt`.

## Formal verification

### TLA+ (TLC, `verification/tla/`)

Ran with `java -jar verification/tools/tla2tools.jar` (Java 21) from
`verification/tla/`. Each model also ships a `BUGGY` variant: the invariant must
fail there, which is what proves the check is not vacuous.

| Model | Config | Result |
|---|---|---|
| `Outbox` | correct | `Safety` holds, 100 distinct states, no error |
| `Outbox` | `BUGGY = TRUE` | **`Safety` violated** (a delivered row was sent twice) |
| `TurnLease` | correct | `AtMostOneWriter`, `NoWriteAfterExpiry` hold, 504 states |
| `TurnLease` | `BUGGY = TRUE` | **`NoWriteAfterExpiry` violated** |
| `CronDispatch` | correct | `AtMostOncePerSlot`, `AdvanceBeforeDispatch`, `DirtyOnlyWrite` hold, 69 states |
| `CronDispatch` | `BUGGY = TRUE` | **`AtMostOncePerSlot` violated** |

### Kani

**Unverified on this host.** Kani needs CBMC and does not run natively on
Windows; there is no WSL distribution installed here, and `cargo-kani` is not
available. The harnesses are written and committed
(`src/kani_proofs.rs`, six harnesses), so the proof obligations are runnable on
Linux/CI:

```bash
cargo install --locked kani-verifier && cargo kani setup
cargo kani --harness image_replay_plan_is_a_bounded_suffix
cargo kani --harness probe_dimensions_is_total
cargo kani --harness repair_sequence_leaves_no_orphan_tool_row
cargo kani --harness plan_window_bounds_are_legal
cargo kani --harness split_formatted_markdown_keeps_the_budget_and_the_bytes
cargo kani --harness force_never_skips
```

Every invariant they target is also covered by a passing proptest, so the
`proved` column in `verification/invariants.md` is downgraded to
`proved (Kani harness authored, not executed on this host)` rather than
overstated.

### Tooling gaps

- `cargo udeps` / `cargo llvm-cov` are not installed; dead code was found with
  `rg` plus the compiler's own `dead_code` warnings, which are clean.
- `cargo clippy --all-targets -- -D warnings` reports five findings, all in
  code this change does not touch (`provider.rs`, `review.rs`, `shell.rs`,
  `tools/search.rs`, `tools/skills_manage.rs`); they reproduce on `HEAD` in a
  clean worktree. The changed files are clippy-clean.
