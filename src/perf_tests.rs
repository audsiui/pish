//! Release-mode performance gates.
//!
//! Each gate measures the shape of the work — how many disk reads, renders, or
//! encoder calls one request performs — and compares it with a reference
//! implementation of the pre-refactor algorithm kept here on purpose. Counters
//! live in [`crate::perf`]; the reference code is test-only, so none of it
//! ships.
//!
//! Run with `cargo test --release perf_ -- --nocapture`.

use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::attachments::{ImageReplayPlan, StoredImage};
use crate::compress::{estimate_message_rough, estimate_tokens_rough, message_tokens};
use crate::paths::PishPaths;
use crate::store::{MessageRow, Store};
use crate::turn::ImageData;

/// Newest images replayed as pixels today.
const REPLAY_KEEP: usize = 3;
/// Images in the simulated long conversation.
const HISTORY_IMAGES: usize = 300;
const MESSAGES: usize = 10_000;

fn test_paths(dir: &Path) -> PishPaths {
    PishPaths {
        home: dir.to_path_buf(),
        config: dir.join("config.json"),
        db: dir.join("state.db"),
        lock: dir.join("pish.lock"),
        socket: dir.join("pish.sock"),
        logs: dir.join("logs"),
        memories: dir.join("memories"),
        skills: dir.join("skills"),
        attachments: dir.join("attachments"),
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pish-perf-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn png(seed: u32) -> Vec<u8> {
    // A real PNG so header probing and hashing see a genuine image.
    let mut buffer = image::RgbaImage::new(32, 32);
    for (x, y, pixel) in buffer.enumerate_pixels_mut() {
        *pixel = image::Rgba([(x + seed) as u8, (y + seed) as u8, (x ^ y) as u8, 255]);
    }
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(buffer)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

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

fn image_row(seq: i64, stored: &[StoredImage]) -> MessageRow {
    let mut row = row(seq, "user", "[image attached]");
    row.attachments_json = Some(serde_json::to_string(stored).unwrap());
    row.image_count = stored.len() as i64;
    row
}

/// The pre-refactor builder: load every attachment of every row on every
/// request, whether or not the model ever gets to see it.
fn legacy_all_images(attachments: &Path, history: &[MessageRow]) -> usize {
    let mut bytes = 0usize;
    for row in history {
        if let Some(json) = row.attachments_json.as_deref() {
            let images = crate::attachments::load_images(attachments, &row.session_id, Some(json))
                .expect("legacy load");
            bytes += images.iter().map(|image| image.data.len()).sum::<usize>();
        }
    }
    bytes
}

fn image_parts(messages: &[async_openai::types::chat::ChatCompletionRequestMessage]) -> usize {
    use async_openai::types::chat::{
        ChatCompletionRequestMessage, ChatCompletionRequestUserMessageContent,
        ChatCompletionRequestUserMessageContentPart,
    };
    messages
        .iter()
        .filter_map(|message| match message {
            ChatCompletionRequestMessage::User(user) => Some(&user.content),
            _ => None,
        })
        .map(|content| match content {
            ChatCompletionRequestUserMessageContent::Array(parts) => parts
                .iter()
                .filter(|part| {
                    matches!(
                        part,
                        ChatCompletionRequestUserMessageContentPart::ImageUrl(_)
                    )
                })
                .count(),
            _ => 0,
        })
        .sum()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// The guard deliberately spans the awaits: it serializes the whole measurement
// against the other tests that share the process-global counters.
#[allow(clippy::await_holding_lock)]
async fn perf_image_replay_reads_only_the_window() {
    let _perf = crate::perf::guard();
    let dir = temp_dir("image");
    let paths = test_paths(&dir);
    let mut history = Vec::with_capacity(HISTORY_IMAGES * 2);
    for seq in 0..HISTORY_IMAGES {
        let image = ImageData {
            mime: "image/png".to_string(),
            data: png(seq as u32),
        };
        let stored = crate::attachments::store_image(&paths, "s", &image).unwrap();
        history.push(image_row(seq as i64 + 1, &[stored]));
        history.push(row(seq as i64 + 1, "assistant", "ok"));
    }

    // Legacy: every request re-reads all 300 images. A turn makes more than one
    // request (tool rounds), so measure two.
    crate::perf::reset();
    let legacy_start = Instant::now();
    let mut legacy_bytes = 0usize;
    for _ in 0..2 {
        legacy_bytes += legacy_all_images(&paths.attachments, &history);
    }
    let legacy_elapsed = legacy_start.elapsed();
    let legacy = crate::perf::snapshot();

    // Now: the replay window is loaded once and cached for the session.
    let store = Store::open(&paths).await.unwrap();
    let manager = crate::session::SessionManager::new(
        store,
        dir.join("ws"),
        dir.join("shell"),
        paths.attachments.clone(),
    );
    let session = manager.create("m", "system".into()).await.unwrap();
    let plan = ImageReplayPlan::new(HISTORY_IMAGES, REPLAY_KEEP);
    crate::perf::reset();
    let new_start = Instant::now();
    let images = session.load_replay_images(&paths, &history, plan).await;
    let messages =
        crate::transcript::build_api_messages("sys", &history, None, &images, plan).unwrap();
    // The second request in the same turn comes from the cache.
    let again = session.load_replay_images(&paths, &history, plan).await;
    assert_eq!(again.len(), images.len());
    let new_elapsed = new_start.elapsed();
    let after = crate::perf::snapshot();

    println!(
        "image replay: legacy {} loads / {} bytes / {:?} | new {} loads / {} bytes / {:?}",
        legacy.image_loads,
        legacy.image_bytes_read,
        legacy_elapsed,
        after.image_loads,
        after.image_bytes_read,
        new_elapsed
    );

    assert_eq!(
        image_parts(&messages),
        REPLAY_KEEP,
        "only the window is sent"
    );
    assert_eq!(after.image_loads, REPLAY_KEEP as u64);
    assert!(legacy_bytes > 0);
    assert!(
        after.image_bytes_read * 100 <= legacy.image_bytes_read,
        "bytes read must drop 100x: {} vs {}",
        after.image_bytes_read,
        legacy.image_bytes_read
    );

    let _ = std::fs::remove_dir_all(dir);
}

/// The pre-refactor budget: one full BPE encode of the whole transcript per
/// request.
fn legacy_full_bpe(system_prompt: &str, history: &[MessageRow]) -> usize {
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
fn perf_compression_budget_is_a_delta() {
    let _perf = crate::perf::guard();
    let mut history = Vec::with_capacity(MESSAGES);
    for seq in 0..MESSAGES {
        let role = match seq % 3 {
            0 => "user",
            1 => "assistant",
            _ => "tool",
        };
        history.push(row(
            seq as i64 + 1,
            role,
            &format!("message {seq} about the deployment: {}", "x".repeat(120)),
        ));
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
    };
    // One appended row: the steady state of a long conversation.
    let mut extended = history.clone();
    extended.push(row(MESSAGES as i64 + 1, "user", "next question"));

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
        + extended.iter().map(message_tokens).sum::<usize>()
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
fn perf_telegram_renders_once_per_reply() {
    let _perf = crate::perf::guard();
    use crate::telegram_markdown::to_markdown_v2;

    let reply = format!(
        "# 标题\n\n{}\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\n{}\n```\n\n{}",
        "一段包含中文、**粗体**、*斜体*、`code` 和 [链接](https://example.com) 的正文。\n"
            .repeat(6_000),
        "let x = 1;\n".repeat(9_000),
        "- item\n".repeat(3_000),
    );

    // Legacy: the old path rendered every raw chunk twice (measure, then send).
    crate::perf::reset();
    let legacy_start = Instant::now();
    let legacy_chunks = crate::telegram_chunk::split_formatted_markdown(&reply, 3_000);
    for chunk in &legacy_chunks {
        let _ = to_markdown_v2(chunk);
        let _ = to_markdown_v2(chunk);
    }
    let legacy_elapsed = legacy_start.elapsed();
    let legacy = crate::perf::snapshot();

    // Now: one render for the whole reply, then split the rendered text.
    crate::perf::reset();
    let new_start = Instant::now();
    let formatted = to_markdown_v2(&reply);
    let chunks = crate::telegram_chunk::split_formatted_markdown(&formatted, 4_096);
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
        assert!(crate::telegram_chunk::utf16_len(chunk) <= 4_096);
    }
    // Every chunk is still valid and nothing is lost.
    let plain = crate::telegram_markdown::plain_squash(
        &chunks
            .iter()
            .map(|chunk| crate::telegram_markdown::plain_text(chunk))
            .collect::<String>(),
    );
    assert_eq!(
        plain,
        crate::telegram_markdown::plain_squash(&crate::telegram_markdown::plain_text(&formatted))
    );
}
