use super::*;
use openai_dive::v1::resources::chat::{
    ChatCompletionParametersBuilder, ChatCompletionStreamOptions, ChatMessage,
};
use openai_dive::v1::resources::shared::ReasoningEffort;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::reasoning::ReasoningCarrier;

use super::errors::{reasoning_effort_rejected, stream_options_rejected};
use super::types::{apply_delta, uses_max_completion_tokens};

fn test_config(port: u16) -> Config {
    Config {
        api_base: format!("http://127.0.0.1:{port}/v1"),
        api_key: "test".to_string(),
        model: "m".to_string(),
        workspace: std::env::temp_dir(),
        ..Config::default()
    }
}

async fn read_request(socket: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = socket.read(&mut chunk).await.unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]);
            let content_length = head.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            });
            if buf.len() >= pos + 4 + content_length.unwrap_or(0) {
                break;
            }
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

fn response(status: &str, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn sse(chunks: &[&str]) -> String {
    let mut body = String::new();
    for chunk in chunks {
        body.push_str("data: ");
        body.push_str(chunk);
        body.push_str("\n\n");
    }
    body.push_str("data: [DONE]\n\n");
    body
}

#[test]
fn retryable_statuses() {
    assert!(is_retryable_status(408));
    assert!(is_retryable_status(409));
    assert!(is_retryable_status(429));
    assert!(is_retryable_status(500));
    assert!(is_retryable_status(503));
    assert!(!is_retryable_status(400));
    assert!(!is_retryable_status(401));
    assert!(!ChatError::interrupted().is_retryable());
    let timeout = ChatError {
        kind: ChatErrorKind::Timeout,
        message: "test".to_string(),
        status: None,
        emitted: false,
        usage: None,
    };
    assert!(timeout.is_retryable());
}

#[test]
fn stream_options_request_asks_for_usage() {
    let request = ChatCompletionParametersBuilder::default()
        .model("m")
        .messages(vec![user_message("hi")])
        .stream_options(ChatCompletionStreamOptions {
            include_usage: Some(true),
            continuous_usage_stats: None,
        })
        .build()
        .unwrap();
    let value = serde_json::to_value(request).unwrap();
    assert_eq!(value["stream_options"]["include_usage"], true);
}

#[test]
fn strict_stream_options_rejection_is_detected() {
    assert!(stream_options_rejected(
        400,
        "unrecognized request argument supplied: stream_options"
    ));
    assert!(stream_options_rejected(
        422,
        "extra fields not permitted: stream_options"
    ));
    assert!(!stream_options_rejected(400, "invalid model"));
    assert!(!stream_options_rejected(500, "stream_options unsupported"));
    assert!(!stream_options_rejected(
        400,
        "stream_options is a valid field"
    ));
}

#[tokio::test]
async fn stream_finishes_after_finish_reason_without_done_or_close() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: keep-alive\r\n\r\n",
            )
            .await
            .unwrap();
        for chunk in [
            r#"data: {"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":null}]}"#,
            r#"data: {"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        ] {
            socket
                .write_all(format!("{chunk}\n\n").as_bytes())
                .await
                .unwrap();
        }
        socket.flush().await.unwrap();
        // Keep the connection open without [DONE]: the finish grace must end
        // the attempt instead of waiting for the 180s idle timeout.
        tokio::time::sleep(Duration::from_secs(15)).await;
    });

    let provider = Provider::new(&test_config(port), "m");
    let started = std::time::Instant::now();
    let turn = tokio::time::timeout(
        Duration::from_secs(6),
        provider.stream_chat(
            vec![user_message("hi")],
            None,
            None,
            None,
            &CancellationToken::new(),
            |_| {},
            |_, _| {},
        ),
    )
    .await
    .expect("the stream must finish without waiting for socket close")
    .unwrap();
    assert_eq!(turn.text, "ok");
    assert_eq!(turn.finish_reason, FinishReason::Stop);
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "finish grace took too long: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn stream_retries_without_stream_options_and_keeps_usage() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let bad = r#"{"error":{"message":"Unrecognized request argument supplied: stream_options","type":"invalid_request_error"}}"#;
    let stream = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n\
                  data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                  data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18,\"prompt_tokens_details\":{\"cached_tokens\":3},\"completion_tokens_details\":{\"reasoning_tokens\":2}}}\n\n\
                  data: [DONE]\n\n";
    tokio::spawn(async move {
        for (status, content_type, body) in [
            ("400 Bad Request", "application/json", bad),
            ("200 OK", "text/event-stream", stream),
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            let _ = tx.send(request);
            let response = response(status, content_type, body);
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            let _ = socket.shutdown().await;
        }
    });

    let provider = Provider::new(&test_config(port), "m");
    let cancel = CancellationToken::new();
    let first_err = provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            None,
            None,
            &cancel,
            |_| {},
            |_, _| {},
        )
        .await
        .expect_err("the endpoint rejects stream_options");
    assert!(rejects_stream_options(&first_err));
    assert!(!provider.stream_options_unsupported());
    // `turn_loop::retry` performs exactly this transition before retrying.
    provider.mark_stream_options_unsupported();

    let mut emitted = String::new();
    let turn = provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            None,
            None,
            &cancel,
            |delta| {
                emitted.push_str(delta);
            },
            |_, _| {},
        )
        .await
        .unwrap();

    assert_eq!(turn.text, "ok");
    assert_eq!(emitted, "ok");
    assert_eq!(turn.finish_reason, FinishReason::Stop);
    let usage = turn.usage.unwrap();
    assert_eq!(usage.total_tokens, 18);
    assert_eq!(usage.cached_tokens, 3);
    assert_eq!(usage.reasoning_tokens, 2);

    let first = rx.recv().await.unwrap();
    let second = rx.recv().await.unwrap();
    assert!(first.contains("\"stream_options\""), "{first}");
    assert!(!second.contains("\"stream_options\""), "{second}");
    let client_id = format!("pish/{}", env!("CARGO_PKG_VERSION"));
    for request in [&first, &second] {
        let lower = request.to_ascii_lowercase();
        assert!(
            lower.contains(&format!(
                "x-pish-client: {}",
                client_id.to_ascii_lowercase()
            )),
            "missing client identifier header: {request}"
        );
        assert!(
            lower.contains(&format!("user-agent: {}", client_id.to_ascii_lowercase())),
            "missing client user agent: {request}"
        );
    }
}

