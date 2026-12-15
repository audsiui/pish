# Bug ledger

Every known bug becomes a property test, a unit test, or a `proptest`
regression seed. A fix without a ledger row and a test is not a fix.

Status values: `tested` (a test exists and passes), `proved` (a Kani/TLA+ model
also covers it — see `verification/baseline.md` for what actually executed),
`counterexample` (the model found a violation; the reproduction is kept as the
regression seed), `not-a-bug` (searched the code: the claimed guard does not
exist).

| ID | Symptom | Source | Test | Status |
|---|---|---|---|---|
| B01 | A manual `/compact` must run even below the threshold | commit 364b4fb | `compression::tests::manual_compaction_bypasses_threshold`, `compression::properties::force_bypasses_every_gate` | tested |
| B02 | The Linux restart helper must run in its own `systemd-run` scope | commit b19fbe3 | `handoff::tests::restart_helper_runs_in_its_own_systemd_scope` | tested |
| B03 | A missing image attachment must not break history replay | `src/transcript.rs` | `transcript::tests::missing_attachments_degrade_to_text` | tested |
| B04 | An image path outside the session directory must be refused | `src/attachments.rs` | `attachments::tests::attachments_refuse_paths_outside_the_session_dir`, `attachments::properties::stored_images_round_trip` | tested |
| B05 | A missing tool result becomes a notice, never an orphan tool row | `src/transcript.rs` | `transcript::tests::missing_tool_results_are_synthesized`, `transcript::properties::repair_pairs_every_tool_result` | tested (Kani harness authored) |
| B06 | A summary that would grow the prompt must be refused | `src/compression/` | `compression::tests::would_grow_is_refused_without_db_change` | tested |
| B07 | Two ineffective summaries install a cooldown; `force` bypasses it | `src/compression/` | `compression::tests::ineffective_verdict_uses_real_prompt_tokens`, `compression::properties::gates_skip_in_order`, `compression::properties::two_ineffective_summaries_arm_one_probe` | tested |
| B08 | A Telegram message must stay within 4096 UTF-16 units | `src/telegram/chunk.rs` | `telegram::chunk::properties::chunks_fit_the_ceiling`, `telegram::tests::render_markdown_chunks_stays_under_the_ceiling_in_one_render` | tested (Kani harness authored) |
| B09 | Splitting must close and reopen entities and fences | `src/telegram/chunk.rs` | `telegram::chunk::properties::bodies_are_preserved_verbatim`, `telegram::chunk::tests::split_does_not_land_inside_a_fence` | tested |
| B10 | A CJK reply must not use rich messages unless allowed | `src/telegram/` | `telegram::tests::rich_delivery_is_gated_for_cjk_and_details_math` | tested |
| B11 | A delivered outbox row must never be resent; a claim is exclusive | `src/telegram/outbox.rs` | `telegram::outbox::tests::telegram_outbox_claims_a_row_exactly_once` | tested (TLA+ `Outbox`) |
| B12 | A one-shot cron job stops dispatching after its repeat count | `src/cron/jobs/mod.rs` | `cron::jobs::tests::pause_resume_update_and_repeat`, `cron::jobs::tests::mark_job_run_tracks_streaks_and_completion` | tested |
| B13 | Catch-up after downtime is capped, not burst | `cron/scheduler.rs` | `cron::scheduler::tests::missed_booking_and_one_shot_grace`, `cron::scheduler::tests::interval_missed_count_matches_slots` | tested (TLA+ `CronDispatch`) |
| B14 | The same `submission_id` never creates a second turn | `src/session/` | `store::tests::admission_queue_is_idempotent_and_survives_recovery` | tested |
| B15 | `/stop` with a stale turn id must not kill the new turn | `src/session/` | `session::tests::interrupt_stale_turn_does_not_cancel_current` | tested |
| B16 | CJK search uses trigram/LIKE and keeps results in one session | `src/store/` | `store::tests::chinese_search_uses_trigram_and_like` | tested |
| B17 | `write_file` preserves CRLF and rewrites line endings consistently | `src/tools/fs.rs` | `tools::fs::tests::align_line_endings_only_changes_mismatched_content`, `tools::fs::tests::patch_matches_crlf_needle_in_lf_file` | tested |
| B18 | A binary file must be refused by `read_file` | `src/tools/fs.rs` | `tools::fs::tests::binary_content_is_refused_for_read` | tested |
| B21 | `retry after Ns` parsing must not panic on Unicode text before the keyword | `src/turn_loop/retry.rs` | `turn_loop::retry::tests::retry_after_parser_handles_unicode_before_keyword` | tested |
| B22 | Skill support-file paths must reject Windows prefix/root forms and symlinked parents | `src/tools/skills_manage.rs` | `tools::skills_manage::tests::support_file_rejects_windows_prefix_and_root_forms`, `tools::skills_manage::tests::support_file_rejects_symlinked_parent_dir` | tested |
| B23 | Search result paging must not mix the previous file's context rows into the next file | `src/tools/search.rs` | `tools::search::tests::content_offset_does_not_leak_previous_file_context` | tested |
| B24 | A forced compaction retry must reload images for the rebuilt request | `src/turn_loop/driver.rs` | `turn_loop::tests::forced_compaction_retry_reloads_replayed_images` | tested |
| B25 | Provider `retry-after` must not overflow or park a cron job indefinitely | `src/cron/retry.rs` | `cron::retry::tests::retry_ladder_and_quota_hold` | tested |
| B26 | Cron `repeat` must reject values beyond `u32` instead of truncating | `src/cron/jobs/lifecycle.rs` | `cron::jobs::tests::repeat_beyond_u32_is_rejected` | tested |
| B27 | Streamed tool-call fragments with an absurd index must be ignored | `src/provider/types.rs` | `provider::types::tests::absurd_tool_call_index_is_ignored` | tested |

## Bugs found by this work

| ID | Symptom | Found by | Test |
|---|---|---|---|
| B19 | An assistant turn that repeats one tool-call id produced one notice per repetition, i.e. duplicate tool answers in the API request | `transcript::properties::repair_pairs_every_tool_result` | fixed in `flush_missing_tool_results`; seeds in `proptest-regressions/transcript.txt` |
| B20 | A reply split inside an unbalanced emphasis run produced a piece that was not valid MarkdownV2 on its own | `telegram::chunk::properties` | fixed by the piece model (close on the piece, reopen on the next); seeds in `proptest-regressions/telegram/chunk.txt` |

## Ledger rule

A new fix lands with its row and test in the same change. `proptest` seeds under
`proptest-regressions/` are checked in, so a regression re-runs before any new
case is generated.
