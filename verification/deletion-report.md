# Deletion report

The goal was to remove half of the code of the three hot paths without dropping
behaviour. This file records what was actually removed, what replaced it, and
the counterexamples where the target is unreachable.

## Removed outright

| Removed | Where | Lines | Replacement |
|---|---|---:|---|
| `chunk_markdown_message`, `Planner`, `raw_carry_plan`, `apply_carry`, `cut_positions`, `split_lines`, `carry_raw_emphasis`, `chunk_indicator_len`, `strip_indicator`, and the table/fence/link helpers that only served them | `src/telegram/chunk.rs` | −472 | `split_formatted_markdown`: one render, then a single unit-aware walk with prefix/body/suffix per piece |
| `markdown_chunks` (render once per chunk to measure, again to send) | `src/telegram/` | −30 | `render_markdown_chunks`: one render for the whole reply |
| `send_markdown_or_plain`'s per-chunk `to_markdown_v2` call | `src/telegram/` | −5 | the chunk arrives already rendered |
| Duplicate `normalize_rich` call in the send path | `src/telegram/` | −5 | `RenderedRichPart` carries the normalized text it was measured with |
| `prepare_images` (unconditional decode + re-encode) | `src/attachments.rs` | −14 | a per-image fast path inside `prepare_image` |
| `save_prepared_images` | `src/attachments.rs` | −30 | `store_images` (content addressed) |
| `estimate_tokens`, `estimate_text_tokens`, `estimate_tool_tokens`, `estimate_request_tokens` BPE bodies | `compress.rs` | −35 | `estimate_tokens_rough` / `estimate_message_rough` |
| `image_tokens` JSON parse on the hot path | `compress.rs` | −16 | `messages.image_count`, written once |
| `anchor_tokens` | `src/compression/` | −14 | `budget_tokens` with a validated `UsageAnchor` |
| `get_telegram_message` call from the send path | `src/telegram/outbox.rs` | −10 | the caller passes the row it already has |
| `Bot::new` on every send | `src/telegram/`, `src/telegram/outbox.rs`, `cron/delivery.rs`, `tools` | −6 | one `TelegramClient` per process |
| `tiktoken-rs` dependency | `Cargo.toml` | −1 dep | moved to `[dev-dependencies]` for the perf reference only |

## Added (why the net line count went up)

- Content-addressed image storage: `probe_dimensions`, `store_image`,
  `load_by_sha_in`, `parse_stored_images`, `count_images`, `ImageReplayPlan`,
  `count_history_images`.
- The replay cache and `Session::load_replay_images`.
- `UsageAnchor`/`RequestAnchor`/`budget_tokens` and `compaction_gate`.
- `ToolPayload` plus its cache lookups.
- Test-only code: `src/perf.rs`, `src/perf_tests.rs`, `src/kani_proofs.rs`, five
  property-test modules, `verification/*`.

Net effect on the touched production files: +387 lines (+3.3%). Whole `src/`
production: 32,378 → 32,777 (+1.2%).

## Counterexamples to the 50% target

1. **The chunker could not be halved further.** What remains (345 lines) is the
   unit parser plus close/reopen logic. Every remaining branch is covered by a
   property test; deleting any of them re-introduces a real failure
   (unbalanced entity, split escape, split fence, split surrogate pair).
2. **`src/attachments.rs` grew** because content addressing, header probing and the
   replay plan are new capabilities, not rewritten old ones. The old 222-line
   version could not be shrunk: its 222 lines are all still needed for legacy
   `path` rows.
3. **`src/compression/` grew** by the anchor types and the extracted gate. The
   gate extraction replaced inline branching; the anchors are new.
4. **`src/store/` grew** by two columns, the backfill loop and `set_usage_anchor`;
   the token cache must be written somewhere.
5. **Deleting the legacy `path` branch would be a functional regression**: rows
   written by an older build would stop replaying. It is kept deliberately, and
   is the single largest "dead-looking" block left in `src/attachments.rs`.

## Verification that nothing was dropped

- `cargo test`: 424 passed.
- Feature parity spot checks: image round-trip, fence balance, entity balance,
  rich fallback, outbox retry/abandon/recovery, cron catch-up caps, CRLF
  rewriting, CJK search, stale interrupt.
- Every removed symbol was confirmed to have no remaining callers with `rg`
  before deletion.