#[tokio::test]
async fn openrouter_reasoning_field_is_captured_once() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        let body = sse(&[
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"role":"assistant"},"finish_reason":null}]}"#,
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"reasoning":"We need","reasoning_details":[{"type":"reasoning.text","text":"We need","index":0}]},"finish_reason":null}]}"#,
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"reasoning":" compare","reasoning_content":" compare"},"finish_reason":null}]}"#,
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"9.9"},"finish_reason":null}]}"#,
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        ]);
        let response = response("200 OK", "text/event-stream", &body);
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.flush().await.unwrap();
        let _ = socket.shutdown().await;
    });

    let provider = Provider::new(&test_config(port), "m");
    let mut streamed_reasoning = String::new();
    let turn = provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            None,
            None,
            &CancellationToken::new(),
            |_| {},
            |delta, _| streamed_reasoning.push_str(delta),
        )
        .await
        .unwrap();
    assert_eq!(
        turn.reasoning_content.as_deref(),
        Some("We need compare"),
        "delta.reasoning must feed the replayable reasoning chain"
    );
    assert_eq!(
        turn.reasoning_carrier,
        Some(ReasoningCarrier::Content),
        "a mirrored reasoning_content chunk upgrades the carrier"
    );
    assert_eq!(streamed_reasoning, "We need compare");
    assert_eq!(turn.text, "9.9");
}

