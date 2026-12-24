//! Release-mode performance gates.
//!
//! Each gate measures the shape of the work — how many disk reads, renders, or
//! encoder calls one request performs — and compares it with a reference
//! implementation of the pre-refactor algorithm kept here on purpose. Counters
//! live in [`crate::perf`]; the reference code is test-only, so none of it
//! ships.
//!
//! Release-only gates (ignored in debug test builds); run with
//! `cargo test --release perf_ -- --nocapture`.

use std::sync::Arc;
use std::time::Instant;

use crate::attachments::ImageReplayPlan;
use crate::compress::{estimate_message_rough, estimate_tokens_rough, message_tokens};
use crate::store::MessageRow;

/// Messages in the simulated long conversation.
const MESSAGES: usize = 10_000;

fn row(seq: i64, role: &str, content: &str) -> MessageRow {
    MessageRow {
        id: format!("m{seq}"),
        session_id: "s".into(),
        role: role.into(),
        content: content.into(),
        seq,
        rough_text_tokens: Some(estimate_message_rough(role, content, None) as i64),
        image_count: 0,
        ..MessageRow::default()
    }
}

/// The pre-refactor budget: one full BPE encode of the whole transcript per
/// request.
fn legacy_full_bpe(system_prompt: &str, history: &[Arc<MessageRow>]) -> usize {
    use tiktoken_rs::cl100k_base_singleton;
    let mut text = String::new();
    text.push_str(system_prompt);
    for message in history {
        text.push_str(&message.role);
        text.push('\n');
        text.push_str(&message.content);
        text.push('\n');
        if let Some(tool_calls) = &message.tool_calls {
            text.push_str(tool_calls);
            text.push('\n');
        }
    }
    crate::perf::bump_bpe_encode();
    cl100k_base_singleton()
        .encode_with_special_tokens(&text)
        .len()
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release-only performance gate")]
fn perf_compression_budget_is_a_delta() {
    let _perf = crate::perf::guard();
    let mut history = Vec::with_capacity(MESSAGES);
    for seq in 0..MESSAGES {
        let role = match seq % 3 {
            0 => "user",
            1 => "assistant",
            _ => "tool",
        };
        history.push(Arc::new(row(
            seq as i64 + 1,
            role,
            &format!("message {seq} about the deployment: {}", "x".repeat(120)),
        )));
    }
    let system_prompt = "system prompt";

    crate::perf::reset();
    let legacy_start = Instant::now();
    let legacy_tokens = legacy_full_bpe(system_prompt, &history);
    let legacy_elapsed = legacy_start.elapsed();
    let legacy = crate::perf::snapshot();

    let anchor = crate::compression::UsageAnchor {
        prompt_tokens: legacy_tokens as u64,
        completion_tokens: 200,
        base_len: history.len(),
        base_last_id: history.last().unwrap().id.clone(),
        base_last_seq: history.last().unwrap().seq,
        revision: crate::compression::ANCHOR_REVISION,
        system_prompt_hash: crate::compression::system_prompt_hash(system_prompt),
        tool_tokens: 1_000,
        hint_tokens: 0,
    };
    // One appended row: the steady state of a long conversation.
    let mut extended = history.clone();
    extended.push(Arc::new(row(MESSAGES as i64 + 1, "user", "next question")));

    crate::perf::reset();
    let new_start = Instant::now();
    let mut tokens = 0usize;
    for _ in 0..20 {
        tokens = crate::compression::budget_tokens(Some(&anchor), &extended, system_prompt, 1_000);
    }
    let new_elapsed = new_start.elapsed() / 20;
    let after = crate::perf::snapshot();

    println!(
        "compression budget: legacy {:?} | anchored {:?}; tokens {} vs {}; encodes {} vs {}",
        legacy_elapsed, new_elapsed, legacy_tokens, tokens, legacy.bpe_encodes, after.bpe_encodes
    );

    assert_eq!(legacy.bpe_encodes, 1);
    assert_eq!(after.bpe_encodes, 0, "the anchored budget encodes nothing");
    // The full estimate agrees with the plain rough sum, so the anchor can never
    // under-count relative to it.
    let full = crate::compression::budget_tokens(None, &extended, system_prompt, 1_000);
    let expected = estimate_tokens_rough(system_prompt)
        + extended
            .iter()
            .map(|message| message_tokens(message))
            .sum::<usize>()
        + 1_000;
    assert_eq!(full, expected);
    assert_eq!(
        tokens,
        legacy_tokens + 200 + message_tokens(extended.last().unwrap())
    );
    assert!(
        new_elapsed * 100 <= legacy_elapsed,
        "budget must be 100x faster: {new_elapsed:?} vs {legacy_elapsed:?}"
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release-only performance gate")]
fn perf_telegram_renders_once_per_reply() {
    let _perf = crate::perf::guard();
    use crate::telegram::markdown::to_markdown_v2;

    let reply = format!(
        "# 标题\n\n{}\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\n{}\n```\n\n{}",
        "一段包含中文、**粗体**、*斜体*、`code` 和 [链接](https://example.com) 的正文。\n"
            .repeat(6_000),
        "let x = 1;\n".repeat(9_000),
        "- item\n".repeat(3_000),
    );

    crate::perf::reset();
    let legacy_start = Instant::now();
    let legacy_chunks = crate::telegram::chunk::split_formatted_markdown(&reply, 3_000);
    for chunk in &legacy_chunks {
        let _ = to_markdown_v2(chunk);
        let _ = to_markdown_v2(chunk);
    }
    let legacy_elapsed = legacy_start.elapsed();
    let legacy = crate::perf::snapshot();

    crate::perf::reset();
    let new_start = Instant::now();
    let formatted = to_markdown_v2(&reply);
    let chunks = crate::telegram::chunk::split_formatted_markdown(&formatted, 4_096);
    let new_elapsed = new_start.elapsed();
    let after = crate::perf::snapshot();

    println!(
        "telegram render: legacy {} renders / {:?} | new {} render / {:?} into {} chunks",
        legacy.markdown_renders,
        legacy_elapsed,
        after.markdown_renders,
        new_elapsed,
        chunks.len()
    );

    assert_eq!(after.markdown_renders, 1, "one render for the whole reply");
    assert!(
        chunks.len() >= 100,
        "the fixture must need ~100 messages: {}",
        chunks.len()
    );
    assert!(
        legacy.markdown_renders >= 100 * after.markdown_renders,
        "renders must drop 100x: {} vs {}",
        legacy.markdown_renders,
        after.markdown_renders
    );
    for chunk in &chunks {
        assert!(crate::telegram::chunk::utf16_len(chunk) <= 4_096);
    }
    // Every chunk is still valid and nothing is lost.
    let plain = crate::telegram::markdown::plain_squash(
        &chunks
            .iter()
            .map(|chunk| crate::telegram::markdown::plain_text(chunk))
            .collect::<String>(),
    );
    assert_eq!(
        plain,
        crate::telegram::markdown::plain_squash(&crate::telegram::markdown::plain_text(&formatted))
    );
}

fn tool_history(rounds: usize) -> Vec<Arc<MessageRow>> {
    let mut rows = Vec::with_capacity(rounds * 5);
    for round in 0..rounds {
        rows.push(Arc::new(row(
            rows.len() as i64 + 1,
            "user",
            &format!("question {round}"),
        )));
        let calls = serde_json::json!([
            {"id": format!("c{round}-a"), "name": "read_file", "arguments": "{\"path\":\"a\"}"},
            {"id": format!("c{round}-b"), "name": "grep", "arguments": "{\"pattern\":\"x\"}"}
        ]);
        let mut assistant = row(rows.len() as i64 + 1, "assistant", "");
        assistant.tool_calls = Some(serde_json::to_string(&calls).unwrap());
        rows.push(Arc::new(assistant));
        let mut first_tool = row(rows.len() as i64 + 1, "tool", "file body");
        first_tool.tool_call_id = Some(format!("c{round}-a"));
        rows.push(Arc::new(first_tool));
        let mut second_tool = row(rows.len() as i64 + 1, "tool", "grep hits");
        second_tool.tool_call_id = Some(format!("c{round}-b"));
        rows.push(Arc::new(second_tool));
        rows.push(Arc::new(row(
            rows.len() as i64 + 1,
            "assistant",
            &format!("answer {round}"),
        )));
    }
    rows
}

/// The request rebuild must not re-parse `tool_calls` or clone the transcript:
/// the session's parse cache is reused and the healthy history stays borrowed.
#[test]
#[cfg_attr(debug_assertions, ignore = "release-only performance gate")]
fn perf_transcript_review_parses_nothing_and_copies_once_per_row() {
    use std::collections::HashMap;

    use crate::transcript::{ToolCallCache, build_api_messages, needs_repair, parse_tool_calls};

    let _perf = crate::perf::guard();
    let history = tool_history(100);
    let mut cache = ToolCallCache::new();
    for message in &history {
        if message.tool_calls.is_some() {
            cache.insert(
                message.id.clone(),
                Arc::new(parse_tool_calls(message.tool_calls.as_deref())),
            );
        }
    }
    assert!(
        !needs_repair(&history, &cache),
        "the fixture must exercise the borrowed fast path"
    );

    let plan = ImageReplayPlan::new(0, 0);
    let images = HashMap::new();
    crate::perf::reset();
    let first = build_api_messages("sys", &history, None, &images, plan, &cache).unwrap();
    let once = crate::perf::snapshot();
    let second = build_api_messages("sys", &history, None, &images, plan, &cache).unwrap();
    let twice = crate::perf::snapshot();

    println!(
        "transcript rebuild: {} parses, {} content copies, {} message builds for {} rows x2",
        twice.tool_call_parses,
        twice.history_content_copies,
        twice.api_message_builds,
        history.len()
    );
    assert_eq!(twice.tool_call_parses, 0, "cache hits must not re-parse");
    assert_eq!(twice.history_content_copies, 0, "no merge copies");
    assert_eq!(
        once.api_message_builds,
        history.len() as u64,
        "one owned message per row per rebuild"
    );
    assert_eq!(twice.api_message_builds, history.len() as u64 * 2);
    assert_eq!(first.len(), second.len());
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release-only performance gate")]
fn perf_token_estimate_ascii_fast_path() {
    let _perf = crate::perf::guard();
    let text = format!(
        "{}中文😀",
        "the quick brown fox jumps over 1234567890 ".repeat(20_000)
    );
    fn legacy_estimate(text: &str) -> usize {
        let mut narrow = 0usize;
        let mut wide = 0usize;
        for ch in text.chars() {
            if matches!(
                ch as u32,
                0x1100..=0x11ff
                    | 0x2e80..=0x303f
                    | 0x3040..=0x30ff
                    | 0x3400..=0x4dbf
                    | 0x4e00..=0x9fff
                    | 0xa960..=0xa97f
                    | 0xac00..=0xd7af
                    | 0xd7b0..=0xd7ff
                    | 0xf900..=0xfaff
                    | 0xfe30..=0xfe4f
                    | 0xff00..=0xffef
                    | 0x20000..=0x3ffff
            ) {
                wide += 1;
            } else {
                narrow += ch.len_utf8();
            }
        }
        wide + narrow.div_ceil(4)
    }
    let legacy_start = Instant::now();
    let expected = legacy_estimate(&text);
    let legacy_elapsed = legacy_start.elapsed();
    let new_start = Instant::now();
    let actual = estimate_tokens_rough(&text);
    let new_elapsed = new_start.elapsed();
    println!(
        "token estimate: legacy {legacy_elapsed:?} | byte fast path {new_elapsed:?}; tokens {expected}"
    );
    assert_eq!(actual, expected);
    if !cfg!(debug_assertions) {
        assert!(
            new_elapsed * 2 < legacy_elapsed,
            "fast path must be 2x faster: {new_elapsed:?} vs {legacy_elapsed:?}"
        );
    }
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release-only performance gate")]
fn perf_summary_transcript_is_bounded_and_matches_legacy() {
    let _perf = crate::perf::guard();
    let messages: Vec<MessageRow> = (0..60)
        .map(|index| {
            let role = if index % 2 == 0 { "user" } else { "tool" };
            let content = if index == 59 {
                format!("END{}", "x".repeat(80_000))
            } else {
                format!("m{index}:{}", "y".repeat(4_000))
            };
            row(index as i64 + 1, role, &content)
        })
        .collect();

    let legacy_start = Instant::now();
    let mut raw = String::new();
    for message in &messages {
        raw.push('[');
        raw.push_str(&message.role);
        raw.push_str("]\n");
        raw.push_str(&message.content);
        if let Some(calls) = &message.tool_calls {
            raw.push_str("\n[tool_calls] ");
            raw.push_str(calls);
        }
        raw.push('\n');
    }
    let expected = crate::compress::bound_summary_input(&raw);
    let legacy_elapsed = legacy_start.elapsed();

    let new_start = Instant::now();
    let actual = crate::compress::transcript(&messages);
    let new_elapsed = new_start.elapsed();
    println!(
        "summary transcript: legacy {legacy_elapsed:?} | bounded {new_elapsed:?}; chars {} vs {}",
        expected.chars().count(),
        actual.chars().count()
    );
    assert_eq!(actual, expected);
    assert!(raw.len() > actual.len(), "bounded output must be smaller");
    assert!(
        actual.chars().count() <= crate::compress::SUMMARY_INPUT_MAX_CHARS + 200,
        "bounded transcript grew over the ceiling"
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release-only performance gate")]
fn perf_telegram_chunk_long_plain_and_pathological_backticks() {
    use crate::telegram::chunk::{split_formatted_markdown, utf16_len};

    let no_space = "x".repeat(200_000);
    let start = Instant::now();
    let chunks = split_formatted_markdown(&no_space, 4_096);
    let plain_elapsed = start.elapsed();
    assert!(chunks.len() > 1);
    assert!(chunks.iter().all(|chunk| utf16_len(chunk) <= 4_096));
    assert_eq!(chunks.concat(), no_space);
    println!(
        "chunk long plain: {} chunks in {plain_elapsed:?}",
        chunks.len()
    );

    let mut pathological = String::new();
    for width in 1..=500 {
        pathological.push_str(&"`".repeat(width));
        pathological.push('a');
    }
    let start = Instant::now();
    let pieces = split_formatted_markdown(&pathological, 512);
    let pathological_elapsed = start.elapsed();
    assert!(pieces.len() > 1);
    assert_eq!(pieces.concat(), pathological);
    println!(
        "chunk pathological backticks: {} pieces in {pathological_elapsed:?}",
        pieces.len()
    );
}
