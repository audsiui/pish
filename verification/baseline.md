# Baseline and verification record

This file records the checks actually run on the current working tree
(Windows 11, Rust 1.98). Earlier hot-path refactor notes are kept in
`verification/deletion-report.md`; they describe that historical change, not
the current fix set.

## Commands run for the current working tree

| Command | Result |
|---|---|
| `cargo fmt --check` | passed |
| `cargo check --all-targets` | passed (only the future-incompat notice for `proc-macro-error2`) |
| `cargo test` | 693 passed, 0 failed |
| `cargo clippy --all-targets -- -D warnings` | passed |

## Regression tests added for this fix set

- Cron one-shot pause/resume after a manual run:
  `cron::jobs::tests::pausing_and_resuming_after_a_manual_run_keeps_the_one_shot_scheduled`.
- Broken stored schedule surfaces as `error` instead of `completed`:
  `cron::jobs::tests::normalize_reports_a_schedule_error_instead_of_completing`.
- Delivery-failure incidents dedupe separately from run failures:
  `cron::store::tests::delivery_failure_incidents_dedupe_separately_from_run_failures`.
- Telegram URL suffixes are stripped from network errors:
  `telegram::send_errors::tests::url_suffix_is_stripped_from_network_errors`.
- `skill_view` character paging and support-file patch limits:
  `tools::skills::tests::skill_view_pagination_slices_by_chars`,
  `tools::skills_manage::tests::patch_support_file_uses_the_byte_limit_not_the_skill_char_limit`.
- Bounded cron script pipe drain after the output cap:
  `cron::script::tests::open_descendant_pipe_does_not_hang_after_cap`.
- Telegram lagged boundaries drop corrupted buffers; helpers keep the body:
  `telegram::events::tests::lagged_boundaries_discard_the_dirty_buffer`,
  `telegram::events::tests::stripped_partial_markers_keep_the_body`.
- Zero-valued provider usage never becomes a persisted prompt anchor:
  `turn_loop::tests::zero_usage_response_does_not_persist_anchor`.
- Merging legacy image rows recomputes `image_count` from attachments:
  `transcript::tests::merged_user_rows_recompute_legacy_image_counts`.

## Formal verification

The TLA+ models (`verification/tla/`) and Kani harnesses
(`src/kani_proofs.rs`) remain in the repository. Kani requires CBMC and was not
run on this Windows host; no new formal proofs were claimed for this fix set.
The property tests that cover the same invariants live under
`src/transcript.rs`, `src/attachments.rs`, `src/compress.rs`,
`src/compression/properties.rs`, and `src/telegram/chunk.rs`.