#[test]
fn all_carrier_replays_reasoning_on_both_wire_fields() {
    let message = assistant_message("answer", Some("because"), Some(ReasoningCarrier::All));
    let wire = serde_json::to_value(&message).unwrap();
    assert_eq!(wire["reasoning"], "because");
    assert_eq!(wire["reasoning_content"], "because");
    let ChatMessage::Assistant {
        reasoning,
        reasoning_content,
        ..
    } = message
    else {
        panic!("expected assistant");
    };
    assert_eq!(reasoning.as_deref(), Some("because"));
    assert_eq!(reasoning_content.as_deref(), Some("because"));
}

#[test]
fn reasoning_carrier_follows_the_field_that_supplied_text() {
    let mut text = String::new();
    let mut reasoning_text = String::new();
    let mut carrier = None;
    let mut calls = Vec::new();
    let mut emitted = false;
    let mut no_text = |_: &str| {};
    let mut no_reasoning = |_: &str, _: ReasoningCarrier| {};

    apply_delta(
        None,
        Some("from reasoning".to_string()),
        None,
        None,
        &mut text,
        &mut reasoning_text,
        &mut carrier,
        &mut calls,
        &mut emitted,
        &mut no_text,
        &mut no_reasoning,
    );
    assert_eq!(carrier, Some(ReasoningCarrier::Reasoning));
    assert_eq!(reasoning_text, "from reasoning");

    apply_delta(
        None,
        Some("ignored mirror".to_string()),
        Some("from content".to_string()),
        None,
        &mut text,
        &mut reasoning_text,
        &mut carrier,
        &mut calls,
        &mut emitted,
        &mut no_text,
        &mut no_reasoning,
    );
    assert_eq!(carrier, Some(ReasoningCarrier::Content));
    assert_eq!(reasoning_text, "from reasoningfrom content");
}

#[test]
fn provider_reasoning_rejection_detection() {
    assert!(reasoning_effort_rejected(
        400,
        "unrecognized request argument supplied: reasoning_effort"
    ));
    assert!(reasoning_effort_rejected(
        422,
        "reasoning effort is not supported for this model"
    ));
    assert!(!reasoning_effort_rejected(
        400,
        "reasoning_effort is a valid field"
    ));
    assert!(!reasoning_effort_rejected(
        500,
        "reasoning_effort unsupported"
    ));
}

#[test]
fn provider_reasoning_model_families_use_max_completion_tokens() {
    assert!(uses_max_completion_tokens("gpt-5-mini"));
    assert!(uses_max_completion_tokens("GPT-5"));
    assert!(uses_max_completion_tokens("o3-mini"));
    assert!(uses_max_completion_tokens("openai/o4-mini"));
    assert!(!uses_max_completion_tokens("gpt-4o"));
    assert!(!uses_max_completion_tokens("claude-sonnet-4"));
}

#[tokio::test]
async fn provider_reasoning_effort_is_dropped_after_a_rejection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let bad = r#"{"error":{"message":"Unrecognized request argument supplied: reasoning_effort","type":"invalid_request_error"}}"#;
    let stream = sse(&[
        r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":null}]}"#,
        r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
    ]);
    tokio::spawn(async move {
        for (status, content_type, body) in [
            ("400 Bad Request", "application/json", bad),
            ("200 OK", "text/event-stream", stream.as_str()),
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            let _ = tx.send(request);
            socket
                .write_all(response(status, content_type, body).as_bytes())
                .await
                .unwrap();
            socket.flush().await.unwrap();
            let _ = socket.shutdown().await;
        }
    });

    let provider = Provider::new(&test_config(port), "m");
    let cancel = CancellationToken::new();
    let first_err = provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            None,
            Some(ReasoningEffort::High),
            &cancel,
            |_| {},
            |_, _| {},
        )
        .await
        .expect_err("the endpoint rejects reasoning_effort");
    assert!(rejects_reasoning_effort(&first_err));
    assert!(!provider.reasoning_unsupported());
    // `turn_loop::retry` performs exactly this transition before retrying.
    provider.mark_reasoning_unsupported();

    let turn = provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            None,
            Some(ReasoningEffort::High),
            &cancel,
            |_| {},
            |_, _| {},
        )
        .await
        .unwrap();
    assert_eq!(turn.text, "ok");

    let first = rx.recv().await.unwrap();
    let second = rx.recv().await.unwrap();
    assert!(first.contains("\"reasoning_effort\":\"high\""), "{first}");
    assert!(!second.contains("reasoning_effort"), "{second}");
}

