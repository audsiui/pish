# Invariants

Every `assert!`, `bail!`, and "must/never/always" contract in the changed code
maps to a row here. States: `proved` (TLA+/Kani), `tested` (proptest or a unit
test), `counterexample` (a model found a violation; the reproduction is kept).

Kani does not run on this host (no CBMC, no WSL — see
`verification/baseline.md`). Harnesses are committed in `src/kani_proofs.rs`;
rows marked "Kani: authored" are tested by proptest today and become `proved`
once that command runs on Linux/CI.

| ID | Invariant | Method | Result |
|---|---|---|---|
| INV-TRANSCRIPT-1 | `repair_sequence` is idempotent | `transcript::properties::repair_is_idempotent` | tested |
| INV-TRANSCRIPT-2 | Every assistant tool call has a paired tool row or notice; no orphan tool row; no duplicate answer | `transcript::properties::repair_pairs_every_tool_result`; Kani `repair_sequence_leaves_no_orphan_tool_row` | tested (Kani: authored) |
| INV-TRANSCRIPT-3 | Replay bytes are deterministic and no system row appears mid-transcript | `transcript::properties::rebuild_is_deterministic` | tested |
| INV-COMP-1 | `plan_window` bounds are legal and the tail never starts inside a tool group | `compress::properties::plan_window_bounds_are_legal`; Kani `plan_window_bounds_are_legal` | tested (Kani: authored) |
| INV-COMP-2 | A compaction archives a complete range and leaves the active history intact | `compression::tests::prune_archives_original_and_updates_fts`, `compression::tests::current_request_is_restated_after_mid_turn_split` | tested |
| INV-COMP-3 | `after_tokens <= before_tokens`, else the compaction is refused | `compression::tests::would_grow_is_refused_without_db_change`, `compression::properties::compaction_never_grows_the_prompt` | tested |
| INV-ANCHOR-1 | A valid anchor ⇒ budget = prompt + completion + delta, and never below the provider count | `compress::properties::anchor_budget_is_the_delta` | tested |
| INV-ANCHOR-2 | An invalid or stale anchor ⇒ full rough sum (never an under-count) | `compress::properties::invalid_anchor_uses_the_full_sum` | tested |
| INV-ANCHOR-3 | Any prompt mutation before the anchor position clears it | `session::set_system_prompt`, `compression::maybe_compress`, `maybe_prune`, `record_compaction_usage` all call `clear_usage_anchor`; `compress::properties::budget_is_monotonic` | tested |
| INV-IMAGE-1 | 300 images with keep=3 ⇒ exactly 3 image parts, 297 markers, ≤3 loads | `transcript::tests::a_long_history_replays_only_the_newest_images`, `perf_tests::perf_image_replay_reads_only_the_window` | tested |
| INV-IMAGE-2 | sha256 round-trips; missing/corrupt/escaping paths degrade to a marker, never panic | `attachments::properties::stored_images_round_trip`, `attachments::properties::non_hex_hashes_are_refused`, `attachments::tests::load_by_sha_rejects_corrupted_bytes`; Kani `probe_dimensions_is_total` | tested (Kani: authored) |
| INV-IMAGE-3 | The replay window is a bounded suffix and advances in whole batches | `attachments::properties::replay_plan_is_a_bounded_suffix`; Kani `image_replay_plan_is_a_bounded_suffix` | tested (Kani: authored) |
| INV-IMAGE-4 | Content addressing: deleting one message never invalidates another's image | `attachments::tests::attachments_save_and_load_round_trip` | tested |
| INV-TG-1 | Every piece is ≤ max UTF-16 units unless one atomic unit alone is not | `telegram_chunk::properties::chunks_fit_the_ceiling`; Kani `split_formatted_markdown_keeps_the_budget_and_the_bytes` | tested (Kani: authored) |
| INV-TG-2 | The piece bodies concatenate back to the rendered reply exactly; every piece balances its entities and fences | `telegram_chunk::properties::bodies_are_preserved_verbatim` | tested |
| INV-TG-3 | One reply is rendered once; one `TelegramClient` per process | `telegram::tests::render_markdown_chunks_stays_under_the_ceiling_in_one_render`, `perf_tests::perf_telegram_renders_once_per_reply` | tested |
| INV-OUT-1 | At most one sender per outbox row | TLA+ `Outbox` (`AtMostOneSender`, correct config); `telegram_outbox::tests::telegram_outbox_claims_a_row_exactly_once` | proved |
| INV-OUT-2 | A delivered row is never resent; attempts are monotonic; terminal states are final | TLA+ `Outbox` (`NoResendDelivered`); the `BUGGY` config violates it, so the check is not vacuous | proved |
| INV-CRON-1 | An empty tick writes no `jobs.json`; a batch advance writes at most once | TLA+ `CronDispatch` (`DirtyOnlyWrite`); `cron::scheduler::tests::interval_missed_count_matches_slots` | proved |
| INV-CRON-2 | One due slot dispatches at most once; a one-shot claim is exclusive | TLA+ `CronDispatch` (`AtMostOncePerSlot`; the `BUGGY` config violates it) | proved |
| INV-QUEUE-1 | `submission_id` is idempotent and survives a restart | `store::tests::admission_queue_is_idempotent_and_survives_recovery` | tested |
| INV-SEARCH-1 | The session filter lives in SQL; CJK queries use the trigram route | `store::tests::chinese_search_uses_trigram_and_like` | tested |

## Counterexamples to invariants as originally stated

1. **`strip_mdv2(join(chunks)) == strip_mdv2(formatted)` is false and cannot be
   made true.** When a cut lands inside an `_italic_` run, the closing `_` of one
   piece and the reopening `_` of the next become adjacent (`__`), and
   `strip_markdown_v2`'s word-boundary rule deliberately keeps `__` literal. The
   messages themselves are valid — each piece is parsed independently by
   Telegram — so the real invariant is on the piece *bodies* (INV-TG-2), which is
   checked as exact byte equality. The same applies to fences: closing a fence
   on its own line necessarily adds one newline, so the reader-visible text is
   compared with whitespace collapsed (`telegram_markdown::plain_squash`).
2. **`plan_window` cannot promise an orphan-free tail for malformed input.** A
   history with a tool row whose assistant turn is missing has no legal tail
   window. The property generator therefore only feeds well-formed histories
   (a tool result directly follows its request), which is what the store
   produces.

## Not an invariant

- `#[allow(clippy::await_holding_lock)]` in `perf_tests`: a deliberate test
  serialization, not a production contract.
- `MIN_SPLIT_BUDGET`: a guard against degenerate budgets, not a correctness
  claim.
