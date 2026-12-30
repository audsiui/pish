use super::test_support::*;
use super::tool_batch::{self, ToolStatus};
use super::validation::ValidCall;
use super::{TurnExitReason, TurnOptions, TurnState, TurnStatus};
use crate::compression::{self, CompactionPhase};
use crate::session::MemoryRecallStep;
use crate::store::AdmissionStatus;
use crate::turn::TurnEvent;
use crate::usage::ModelPrice;
use tokio_util::sync::CancellationToken;

#[test]
fn watchdog_interval_tracks_short_timeouts() {
    use std::time::Duration;
    assert_eq!(
        super::watchdog_interval(Duration::from_secs(10)),
        Duration::from_secs(5)
    );
    assert_eq!(
        super::watchdog_interval(Duration::from_secs(1)),
        Duration::from_millis(500)
    );
    assert_eq!(
        super::watchdog_interval(Duration::from_secs(1800)),
        Duration::from_secs(30)
    );
}

fn events_have_retry(events: &[TurnEvent], wanted: &str) -> bool {
    events.iter().any(|event| {
        matches!(
            event,
            TurnEvent::Retrying { reason, .. } if reason == wanted
        )
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retries_server_errors_then_completes() {
    // openai_dive does not retry internally, so every 5xx reaches the
    // turn-level classifier; two failures leave the third attempt free.
    let server = spawn(vec![
        server_error(),
        server_error(),
        stop_stream(&text_stream("ok")),
    ])
    .await;
    let harness = harness(server.port, |_| {}).await;
    let (outcome, events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed);
    assert!(
        events_have_retry(&events, "server_error"),
        "turn-level retry event missing: {events:?}"
    );
    assert!(
        outcome
            .final_response
            .as_deref()
            .is_some_and(|text| text.contains("ok")),
        "{outcome:?}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retries_transient_proxy_errors_wrapped_as_bad_request() {
    // OpenAI-compatible proxies often report an upstream outage as HTTP 400
    // with a transient provider message. The status alone must not end a turn
    // that can recover on the next attempt.
    let bad_request = (
        "400 Bad Request".to_string(),
        "application/json".to_string(),
        r#"{"error":{"message":"upstream error: provider returned error, please try again","type":"upstream_error"}}"#.to_string(),
    );
    let server = spawn(vec![bad_request, stop_stream(&text_stream("recovered"))]).await;
    let harness = harness(server.port, |_| {}).await;
    let (outcome, events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert!(
        events_have_retry(&events, "server_error"),
        "turn-level retry event missing: {events:?}"
    );
    assert!(
        outcome
            .final_response
            .as_deref()
            .is_some_and(|text| text.contains("recovered")),
        "{outcome:?}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_bank_recall_is_injected_once_and_skipped_for_trivial_prompts() {
    let mut server = spawn(vec![
        stop_stream(&text_stream("ok")),
        stop_stream(&text_stream("ok")),
    ])
    .await;
    let harness = harness(server.port, |config| {
        config.memory.recall_interval = 5;
    })
    .await;
    harness
        .state
        .memory_bank
        .create(
            "deploy-prod",
            "发布流程",
            "发布前先跑 cargo test，再推送 tag。",
            None,
        )
        .await
        .unwrap();
    let (outcome, events) = harness.run_text("发布流程怎么走").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert!(
        events.iter().any(|event| matches!(
            event,
            TurnEvent::MemoryRecalled { entries, .. }
                if entries.iter().any(|entry| entry.name == "deploy-prod")
        )),
        "recall event missing: {events:?}"
    );
    let request = server.requests.recv().await.expect("recall request");
    assert!(request.contains("Memory bank recall"), "{request}");
    assert!(request.contains("deploy-prod"), "{request}");

    let (outcome, events) = harness.run_text("好的").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TurnEvent::MemoryRecalled { .. })),
        "trivial prompt must not emit recall event: {events:?}"
    );
    let request = server.requests.recv().await.expect("trivial request");
    assert!(!request.contains("Memory bank recall"), "{request}");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_bank_recall_reuses_cache_until_refresh_interval_or_bank_change() {
    let mut server = spawn(vec![
        stop_stream(&text_stream("ok")),
        stop_stream(&text_stream("ok")),
        stop_stream(&text_stream("ok")),
    ])
    .await;
    let harness = harness(server.port, |config| {
        config.memory.recall_interval = 5;
    })
    .await;
    harness
        .state
        .memory_bank
        .create("deploy-prod", "发布流程", "发布前先跑 cargo test。", None)
        .await
        .unwrap();

    let (_, first_events) = harness.run_text("发布流程怎么走").await;
    assert!(
        first_events
            .iter()
            .any(|event| matches!(event, TurnEvent::MemoryRecalled { .. })),
        "first turn must query and emit recall: {first_events:?}"
    );
    let first_request = server.requests.recv().await.expect("first request");
    assert!(
        first_request.contains("Memory bank recall"),
        "{first_request}"
    );

    let (outcome, repeated_events) = harness.run_text("再确认下发布流程").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert!(
        !repeated_events
            .iter()
            .any(|event| matches!(event, TurnEvent::MemoryRecalled { .. })),
        "cached turn should not re-query or emit a fresh recall: {repeated_events:?}"
    );
    let repeated_request = server.requests.recv().await.expect("repeated request");
    assert!(
        repeated_request.contains("Memory bank recall") && repeated_request.contains("deploy-prod"),
        "cached recall block must still be injected: {repeated_request}"
    );

    harness
        .state
        .memory_bank
        .create("new-entry", "新记忆", "发布前补充新条目", None)
        .await
        .unwrap();
    let (_, changed_events) = harness.run_text("发布流程还要注意什么").await;
    assert!(
        changed_events
            .iter()
            .any(|event| matches!(event, TurnEvent::MemoryRecalled { .. })),
        "a bank mutation must invalidate the cached recall: {changed_events:?}"
    );
    server.requests.recv().await.expect("changed request");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_bank_recall_is_disabled_by_default() {
    let mut server = spawn(vec![stop_stream(&text_stream("ok"))]).await;
    let harness = harness(server.port, |_| {}).await;
    harness
        .state
        .memory_bank
        .create(
            "deploy-prod",
            "发布流程",
            "发布前先跑 cargo test，再推送 tag。",
            None,
        )
        .await
        .unwrap();
    let (outcome, events) = harness.run_text("发布流程怎么走").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TurnEvent::MemoryRecalled { .. })),
        "default config must not emit recall event: {events:?}"
    );
    let request = server.requests.recv().await.expect("request");
    assert!(!request.contains("Memory bank recall"), "{request}");
    assert!(!request.contains("deploy-prod"), "{request}");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_recall_cache_refreshes_every_interval() {
    let server = spawn(vec![stop_stream(&text_stream("ok"))]).await;
    let harness = harness(server.port, |_| {}).await;
    let generation = harness.state.memory_bank.generation();
    let session = &harness.session;
    assert!(matches!(
        session.begin_memory_recall(5, generation),
        MemoryRecallStep::Query
    ));
    session.finish_memory_recall(generation, None);
    for _ in 0..4 {
        assert!(matches!(
            session.begin_memory_recall(5, generation),
            MemoryRecallStep::Reuse(None)
        ));
    }
    assert!(matches!(
        session.begin_memory_recall(5, generation),
        MemoryRecallStep::Query
    ));
    session.finish_memory_recall(generation, None);
    assert!(matches!(
        session.begin_memory_recall(5, generation),
        MemoryRecallStep::Reuse(None)
    ));
    // Bank generation changes force a refresh before the interval elapses.
    assert!(matches!(
        session.begin_memory_recall(5, generation + 1),
        MemoryRecallStep::Query
    ));
    assert!(matches!(
        session.begin_memory_recall(0, generation),
        MemoryRecallStep::Reuse(None)
    ));
    harness.cleanup();
}

/// A stream that reports usage and then ends without a finish reason: the
/// request failed, but the provider already billed the tokens.
fn usage_only_truncated_stream() -> (String, String, String) {
    stop_stream(&sse(&[&chunk("{}", "null"), &usage_chunk(11, 3, 0, 0)]))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_stream_usage_is_billed() {
    let server = spawn(vec![
        usage_only_truncated_stream(),
        usage_only_truncated_stream(),
        usage_only_truncated_stream(),
    ])
    .await;
    let harness = harness(server.port, |_| {}).await;
    let (outcome, _events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Failed, "{outcome:?}");
    assert_eq!(
        outcome.usage.prompt_tokens, 33,
        "each of the three failed attempts is billed"
    );
    assert_eq!(outcome.usage.completion_tokens, 9);
    assert!(outcome.estimated_cost_usd >= 0.0);
    let info = harness.session.info();
    assert!(
        info.total_tokens >= 42,
        "failed attempts reach the session ledger: {info:?}"
    );
    assert!(
        harness.session.usage_anchor().is_none(),
        "a failed request must not move the compression anchor"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn response_without_usage_does_not_persist_anchor() {
    // The provider finishes the response but omits the usage object. The
    // fallback estimate does not know the tool schema, so no anchor may be
    // stored for the next request.
    let delta = serde_json::json!({ "content": "ok" }).to_string();
    let body = sse(&[&chunk(&delta, "null"), &chunk("{}", "\"stop\"")]);
    let server = spawn(vec![stop_stream(&body)]).await;
    let harness = harness(server.port, |_| {}).await;
    let (outcome, _events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert!(outcome.usage.prompt_tokens > 0, "{outcome:?}");
    assert!(
        harness.session.usage_anchor().is_none(),
        "a fallback estimate must not become a persisted anchor"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zero_usage_response_does_not_persist_anchor() {
    // Some compatible endpoints report an all-zero usage object; that must not
    // become a prompt anchor (it would make the next budget skip the system
    // prompt, tool schema and history prefix).
    let delta = serde_json::json!({ "content": "ok" }).to_string();
    let body = sse(&[
        &chunk(&delta, "null"),
        &chunk("{}", "\"stop\""),
        &usage_chunk(0, 0, 0, 0),
    ]);
    let server = spawn(vec![stop_stream(&body)]).await;
    let harness = harness(server.port, |_| {}).await;
    let (outcome, _events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert!(
        harness.session.usage_anchor().is_none(),
        "zero prompt usage must not become a persisted anchor"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_turn_closes_history_with_assistant_boundary() {
    let server = spawn(vec![unauthorized()]).await;
    let harness = harness(server.port, |_| {}).await;
    let (outcome, _events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Failed, "{outcome:?}");
    let messages = harness.session.messages_snapshot();
    let last = messages.last().expect("history is not empty");
    assert_eq!(last.role, "assistant", "{messages:?}");
    assert_eq!(last.finish_reason.as_deref(), Some("failed_turn"));
    assert!(
        last.content.contains("Previous turn ended"),
        "{}",
        last.content
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preset_history_still_titles_the_first_real_message() {
    let server = spawn(vec![stop_stream(&text_stream("ok"))]).await;
    let harness = harness(server.port, |_| {}).await;
    let preset = crate::preset::Preset {
        name: "default".to_string(),
        messages: vec![
            crate::preset::PresetMessage {
                role: "user".to_string(),
                content: "预设里的用户消息".to_string(),
                reasoning: None,
            },
            crate::preset::PresetMessage {
                role: "assistant".to_string(),
                content: "预设里的回答".to_string(),
                reasoning: None,
            },
        ],
    };
    let session = harness
        .state
        .sessions
        .create_with_preset("m", "system".to_string(), Some(&preset))
        .await
        .unwrap();
    assert!(session.info().title.is_empty());
    let (outcome, _) = harness
        .run_on_text(session.clone(), "first real message")
        .await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert_eq!(session.info().title, "first real message");
    harness.cleanup();
}

fn test_png_bytes() -> Vec<u8> {
    let buffer = image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(buffer)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reasoning_content_is_persisted_and_replayed() {
    let mut server = spawn(vec![
        stop_stream(&reasoning_stream("why", "ok")),
        stop_stream(&text_stream("next")),
    ])
    .await;
    let harness = harness(server.port, |_| {}).await;
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    let rows = harness.session.messages_snapshot();
    let assistant = rows
        .iter()
        .find(|row| row.role == "assistant")
        .expect("assistant row");
    assert_eq!(assistant.reasoning_content.as_deref(), Some("why"));

    let (outcome, _) = harness.run_text("again").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    let _first = server.requests.recv().await.expect("first request");
    let second = server.requests.recv().await.expect("second request");
    assert!(
        second.contains("\"reasoning_content\":\"why\""),
        "replayed reasoning missing: {second}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reasoning_field_is_persisted_and_replayed_on_the_same_field() {
    let mut server = spawn(vec![
        stop_stream(&reasoning_only_stream("why", "ok")),
        stop_stream(&text_stream("next")),
    ])
    .await;
    let harness = harness(server.port, |_| {}).await;
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    let rows = harness.session.messages_snapshot();
    let assistant = rows
        .iter()
        .find(|row| row.role == "assistant")
        .expect("assistant row");
    assert_eq!(assistant.reasoning_content.as_deref(), Some("why"));
    assert_eq!(assistant.reasoning_carrier.as_deref(), Some("reasoning"));

    let (outcome, _) = harness.run_text("again").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    let _first = server.requests.recv().await.expect("first request");
    let second = server.requests.recv().await.expect("second request");
    assert!(
        second.contains("\"reasoning\":\"why\""),
        "replayed reasoning missing: {second}"
    );
    assert!(
        !second.contains("\"reasoning_content\""),
        "a reasoning-source turn must not be echoed as reasoning_content: {second}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turn_images_are_persisted_and_replayed() {
    let mut server = spawn(vec![stop_stream(&text_stream("seen"))]).await;
    let harness = harness(server.port, |_| {}).await;
    let input = crate::turn::TurnInput {
        text: "look at this".to_string(),
        images: vec![crate::turn::ImageData {
            mime: "image/png".to_string(),
            data: test_png_bytes(),
        }],
        attachments: Vec::new(),
        background: false,
        origin: None,
        origin_message_id: None,
        clarify: false,
    };
    let (outcome, _events) = harness.run(input, None, TurnOptions::default()).await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");

    let messages = harness.session.messages_snapshot();
    let user = messages
        .iter()
        .find(|message| message.role == "user")
        .expect("user row");
    let json = user
        .attachments_json
        .as_deref()
        .expect("the image must be recorded on the user row");
    let stored: Vec<crate::attachments::StoredImage> = serde_json::from_str(json).unwrap();
    assert_eq!(stored.len(), 1);
    assert!(stored[0].path.is_none(), "new rows carry no path");
    let loaded = crate::attachments::load_images(
        &harness.state.paths.attachments,
        &harness.session.id,
        Some(json),
    )
    .expect("the image is stored under its content hash");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].mime, "image/png");

    let request = server.requests.recv().await.unwrap();
    assert!(request.contains("image_url"), "{request}");
    assert!(request.contains("base64"), "{request}");

    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forced_compaction_retry_reloads_replayed_images() {
    let overflow = r#"{"error":{"message":"This model's maximum context length is 128000 tokens. Please reduce the length of the messages.","code":"context_length_exceeded"}}"#;
    let mut server = spawn(vec![
        (
            "400 Bad Request".to_string(),
            "application/json".to_string(),
            overflow.to_string(),
        ),
        stop_stream(&text_stream("summary")),
        stop_stream(&text_stream("done")),
    ])
    .await;
    let harness = harness(server.port, |config| {
        config.context_window = 400_000;
        config.compression_threshold = 0.10;
        config.compression_keep_last_messages = 1;
        config.vision.replay_recent_images = 3;
    })
    .await;
    let png = test_png_bytes();
    let stored = crate::attachments::store_images(
        &harness.state.paths,
        &harness.session.id,
        &[crate::turn::ImageData {
            mime: "image/png".to_string(),
            data: png,
        }],
    )
    .unwrap();
    let attachments_json = serde_json::to_string(&stored).unwrap();
    let store = harness.state.sessions.store();
    harness
        .session
        .push_message_meta(
            store,
            "user",
            "first image",
            None,
            None,
            None,
            crate::store::MessageMeta {
                attachments_json: Some(attachments_json.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    for index in 0..4 {
        let body = if index == 3 {
            format!("{index}-{}", "x".repeat(40_000))
        } else {
            format!("old assistant {index}")
        };
        harness
            .session
            .push_message(store, "assistant", &body)
            .await
            .unwrap();
        harness
            .session
            .push_message_meta(
                store,
                "user",
                &format!("old image {index}"),
                None,
                None,
                None,
                crate::store::MessageMeta {
                    attachments_json: Some(attachments_json.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    let input = crate::turn::TurnInput {
        text: "look at this".to_string(),
        images: vec![crate::turn::ImageData {
            mime: "image/png".to_string(),
            data: test_png_bytes(),
        }],
        attachments: Vec::new(),
        background: false,
        origin: None,
        origin_message_id: None,
        clarify: false,
    };
    let (outcome, _events) = harness.run(input, None, TurnOptions::default()).await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");

    let first = server.requests.recv().await.expect("first request");
    assert!(first.contains("look at this"), "{first}");
    let summary = server.requests.recv().await.expect("summary request");
    assert!(summary.contains("TURNS TO SUMMARIZE:"), "{summary}");
    let retried = server.requests.recv().await.expect("retried request");
    assert!(
        !retried.contains("image attachment unavailable"),
        "replayed image was not reloaded: {retried}"
    );
    assert_eq!(
        retried.matches("data:image/png;base64,").count(),
        3,
        "expected the protected head image and the tail images: {retried}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_reasoning_effort_reaches_the_request() {
    let mut server = spawn(vec![stop_stream(&text_stream("ok"))]).await;
    let harness = harness(server.port, |config| {
        config.reasoning_effort = Some(crate::reasoning::ReasoningLevel::High);
    })
    .await;
    let (outcome, _events) = harness.run_text("hi").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    let request = server.requests.recv().await.unwrap();
    assert!(
        request.contains("\"reasoning_effort\":\"high\""),
        "the configured thinking budget never reached the request: {request}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reasoning_effort_rejection_retries_without_the_field() {
    let bad = r#"{"error":{"message":"Unrecognized request argument supplied: reasoning_effort","type":"invalid_request_error"}}"#;
    let mut server = spawn(vec![
        (
            "400 Bad Request".to_string(),
            "application/json".to_string(),
            bad.to_string(),
        ),
        stop_stream(&text_stream("ok")),
    ])
    .await;
    let harness = harness(server.port, |config| {
        config.reasoning_effort = Some(crate::reasoning::ReasoningLevel::High);
    })
    .await;
    let (outcome, _events) = harness.run_text("hi").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    let first = server.requests.recv().await.unwrap();
    let second = server.requests.recv().await.unwrap();
    assert!(
        first.contains("\"reasoning_effort\":\"high\""),
        "the first attempt must carry the configured budget: {first}"
    );
    assert!(
        !second.contains("reasoning_effort"),
        "the retry must omit the rejected field: {second}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_response_retries_then_succeeds() {
    let server = spawn(vec![
        stop_stream(&empty_stream()),
        stop_stream(&text_stream("real")),
    ])
    .await;
    let harness = harness(server.port, |_| {}).await;
    let (outcome, events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed);
    assert_eq!(outcome.final_response.as_deref(), Some("real"));
    assert!(events_have_retry(&events, "empty_response"), "{events:?}");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_response_exhausts_and_persists_empty_row() {
    let server = spawn(vec![
        stop_stream(&empty_stream()),
        stop_stream(&empty_stream()),
    ])
    .await;
    let harness = harness(server.port, |config| config.empty_response_retries = 1).await;
    let (outcome, events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Failed);
    assert_eq!(outcome.exit_reason, TurnExitReason::EmptyResponse);
    assert!(
        matches!(events.last(), Some(TurnEvent::Failed { .. })),
        "{events:?}"
    );
    let messages = harness.session.messages_snapshot();
    let empty = messages
        .iter()
        .find(|message| message.content == "(empty)")
        .expect("(empty) row must be persisted");
    assert_eq!(empty.finish_reason.as_deref(), Some("empty"));
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn truncation_retries_and_concatenates() {
    let first = sse(&[
        &chunk("{\"content\":\"Hello \"}", "null"),
        &chunk("{}", "\"length\""),
        &usage_chunk(10, 2, 0, 0),
    ]);
    let server = spawn(vec![
        stop_stream(&first),
        stop_stream(&text_stream("world")),
    ])
    .await;
    let harness = harness(server.port, |config| config.truncation_retries = 1).await;
    let (outcome, events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert_eq!(outcome.final_response.as_deref(), Some("Hello world"));
    assert!(events_have_retry(&events, "truncated"), "{events:?}");
    let messages = harness.session.messages_snapshot();
    let last = messages
        .iter()
        .rev()
        .find(|message| message.role == "assistant")
        .unwrap();
    assert_eq!(last.content, "Hello world");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incomplete_tool_calls_are_retried_not_executed() {
    let incomplete = sse(&[
        &chunk(
            "{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]}",
            "null",
        ),
        &chunk("{}", "\"length\""),
        &usage_chunk(10, 2, 0, 0),
    ]);
    let server = spawn(vec![
        stop_stream(&incomplete),
        stop_stream(&text_stream("done")),
    ])
    .await;
    let harness = harness(server.port, |config| config.truncation_retries = 1).await;
    let (outcome, _events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    let messages = harness.session.messages_snapshot();
    assert!(
        !messages.iter().any(|message| message.role == "tool"),
        "truncated tool calls must not execute: {messages:?}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn budget_exhaustion_summarizes_without_tools() {
    let server = spawn(vec![
        stop_stream(&tool_call_stream("list_files", "{}")),
        stop_stream(&text_stream("summary text")),
    ])
    .await;
    let harness = harness(server.port, |config| config.max_turn_iterations = 1).await;
    let (outcome, events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert_eq!(outcome.exit_reason, TurnExitReason::MaxIterations);
    assert_eq!(outcome.final_response.as_deref(), Some("summary text"));
    assert!(
        events.iter().any(|event| matches!(
            event,
            TurnEvent::Text { text, .. } if text == "summary text"
        )),
        "summary text event missing: {events:?}"
    );

    let mut requests = server.requests;
    let first = requests.recv().await.expect("tool request");
    let second = requests.recv().await.expect("summary request");
    assert!(first.contains("list_files"), "{first}");
    assert!(
        second.contains("Iteration budget exhausted"),
        "summary request must carry the budget instruction: {second}"
    );
    assert!(
        !second.contains("\"tools\""),
        "summary request must not expose tools: {second}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iteration_checkpoint_is_a_request_hint_and_requests_todo_update() {
    let server = spawn(vec![
        stop_stream(&tool_call_stream("list_files", "{}")),
        stop_stream(&text_stream("done")),
    ])
    .await;
    let harness = harness(server.port, |config| config.max_turn_iterations = 2).await;
    let (outcome, _events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");

    let mut requests = server.requests;
    let first = requests.recv().await.expect("first request");
    let second = requests.recv().await.expect("checkpoint request");
    assert!(!first.contains("iteration budget checkpoint"), "{first}");
    assert!(
        second.contains("iteration budget checkpoint"),
        "checkpoint hint missing from request: {second}"
    );
    assert!(
        second.contains("Call todo_list with your updated checklist now"),
        "checkpoint hint must name the action: {second}"
    );
    assert!(
        second.contains("keep one in_progress"),
        "checkpoint hint must state the checklist invariant: {second}"
    );

    let messages = harness.session.messages_snapshot();
    let tool = messages
        .iter()
        .find(|message| message.role == "tool")
        .expect("tool row");
    assert!(
        !tool.content.contains("iteration budget checkpoint"),
        "checkpoint must not be appended to tool output: {tool:?}"
    );
    assert!(
        !messages.iter().any(|message| {
            message.role == "user" && message.content.contains("iteration budget checkpoint")
        }),
        "request-only hint must not persist: {messages:?}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compression_summarizes_before_the_api_call() {
    let server = spawn(vec![
        stop_stream(&text_stream("summary")),
        stop_stream(&text_stream("done")),
    ])
    .await;
    let harness = harness(server.port, |config| {
        config.context_window = 200_000;
        config.compression_threshold = 0.08;
        config.compression_keep_last_messages = 1;
    })
    .await;
    harness
        .session
        .push_message(harness.state.sessions.store(), "user", "hello")
        .await
        .unwrap();
    for index in 0..4 {
        harness
            .session
            .push_message(
                harness.state.sessions.store(),
                "assistant",
                &format!("message-{index}-{}", "x".repeat(20_000)),
            )
            .await
            .unwrap();
    }
    let (outcome, events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert!(
        events.iter().any(|event| matches!(
            event,
            TurnEvent::Compaction { status, .. } if status == "completed"
        )),
        "compaction event missing: {events:?}"
    );
    let messages = harness.session.messages_snapshot();
    assert!(
        messages.iter().any(|message| message.role == "summary"),
        "summary row missing: {messages:?}"
    );

    let mut requests = server.requests;
    let summary_request = requests.recv().await.expect("summary request");
    assert!(
        summary_request.contains("TURNS TO SUMMARIZE:")
            && summary_request.contains("## Completed Actions"),
        "{summary_request}"
    );
    let main_request = requests.recv().await.expect("main request");
    assert!(
        !main_request.contains("TURNS TO SUMMARIZE:"),
        "{main_request}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compression_skips_when_only_the_previous_summary_remains() {
    // The protected first user turn keeps the prompt over the trigger after the
    // first pass. A later pass must not re-summarize the previous summary: that
    // is the rolling-loss path this checkpoint model exists to avoid.
    let server = spawn(vec![
        stop_stream(&text_stream("summary-one")),
        stop_stream(&text_stream("done")),
    ])
    .await;
    let harness = harness(server.port, |config| {
        config.context_window = 200_000;
        config.compression_threshold = 0.10;
        config.compression_keep_last_messages = 1;
    })
    .await;
    harness
        .session
        .push_message(harness.state.sessions.store(), "user", &"x".repeat(20_000))
        .await
        .unwrap();
    for index in 0..4 {
        harness
            .session
            .push_message(
                harness.state.sessions.store(),
                "assistant",
                &format!("message-{index}-{}", "x".repeat(20_000)),
            )
            .await
            .unwrap();
    }
    let (outcome, events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert!(
        events.iter().any(|event| matches!(
            event,
            TurnEvent::Compaction { status, error, .. }
                if status == "noop"
                    && error.as_deref() == Some("no new turns outside the existing summary")
        )),
        "a lone previous summary must not be re-summarized: {events:?}"
    );

    let mut requests = server.requests;
    let summary_request = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
        .await
        .expect("summary request missing")
        .expect("summary request");
    assert!(
        summary_request.contains("TURNS TO SUMMARIZE:")
            && summary_request.contains("## Completed Actions"),
        "{summary_request}"
    );
    let main_request = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
        .await
        .expect("main request missing")
        .expect("main request");
    assert!(
        !main_request.contains("TURNS TO SUMMARIZE:"),
        "{main_request}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unusable_summary_fails_closed_without_a_summary_row() {
    let server = spawn(vec![
        stop_stream(&empty_stream()),
        stop_stream(&text_stream("done")),
    ])
    .await;
    let harness = harness(server.port, |config| {
        // Keep the threshold above the floor (system prompt + tool schemas):
        // the test is about an unusable summary, not about a fixed tool count.
        config.context_window = 200_000;
        config.compression_threshold = 0.07;
        config.compression_keep_last_messages = 1;
        config.max_compression_attempts = 1;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    harness
        .session
        .push_message(&store, "user", "first request")
        .await
        .unwrap();
    harness
        .session
        .push_message(&store, "assistant", &"x".repeat(40_000))
        .await
        .unwrap();
    let (outcome, events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert!(
        events.iter().any(|event| matches!(
            event,
            TurnEvent::Compaction { status, .. } if status == "failed"
        )),
        "failed compaction event missing: {events:?}"
    );
    assert!(
        harness
            .session
            .messages_snapshot()
            .iter()
            .all(|message| message.role != "summary"),
        "an unusable summary must not be persisted"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_window_request_fails_closed_with_actionable_copy() {
    // One scripted response so a leaked request would be visible instead of
    // just failing to connect.
    let server = spawn(vec![stop_stream(&text_stream("unreachable"))]).await;
    let harness = harness(server.port, |config| {
        config.context_window = 1_000;
        config.compression_threshold = 0.5;
        config.compression_keep_last_messages = 1;
    })
    .await;
    let (outcome, events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Failed, "{outcome:?}");
    assert_eq!(outcome.exit_reason, TurnExitReason::ContextOverflow);
    let error = events
        .iter()
        .find_map(|event| match event {
            TurnEvent::Failed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("failed event");
    assert!(error.contains("模型窗口"), "{error}");
    assert!(error.contains("/new"), "{error}");
    let mut requests = server.requests;
    assert!(
        requests.try_recv().is_err(),
        "an over-window request must not reach the provider"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_api_compression_passes_tool_tokens() {
    // No history: the request estimate is the system prompt plus the tool
    // schema. A floor verdict proves the tool tokens reached compression.
    let server = spawn(vec![stop_stream(&text_stream("ok"))]).await;
    let harness = harness(server.port, |config| {
        config.context_window = 200_000;
        config.compression_threshold = 0.01;
    })
    .await;
    let (outcome, events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    let floor = events
        .iter()
        .find_map(|event| match event {
            TurnEvent::Compaction {
                phase,
                status,
                before_tokens,
                ..
            } if phase == "pre_api" && status == "floor" => Some(*before_tokens),
            _ => None,
        })
        .expect("floor event");
    assert!(
        floor > 3_000,
        "tool schema tokens must be part of the estimate: {floor}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compression_failure_sets_cooldown_and_skips_next_time() {
    // 401 is fatal for both the SDK transport and the turn policy, so the
    // cooldown path is exercised without retry backoff noise.
    let server = spawn(vec![unauthorized()]).await;
    let harness = harness(server.port, |config| {
        config.context_window = 100_000;
        config.compression_threshold = 0.01;
        config.compression_keep_last_messages = 1;
    })
    .await;
    for (index, role) in ["user", "assistant", "user", "assistant"]
        .iter()
        .enumerate()
    {
        harness
            .session
            .push_message(
                harness.state.sessions.store(),
                role,
                &format!("message-{index}-{}", "x".repeat(20_000)),
            )
            .await
            .unwrap();
    }
    let cancel = CancellationToken::new();
    let (events, _events_rx) = crate::turn::turn_events();
    let history = harness.session.messages_snapshot();
    let tokens = compression::budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    let result = compression::maybe_compress(compression::CompressionRequest {
        state: &harness.state,
        session: &harness.session,
        cancel: &cancel,
        phase: CompactionPhase::Manual,
        force: false,
        attempt: 0,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 0,
        events: &events,
        turn_id: None,
    })
    .await;
    assert!(result.is_err(), "compression should fail");
    let (failures, cooldown) = harness.session.compression_state();
    assert_eq!(failures, 1);
    assert!(cooldown.is_some(), "cooldown must be recorded");

    let mut requests = server.requests;
    let _ = requests.recv().await;
    let skipped = compression::maybe_compress(compression::CompressionRequest {
        state: &harness.state,
        session: &harness.session,
        cancel: &cancel,
        phase: CompactionPhase::Manual,
        force: false,
        attempt: 1,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 0,
        events: &events,
        turn_id: None,
    })
    .await
    .unwrap();
    assert!(!skipped.compressed);
    assert!(
        requests.try_recv().is_err(),
        "cooldown must skip the provider"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_batch_parallel_segment_keeps_order() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let workspace = harness.session.workspace();
    std::fs::write(workspace.join("a.txt"), b"alpha").unwrap();
    std::fs::write(workspace.join("b.txt"), b"beta").unwrap();
    let runtime = harness.runtime();
    let calls = vec![
        ValidCall {
            id: "call-a".to_string(),
            name: "read_file".to_string(),
            args: serde_json::json!({"path": workspace.join("a.txt").display().to_string()}),
        },
        ValidCall {
            id: "call-b".to_string(),
            name: "read_file".to_string(),
            args: serde_json::json!({"path": workspace.join("b.txt").display().to_string()}),
        },
        ValidCall {
            id: "call-c".to_string(),
            name: "terminal".to_string(),
            args: serde_json::json!({"command": "echo hi"}),
        },
    ];
    let (events, mut rx) = crate::turn::turn_events();
    let catalog = crate::tools::ToolCatalog::test_catalog(&["read_file", "terminal"]);
    let results = tool_batch::execute(
        &runtime,
        &catalog,
        calls,
        &CancellationToken::new(),
        &events,
        "t1",
    )
    .await
    .expect("tool batch");
    assert_eq!(
        results
            .iter()
            .map(|record| record.id.as_str())
            .collect::<Vec<_>>(),
        vec!["call-a", "call-b", "call-c"]
    );
    assert!(
        results.iter().all(|record| record.status == ToolStatus::Ok),
        "{results:?}"
    );
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    let started = events
        .iter()
        .filter(|event| matches!(event, TurnEvent::ToolStarted { .. }))
        .count();
    let completed = events
        .iter()
        .filter(|event| matches!(event, TurnEvent::ToolCompleted { .. }))
        .count();
    assert_eq!((started, completed), (3, 3), "{events:?}");
    for event in &events {
        if let TurnEvent::ToolCompleted {
            call_id, output, ..
        } = event
        {
            let output = output
                .as_ref()
                .unwrap_or_else(|| panic!("missing output for {call_id}"));
            assert!(!output.text.trim().is_empty(), "{call_id}");
            assert!(!output.truncated, "{call_id}");
        }
    }
    // Both parallel reads start before either completes.
    assert!(
        matches!(&events[0], TurnEvent::ToolStarted { call_id, .. } if call_id == "call-a")
            && matches!(&events[1], TurnEvent::ToolStarted { call_id, .. } if call_id == "call-b"),
        "{events:?}"
    );
    assert!(
        matches!(&events[0], TurnEvent::ToolStarted { arguments, .. } if arguments.contains("\"path\"")),
        "{events:?}"
    );

    let tool_rows = harness
        .session
        .messages_snapshot()
        .into_iter()
        .filter(|message| message.role == "tool")
        .collect::<Vec<_>>();
    assert_eq!(tool_rows.len(), 3);
    assert_eq!(tool_rows[0].tool_call_id.as_deref(), Some("call-a"));
    assert_eq!(tool_rows[0].tool_status.as_deref(), Some("ok"));
    harness.cleanup();
}

#[tokio::test(start_paused = true)]
async fn turn_activity_uses_the_tokio_clock() {
    let state = TurnState::new("t1".to_string(), None, 10);
    state.touch();
    tokio::time::advance(std::time::Duration::from_secs(5)).await;
    let idle = state.activity.lock().expect("lock poisoned").elapsed();
    assert!(
        idle >= std::time::Duration::from_secs(5),
        "paused tokio time must advance the activity clock: {idle:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_mid_batch_marks_running_tool_skipped() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();
    let command = if cfg!(windows) {
        "Start-Sleep -Seconds 3"
    } else {
        "sleep 3"
    };
    let calls = vec![ValidCall {
        id: "call-sleep".to_string(),
        name: "terminal".to_string(),
        args: serde_json::json!({"command": command}),
    }];
    let cancel = CancellationToken::new();
    let (events, mut events_rx) = crate::turn::turn_events();
    let catalog = crate::tools::ToolCatalog::test_catalog(&["terminal"]);
    let cancel_clone = cancel.clone();
    let batch = tokio::spawn(async move {
        crate::turn_loop::tool_batch::execute(
            &runtime,
            &catalog,
            calls,
            &cancel_clone,
            &events,
            "t1",
        )
        .await
    });
    // Wait for the tool to actually start before cancelling, so a slow test
    // machine cannot pass by cancelling before execution began.
    let tool_started = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match events_rx.recv().await {
                Ok(TurnEvent::ToolStarted { .. }) => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(tool_started, "terminal tool must start before cancellation");
    let started = std::time::Instant::now();
    cancel.cancel();
    let results = batch.await.unwrap().expect("tool batch");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "cancel must stop the in-flight tool promptly"
    );
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, ToolStatus::Skipped);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_terminal_batch_kills_the_process_tree() {
    fn process_exists(pid: u32) -> bool {
        #[cfg(windows)]
        {
            let filter = format!("PID eq {pid}");
            std::process::Command::new("tasklist")
                .args(["/FI", &filter, "/FO", "CSV", "/NH"])
                .output()
                .ok()
                .is_some_and(|output| {
                    String::from_utf8_lossy(&output.stdout).lines().any(|line| {
                        line.split(',')
                            .nth(1)
                            .is_some_and(|value| value.trim_matches('"') == pid.to_string())
                    })
                })
        }
        #[cfg(unix)]
        {
            std::path::Path::new(&format!("/proc/{pid}")).exists()
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = pid;
            false
        }
    }

    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let workspace = harness.session.workspace();
    let marker = workspace.join("grandchild-survived.txt");
    let pidfile = workspace.join("grandchild.pid");
    // The command backgrounds a grandchild that outlives a direct shell kill
    // and writes `marker` several seconds later. The pid file proves the grandchild
    // existed before cancellation, so the test cannot pass by cancelling early.
    let command = if cfg!(windows) {
        "$p = Start-Process -FilePath 'cmd.exe' -ArgumentList '/c','ping -n 8 127.0.0.1 >nul && echo survived > grandchild-survived.txt' -WorkingDirectory (Get-Location).Path -PassThru -WindowStyle Hidden; Set-Content -LiteralPath 'grandchild.pid' -Value $p.Id; Start-Sleep -Seconds 30".to_string()
    } else {
        "( sleep 8; printf survived > grandchild-survived.txt ) & printf '%s' $! > grandchild.pid; wait"
            .to_string()
    };
    let runtime = harness.runtime();
    let calls = vec![ValidCall {
        id: "call-tree".to_string(),
        name: "terminal".to_string(),
        args: serde_json::json!({"command": command}),
    }];
    let cancel = CancellationToken::new();
    let (events, mut events_rx) = crate::turn::turn_events();
    let catalog = crate::tools::ToolCatalog::test_catalog(&["terminal"]);
    let cancel_clone = cancel.clone();
    let batch = tokio::spawn(async move {
        crate::turn_loop::tool_batch::execute(
            &runtime,
            &catalog,
            calls,
            &cancel_clone,
            &events,
            "t1",
        )
        .await
    });
    let tool_started = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            match events_rx.recv().await {
                Ok(TurnEvent::ToolStarted { .. }) => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(tool_started, "terminal tool must start before cancellation");
    let grandchild_started = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            if std::fs::metadata(&pidfile).is_ok_and(|meta| meta.len() > 0) {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        grandchild_started,
        "grandchild must start before cancellation"
    );
    let started = std::time::Instant::now();
    cancel.cancel();
    let results = batch.await.unwrap().expect("tool batch");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "cancel must stop the in-flight tool promptly"
    );
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, ToolStatus::Skipped);
    // The tree kill runs asynchronously from `Drop`, and `taskkill /T` can take
    // seconds on a loaded machine. Wait for the grandchild process itself to
    // disappear rather than asserting after a fixed short sleep; the delayed
    // marker still proves that a grandchild which survived would be detected.
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .expect("grandchild pid file")
        .trim()
        .parse()
        .expect("grandchild pid");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while process_exists(pid) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        !process_exists(pid),
        "a grandchild survived cancellation (pid {pid})"
    );
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        !marker.exists(),
        "a grandchild survived cancellation: {}",
        marker.display()
    );
    let shell_dir = harness.dir.join("shell").join(&harness.session.id);
    let leftovers: Vec<String> = std::fs::read_dir(&shell_dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name.starts_with("cmd-") || name.starts_with("cwd-") || name.starts_with("env-")
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "cancelled run leaked temporary command files: {leftovers:?}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_tool_batch_persists_skipped_results() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();
    let calls = vec![ValidCall {
        id: "call-a".to_string(),
        name: "read_file".to_string(),
        args: serde_json::json!({"path": "x"}),
    }];
    let cancel = CancellationToken::new();
    cancel.cancel();
    let (events, _events_rx) = crate::turn::turn_events();
    let catalog = crate::tools::ToolCatalog::test_catalog(&["read_file"]);
    let results = tool_batch::execute(&runtime, &catalog, calls, &cancel, &events, "t1")
        .await
        .expect("tool batch");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, ToolStatus::Skipped);
    let tool_rows = harness
        .session
        .messages_snapshot()
        .into_iter()
        .filter(|message| message.role == "tool")
        .collect::<Vec<_>>();
    assert_eq!(tool_rows[0].tool_status.as_deref(), Some("skipped"));
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn response_usage_and_cost_are_persisted() {
    let server = spawn(vec![stop_stream(&text_stream("priced"))]).await;
    let harness = harness(server.port, |config| {
        config.pricing.insert(
            "m".to_string(),
            ModelPrice {
                input_per_million: 1.0,
                output_per_million: 2.0,
                cached_input_per_million: 0.5,
            },
        );
    })
    .await;
    let admission_id = harness.enqueue_admission("price this").await;
    let (outcome, events) = harness
        .run(
            crate::turn::TurnInput::text("price this"),
            Some(admission_id.clone()),
            TurnOptions {
                max_iterations: harness.state.config.max_turn_iterations,
                ..TurnOptions::default()
            },
        )
        .await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert_eq!(outcome.usage.prompt_tokens, 10);
    assert_eq!(outcome.usage.completion_tokens, 5);
    assert_eq!(outcome.usage.cached_tokens, 2);
    assert_eq!(outcome.usage.reasoning_tokens, 1);
    let expected = (8.0 * 1.0 + 2.0 * 0.5 + 5.0 * 2.0) / 1_000_000.0;
    assert!(
        (outcome.estimated_cost_usd - expected).abs() < 1e-12,
        "{}",
        outcome.estimated_cost_usd
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            TurnEvent::Usage { estimated_cost_usd, .. } if (*estimated_cost_usd - expected).abs() < 1e-12
        )),
        "{events:?}"
    );

    let row = harness
        .state
        .sessions
        .store()
        .get_session(&harness.session.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.cached_tokens, 2);
    assert_eq!(row.reasoning_tokens, 1);
    assert!((row.estimated_cost_usd - expected).abs() < 1e-12);
    assert_eq!(row.last_exit_reason.as_deref(), Some("completed"));

    let admission = harness
        .state
        .sessions
        .store()
        .get_admission(&admission_id)
        .await
        .unwrap()
        .expect("admission row");
    assert_eq!(admission.status, AdmissionStatus::Completed.as_str());
    assert_eq!(admission.prompt_tokens, 10);
    assert_eq!(admission.completion_tokens, 5);
    assert_eq!(admission.cached_tokens, 2);
    assert_eq!(admission.reasoning_tokens, 1);
    assert!((admission.estimated_cost_usd - expected).abs() < 1e-12);

    let info = serde_json::to_value(harness.session.info()).unwrap();
    assert_eq!(info["cached_tokens"], 2);
    assert_eq!(info["reasoning_tokens"], 1);
    assert!(info["estimated_cost_usd"].as_f64().unwrap() > 0.0);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn panic_cleanup_fails_admission_and_clears_lease() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let admission_id = harness.enqueue_admission("boom").await;
    let store = harness.state.sessions.store().clone();
    harness
        .session
        .push_message_meta(
            &store,
            "user",
            "boom",
            None,
            None,
            None,
            crate::store::MessageMeta::default(),
        )
        .await
        .unwrap();
    store
        .mark_admission_started(&admission_id, "turn-1")
        .await
        .unwrap();
    store
        .set_active_turn(&harness.session.id, Some("turn-1"))
        .await
        .unwrap();
    store
        .acquire_turn_lease(
            &harness.session.id,
            "old-process:turn-1",
            std::time::Duration::from_secs(300),
        )
        .await
        .unwrap()
        .expect("lease acquired");

    let (events, mut rx) = crate::turn::turn_events();
    let outcome = crate::daemon::finish_turn_panic(
        &harness.state,
        &harness.session,
        "turn-1",
        Some(&admission_id),
        &events,
    )
    .await;
    assert_eq!(outcome.status, TurnStatus::Failed);
    let admission = store.get_admission(&admission_id).await.unwrap().unwrap();
    assert_eq!(admission.status, AdmissionStatus::Failed.as_str());
    assert_eq!(admission.exit_reason.as_deref(), Some("turn_panic"));
    assert!(
        store
            .acquire_turn_lease(
                &harness.session.id,
                "new-process:turn-2",
                std::time::Duration::from_secs(300),
            )
            .await
            .unwrap()
            .is_some(),
        "panic must release the old lease"
    );
    let session_row = store
        .get_session(&harness.session.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session_row.last_exit_reason.as_deref(), Some("turn_panic"));
    assert!(
        harness
            .session
            .messages_snapshot()
            .iter()
            .any(|message| message.content.contains("panic"))
    );
    match rx.try_recv() {
        Ok(TurnEvent::Failed { .. }) => {}
        other => panic!("expected failed event, got {other:?}"),
    }
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn todo_list_is_injected_when_missing_from_history() {
    let mut server = spawn(vec![stop_stream(&text_stream("ok"))]).await;
    let harness = harness(server.port, |_| {}).await;
    harness
        .state
        .sessions
        .store()
        .replace_todos(
            &harness.session.id,
            &[crate::store::NewTodo {
                id: Some("1"),
                content: "ship it",
                status: "in_progress",
                parent: None,
            }],
        )
        .await
        .unwrap();

    let (outcome, _events) = harness.run_text("continue").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");

    let request = server.requests.recv().await.unwrap();
    // The header alone also appears in the tool description, so assert the
    // rendered block: header and first line adjacent, newline escaped by JSON.
    assert!(
        request.contains(r#"[Current task list]\n- [>] 1. ship it (in_progress)"#),
        "{request}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn todo_list_is_not_reinjected_while_visible() {
    let mut server = spawn(vec![stop_stream(&text_stream("ok"))]).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    harness
        .session
        .push_message_meta(
            &store,
            "assistant",
            "",
            Some(r#"[{"id":"call-1","name":"todo_list","arguments":"{}"}]"#),
            None,
            None,
            crate::store::MessageMeta::default(),
        )
        .await
        .unwrap();
    harness
        .session
        .push_message_meta(
            &store,
            "tool",
            r#"{"todos":[],"summary":{"total":0}}"#,
            None,
            Some("call-1"),
            Some("todo_list"),
            crate::store::MessageMeta::default(),
        )
        .await
        .unwrap();
    store
        .replace_todos(
            &harness.session.id,
            &[crate::store::NewTodo {
                id: Some("1"),
                content: "ship it",
                status: "in_progress",
                parent: None,
            }],
        )
        .await
        .unwrap();

    let (outcome, _events) = harness.run_text("continue").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");

    let request = server.requests.recv().await.unwrap();
    // The header also appears in the tool description; the rendered line is the
    // signal that a block was actually appended.
    assert!(
        !request.contains("- [>] 1. ship it (in_progress)"),
        "a visible todo result must not be re-injected: {request}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn todo_list_merge_round_trip_returns_summary() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();

    let written = crate::tools::todo::todo_list(
        &runtime,
        serde_json::json!({"todos": [
            {"id": "a", "content": "first", "status": "in_progress"},
            {"id": "b", "content": "second"}
        ]}),
    )
    .await;
    let written: serde_json::Value = serde_json::from_str(&written).unwrap();
    assert_eq!(written["todos"].as_array().unwrap().len(), 2);
    assert_eq!(written["summary"]["total"], 2);
    assert_eq!(written["summary"]["pending"], 1);
    assert_eq!(written["summary"]["in_progress"], 1);
    assert_eq!(written["summary"]["completed"], 0);
    assert!(written.get("notice").is_none(), "{written}");
    assert!(written["todos"][0].get("parent").is_none(), "{written}");
    assert!(written["todos"][0].get("created_at").is_none(), "{written}");

    let merged = crate::tools::todo::todo_list(
        &runtime,
        serde_json::json!({"merge": true, "todos": [{"id": "b", "status": "completed"}]}),
    )
    .await;
    let merged: serde_json::Value = serde_json::from_str(&merged).unwrap();
    let todos = merged["todos"].as_array().unwrap();
    assert_eq!(todos.len(), 2);
    assert_eq!(todos[0]["content"], "first");
    assert_eq!(todos[0]["status"], "in_progress");
    assert_eq!(todos[1]["status"], "completed");
    assert_eq!(merged["summary"]["pending"], 0);
    assert_eq!(merged["summary"]["completed"], 1);

    let read = crate::tools::todo::todo_list(&runtime, serde_json::json!({})).await;
    let read: serde_json::Value = serde_json::from_str(&read).unwrap();
    assert_eq!(read, merged);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_response_reuses_visible_tool_text() {
    let delta = serde_json::json!({
        "content": "Let me check that file.",
        "tool_calls": [{
            "index": 0,
            "id": "call-1",
            "function": {"name": "read_file", "arguments": "{\"path\":\"x.txt\"}"}
        }]
    })
    .to_string();
    let body = sse(&[
        &chunk(&delta, "null"),
        &chunk("{}", "\"tool_calls\""),
        &usage_chunk(10, 2, 0, 0),
    ]);
    let server = spawn(vec![stop_stream(&body), stop_stream(&empty_stream())]).await;
    let harness = harness(server.port, |config| {
        config.empty_response_retries = 0;
    })
    .await;
    std::fs::write(harness.session.workspace().join("x.txt"), "hello").unwrap();
    let (outcome, _events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Failed, "{outcome:?}");
    assert_eq!(
        outcome.final_response.as_deref(),
        Some("Let me check that file.")
    );
    let messages = harness.session.messages_snapshot();
    let last = messages.last().expect("history is not empty");
    assert_eq!(last.role, "assistant");
    assert_eq!(last.finish_reason.as_deref(), Some("empty_fallback"));
    assert_eq!(last.content, "Let me check that file.");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_steering_is_applied_at_a_round_boundary() {
    let mut server = spawn(vec![stop_stream(&text_stream("done"))]).await;
    let harness = harness(server.port, |_| {}).await;
    assert_eq!(harness.session.queue_steering("use the other file"), 1);
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    let request = server.requests.recv().await.expect("request");
    assert!(
        request.contains("[Steering instruction]"),
        "steering missing from the request: {request}"
    );
    let messages = harness.session.messages_snapshot();
    assert_eq!(messages.len(), 4, "{messages:?}");
    assert_eq!(messages[0].role, "user");
    assert_eq!(messages[1].content, "[Steering checkpoint]");
    assert_eq!(messages[2].role, "user");
    assert!(messages[2].content.contains("use the other file"));
    assert_eq!(messages[3].role, "assistant");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_during_the_final_answer_runs_one_more_round() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    harness
        .session
        .push_message(&store, "user", "hello")
        .await
        .unwrap();
    let (events, _rx) = crate::turn::turn_events();
    let ctx = super::TurnContext {
        state: harness.state.clone(),
        session: harness.session.clone(),
        turn_id: "turn".to_string(),
        input: crate::turn::TurnInput::text("hello"),
        admission_id: None,
        cancel: CancellationToken::new(),
        cancel_reason: std::sync::Arc::new(std::sync::Mutex::new(None)),
        events,
        clarify_available: true,
        options: TurnOptions::default(),
        notice: false,
    };
    let runtime = harness.runtime();
    let mut state = super::TurnState::new("turn".to_string(), None, 4);
    state.iteration = 1;
    assert_eq!(harness.session.queue_steering("use the other file"), 1);
    let turn = crate::provider::AssistantTurn {
        text: "the answer".to_string(),
        reasoning_content: None,
        reasoning_carrier: None,
        tool_calls: Vec::new(),
        tool_calls_complete: true,
        finish_reason: crate::provider::FinishReason::Stop,
        usage: None,
    };
    let step = super::handle_assistant_turn(
        &ctx,
        &harness.session,
        &store,
        &mut state,
        &runtime,
        turn,
        &crate::tools::ToolCatalog::default(),
    )
    .await;
    assert!(
        matches!(step, super::TurnStep::Continue),
        "the final answer must not end the turn while a correction is queued"
    );
    assert!(state.final_message_id.is_none());
    let messages = harness.session.messages_snapshot();
    let last = messages.last().expect("history is not empty");
    assert_eq!(last.role, "user");
    assert!(
        last.content.contains("use the other file"),
        "{}",
        last.content
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_fallback_ignores_notice_rows_when_locating_turn_start() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |config| {
        config.empty_response_retries = 0;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    harness
        .session
        .push_message(&store, "user", "hello")
        .await
        .unwrap();
    harness
        .session
        .push_message_meta(
            &store,
            "assistant",
            "Let me check that file.",
            Some("[]"),
            None,
            None,
            crate::store::MessageMeta {
                finish_reason: Some("tool_calls".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    harness
        .session
        .push_message_meta(
            &store,
            "user",
            "background done",
            None,
            None,
            None,
            crate::store::MessageMeta {
                finish_reason: Some("notice".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (events, _rx) = crate::turn::turn_events();
    let ctx = super::TurnContext {
        state: harness.state.clone(),
        session: harness.session.clone(),
        turn_id: "turn".to_string(),
        input: crate::turn::TurnInput::text("hello"),
        admission_id: None,
        cancel: CancellationToken::new(),
        cancel_reason: std::sync::Arc::new(std::sync::Mutex::new(None)),
        events,
        clarify_available: true,
        options: TurnOptions::default(),
        notice: false,
    };
    let runtime = harness.runtime();
    let mut state = super::TurnState::new("turn".to_string(), None, 4);
    state.tool_iterations = 1;
    let turn = crate::provider::AssistantTurn {
        text: String::new(),
        reasoning_content: None,
        reasoning_carrier: None,
        tool_calls: Vec::new(),
        tool_calls_complete: true,
        finish_reason: crate::provider::FinishReason::Stop,
        usage: None,
    };
    let step = super::handle_assistant_turn(
        &ctx,
        &harness.session,
        &store,
        &mut state,
        &runtime,
        turn,
        &crate::tools::ToolCatalog::default(),
    )
    .await;
    assert!(
        matches!(step, super::TurnStep::Finish { .. }),
        "empty retries are exhausted"
    );
    assert_eq!(
        state.final_response.as_deref(),
        Some("Let me check that file."),
        "notice row must not hide the current turn's tool preamble"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_waits_for_next_turn_when_budget_is_spent() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    harness
        .session
        .push_message(&store, "user", "hello")
        .await
        .unwrap();
    let (events, _rx) = crate::turn::turn_events();
    let ctx = super::TurnContext {
        state: harness.state.clone(),
        session: harness.session.clone(),
        turn_id: "turn".to_string(),
        input: crate::turn::TurnInput::text("hello"),
        admission_id: None,
        cancel: CancellationToken::new(),
        cancel_reason: std::sync::Arc::new(std::sync::Mutex::new(None)),
        events,
        clarify_available: true,
        options: TurnOptions::default(),
        notice: false,
    };
    let runtime = harness.runtime();
    let mut state = super::TurnState::new("turn".to_string(), None, 1);
    state.iteration = 1;
    assert_eq!(harness.session.queue_steering("use the other file"), 1);
    let turn = crate::provider::AssistantTurn {
        text: "the answer".to_string(),
        reasoning_content: None,
        reasoning_carrier: None,
        tool_calls: Vec::new(),
        tool_calls_complete: true,
        finish_reason: crate::provider::FinishReason::Stop,
        usage: None,
    };
    let step = super::handle_assistant_turn(
        &ctx,
        &harness.session,
        &store,
        &mut state,
        &runtime,
        turn,
        &crate::tools::ToolCatalog::default(),
    )
    .await;
    assert!(
        matches!(step, super::TurnStep::Finish { .. }),
        "spent budget must end this turn instead of opening another round"
    );
    let messages = harness.session.messages_snapshot();
    let last = messages.last().expect("history is not empty");
    assert_eq!(last.role, "assistant");
    assert!(
        harness
            .session
            .take_steering()
            .iter()
            .any(|text| text.contains("use the other file")),
        "unconsumed steering must remain for the next turn"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persisted_tool_calls_are_normalized_before_validation() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    let (events, _rx) = crate::turn::turn_events();
    let ctx = super::TurnContext {
        state: harness.state.clone(),
        session: harness.session.clone(),
        turn_id: "turn".to_string(),
        input: crate::turn::TurnInput::text("hello"),
        admission_id: None,
        cancel: CancellationToken::new(),
        cancel_reason: std::sync::Arc::new(std::sync::Mutex::new(None)),
        events,
        clarify_available: true,
        options: TurnOptions::default(),
        notice: false,
    };
    let runtime = harness.runtime();
    let mut state = super::TurnState::new("turn".to_string(), None, 4);
    let turn = crate::provider::AssistantTurn {
        text: String::new(),
        reasoning_content: None,
        reasoning_carrier: None,
        tool_calls: vec![
            crate::provider::ToolCall {
                id: "dup".to_string(),
                name: "ReadFile".to_string(),
                arguments: r#"{"path":"a"}"#.to_string(),
            },
            crate::provider::ToolCall {
                id: "other".to_string(),
                name: "read_file".to_string(),
                arguments: r#"{"path":"a"}"#.to_string(),
            },
            crate::provider::ToolCall {
                id: "dup".to_string(),
                name: "read_file".to_string(),
                arguments: r#"{"path":"b"}"#.to_string(),
            },
        ],
        tool_calls_complete: true,
        finish_reason: crate::provider::FinishReason::ToolCalls,
        usage: None,
    };
    let catalog = crate::tools::ToolCatalog::test_catalog(&["read_file"]);
    let step = super::handle_assistant_turn(
        &ctx,
        &harness.session,
        &store,
        &mut state,
        &runtime,
        turn,
        &catalog,
    )
    .await;
    assert!(matches!(step, super::TurnStep::Continue));

    let messages = harness.session.messages_snapshot();
    let assistant = messages
        .iter()
        .find(|row| row.role == "assistant" && row.tool_calls.is_some())
        .expect("assistant tool_calls row");
    let calls: Vec<crate::provider::ToolCall> =
        serde_json::from_str(assistant.tool_calls.as_deref().unwrap()).unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls
            .iter()
            .map(|call| call.name.as_str())
            .collect::<Vec<_>>(),
        vec!["read_file", "read_file"]
    );
    assert_eq!(calls[0].id, "dup");
    assert_eq!(calls[1].id, "dup_d2");
    let tool_ids: Vec<&str> = messages
        .iter()
        .filter(|row| row.role == "tool")
        .filter_map(|row| row.tool_call_id.as_deref())
        .collect();
    assert_eq!(tool_ids, vec!["dup", "dup_d2"]);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_fallback_does_not_reuse_the_previous_turn() {
    let first_delta = serde_json::json!({
        "content": "Let me check that file.",
        "tool_calls": [{
            "index": 0,
            "id": "call-1",
            "function": {"name": "read_file", "arguments": "{\"path\":\"x.txt\"}"}
        }]
    })
    .to_string();
    let first_body = sse(&[
        &chunk(&first_delta, "null"),
        &chunk("{}", "\"tool_calls\""),
        &usage_chunk(10, 2, 0, 0),
    ]);
    let second_delta = serde_json::json!({
        "tool_calls": [{
            "index": 0,
            "id": "call-2",
            "function": {"name": "read_file", "arguments": "{\"path\":\"x.txt\"}"}
        }]
    })
    .to_string();
    let second_body = sse(&[
        &chunk(&second_delta, "null"),
        &chunk("{}", "\"tool_calls\""),
        &usage_chunk(10, 2, 0, 0),
    ]);
    let server = spawn(vec![
        stop_stream(&first_body),
        stop_stream(&text_stream("done")),
        stop_stream(&second_body),
        stop_stream(&empty_stream()),
    ])
    .await;
    let harness = harness(server.port, |config| {
        config.empty_response_retries = 0;
    })
    .await;
    std::fs::write(harness.session.workspace().join("x.txt"), "hello").unwrap();
    let (outcome, _) = harness.run_text("first").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    let (outcome, _) = harness.run_text("second").await;
    assert_eq!(outcome.status, TurnStatus::Failed, "{outcome:?}");
    assert_eq!(outcome.final_response.as_deref(), Some("(empty)"));
    let messages = harness.session.messages_snapshot();
    let last = messages.last().expect("history is not empty");
    assert_eq!(last.content, "(empty)", "{messages:?}");
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.content == "Let me check that file.")
            .count(),
        1,
        "the previous turn's preamble must not be reused"
    );
    harness.cleanup();
}