#[tokio::test]
async fn provider_reasoning_models_send_max_completion_tokens() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let stream = sse(&[
        r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]}"#,
    ]);
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = read_request(&mut socket).await;
        let _ = tx.send(request);
        socket
            .write_all(response("200 OK", "text/event-stream", &stream).as_bytes())
            .await
            .unwrap();
        socket.flush().await.unwrap();
        let _ = socket.shutdown().await;
    });

    let provider = Provider::new(&test_config(port), "gpt-5-mini");
    provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            Some(64),
            None,
            &CancellationToken::new(),
            |_| {},
            |_, _| {},
        )
        .await
        .unwrap();
    let request = rx.recv().await.unwrap();
    assert!(
        request.contains("\"max_completion_tokens\":64"),
        "{request}"
    );
    assert!(
        !request.contains("\"max_tokens\""),
        "deprecated max_tokens must not be sent: {request}"
    );
}

#[tokio::test]
async fn incomplete_tool_calls_are_returned_not_hidden() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        let body = sse(&[
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"working"},"finish_reason":null}]}"#,
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"read_file","arguments":"{\"path\":"}}]},"finish_reason":null}]}"#,
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"length"}]}"#,
        ]);
        let response = response("200 OK", "text/event-stream", &body);
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.flush().await.unwrap();
        let _ = socket.shutdown().await;
    });

    let provider = Provider::new(&test_config(port), "m");
    let turn = provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            Some(8_192),
            None,
            &CancellationToken::new(),
            |_| {},
            |_, _| {},
        )
        .await
        .unwrap();
    assert_eq!(turn.text, "working");
    assert!(!turn.tool_calls_complete);
    assert_eq!(turn.finish_reason, FinishReason::Length);
    assert_eq!(turn.tool_calls.len(), 1);
}

#[tokio::test]
async fn repeated_tool_name_fragments_do_not_duplicate_the_name() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        // Same call and index, with the provider resending the complete name
        // on the argument fragment (observed with this gateway's SSE).
        let body = sse(&[
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"terminal"}}]},"finish_reason":null}]}"#,
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"terminal","arguments":"{\"command\":\"uname -a\"}"}}]},"finish_reason":null}]}"#,
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
        ]);
        let response = response("200 OK", "text/event-stream", &body);
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.flush().await.unwrap();
        let _ = socket.shutdown().await;
    });

    let provider = Provider::new(&test_config(port), "m");
    let turn = provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            None,
            None,
            &CancellationToken::new(),
            |_| {},
            |_, _| {},
        )
        .await
        .unwrap();
    assert!(turn.tool_calls_complete);
    assert_eq!(turn.tool_calls.len(), 1);
    assert_eq!(turn.tool_calls[0].name, "terminal");
    assert_eq!(turn.tool_calls[0].arguments, r#"{"command":"uname -a"}"#);
}

#[tokio::test]
async fn missing_finish_reason_rejects_content_only_streams() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        let body = sse(&[
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"half"},"finish_reason":null}]}"#,
        ]);
        let response = response("200 OK", "text/event-stream", &body);
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.flush().await.unwrap();
        let _ = socket.shutdown().await;
    });

    let provider = Provider::new(&test_config(port), "m");
    let result = provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            None,
            None,
            &CancellationToken::new(),
            |_| {},
            |_, _| {},
        )
        .await;
    assert!(
        matches!(&result, Err(err) if err.kind == ChatErrorKind::Stream && err.emitted),
        "{result:?}"
    );
}

