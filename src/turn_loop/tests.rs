use super::test_support::*;
use super::tool_batch::{self, ToolStatus};
use super::validation::ValidCall;
use super::{TurnExitReason, TurnOptions, TurnStatus};
use crate::compression::{self, CompactionPhase};
use crate::store::AdmissionStatus;
use crate::turn::TurnEvent;
use crate::usage::ModelPrice;
use tokio_util::sync::CancellationToken;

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
        origin: None,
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
        summary_request.contains("Summarize this conversation transcript"),
        "{summary_request}"
    );
    let main_request = requests.recv().await.expect("main request");
    assert!(
        !main_request.contains("Summarize this conversation transcript"),
        "{main_request}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compression_repeats_until_progress_stalls() {
    // A big protected first user turn forces the first pass to leave the budget
    // over the trigger; the second pass reclaims almost nothing, so the loop
    // must stop instead of summarizing forever.
    let server = spawn(vec![
        stop_stream(&text_stream("summary-one")),
        stop_stream(&text_stream("s")),
        stop_stream(&text_stream("done")),
    ])
    .await;
    let harness = harness(server.port, |config| {
        config.context_window = 200_000;
        config.compression_threshold = 0.05;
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
                if status == "blocked"
                    && error.as_deref() == Some("compression made insufficient progress")
        )),
        "the progress gate must stop further passes: {events:?}"
    );

    let mut requests = server.requests;
    for pass in 1..=2 {
        let request = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
            .await
            .unwrap_or_else(|_| panic!("summary request {pass} missing"))
            .expect("summary request");
        assert!(
            request.contains("Summarize this conversation transcript"),
            "pass {pass}: {request}"
        );
    }
    let main_request = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
        .await
        .expect("main request missing")
        .expect("main request");
    assert!(
        !main_request.contains("Summarize this conversation transcript"),
        "{main_request}"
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
    let results =
        tool_batch::execute(&runtime, calls, &CancellationToken::new(), &events, "t1").await;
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
    // Both parallel reads start before either completes.
    assert!(
        matches!(&events[0], TurnEvent::ToolStarted { call_id, .. } if call_id == "call-a")
            && matches!(&events[1], TurnEvent::ToolStarted { call_id, .. } if call_id == "call-b"),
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
    let results = tool_batch::execute(&runtime, calls, &cancel, &events, "t1").await;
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
    store
        .mark_admission_started(&admission_id, "turn-1")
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