#[tokio::test]
async fn missing_finish_reason_keeps_tool_fragments_for_truncation() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        let body = sse(&[
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"read_file","arguments":"{\"path\":\"a\"}"}}]},"finish_reason":null}]}"#,
        ]);
        let response = response("200 OK", "text/event-stream", &body);
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.flush().await.unwrap();
        let _ = socket.shutdown().await;
    });

    let provider = Provider::new(&test_config(port), "m");
    let turn = provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            None,
            None,
            &CancellationToken::new(),
            |_| {},
            |_, _| {},
        )
        .await
        .unwrap();
    assert_eq!(turn.tool_calls.len(), 1);
    assert!(!turn.tool_calls_complete);
    assert_eq!(turn.finish_reason, FinishReason::Other("none".to_string()));
}

#[tokio::test]
async fn stream_errors_after_finish_reason_keep_the_turn() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        let content = r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"done"},"finish_reason":null}]}"#;
        let finish = r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#;
        let body = format!("data: {content}\n\ndata: {finish}\n\n");
        // Declare more bytes than are sent, so the client reports a
        // transport error after it has already parsed the finish reason.
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len() + 64,
            body
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = socket.shutdown().await;
    });

    let provider = Provider::new(&test_config(port), "m");
    let turn = provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            None,
            None,
            &CancellationToken::new(),
            |_| {},
            |_, _| {},
        )
        .await
        .expect("a named finish reason makes the turn complete");
    assert_eq!(turn.text, "done");
    assert_eq!(turn.finish_reason, FinishReason::Stop);
}

#[tokio::test]
async fn api_errors_are_mapped_without_provider_retry() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = read_request(&mut socket).await;
        let _ = tx.send(request);
        let body = r#"{"error":{"message":"invalid model","type":"invalid_request_error"}}"#;
        let response = response("400 Bad Request", "application/json", body);
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.flush().await.unwrap();
        // Keep the socket open briefly so the client can read the body; an
        // early close surfaces on Windows as a transport error.
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(socket);
        // The 400 is not retryable: no second connection must arrive.
        assert!(
            tokio::time::timeout(Duration::from_millis(250), listener.accept())
                .await
                .is_err(),
            "provider retried a non-retryable API error"
        );
    });

    let provider = Provider::new(&test_config(port), "m");
    let result = provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            None,
            None,
            &CancellationToken::new(),
            |_| {},
            |_, _| {},
        )
        .await;
    let request = rx.recv().await.unwrap_or_default();
    assert!(
        request.contains("hi"),
        "request did not reach the server: {request}"
    );
    let err = result.unwrap_err();
    assert_eq!(err.kind, ChatErrorKind::Api, "{}", err.message);
    assert_eq!(err.status, Some(400));
    assert!(err.message.contains("invalid model"), "{}", err.message);
    assert!(!err.emitted);
}

#[tokio::test(start_paused = true)]
async fn stream_times_out_on_hung_provider() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        std::future::pending::<()>().await;
    });

    let provider = Provider::new(&test_config(port), "m");
    let result = provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            None,
            None,
            &CancellationToken::new(),
            |_| {},
            |_, _| {},
        )
        .await;
    assert!(
        matches!(&result, Err(err) if err.kind == ChatErrorKind::Timeout),
        "{result:?}"
    );
}

#[tokio::test]
async fn complete_returns_real_usage() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        let body = sse(&[
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"summary"},"finish_reason":null}]}"#,
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[],"usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}}"#,
        ]);
        let response = response("200 OK", "text/event-stream", &body);
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.flush().await.unwrap();
        let _ = socket.shutdown().await;
    });

    let provider = Provider::new(&test_config(port), "m");
    let (text, usage) = provider
        .complete(vec![user_message("summarize")], &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(text, "summary");
    assert_eq!(usage.map(|usage| usage.total_tokens), Some(8));
}
