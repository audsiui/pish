use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use tokio_util::sync::CancellationToken;

use crate::config::{Config, CronConfig, TelegramConfig};
use crate::cron::jobs::{self, NewJob};
use crate::cron::service::{CronService, CronTrigger};
use crate::daemon::{AdapterHealth, AppState};
use crate::notifications::NewNotification;
use crate::paths::PishPaths;
use crate::process::ProcessRegistry;
use crate::session::SessionManager;
use crate::store::{MessageMeta, MessageRow, NewTodo, Store};
use crate::turn::{TOOL_OUTPUT_MAX_CHARS, ToolOutput, tool_output_preview};
use crate::update::UpdateInfo;
use crate::webui::auth::{self, AuthState};
use crate::webui::gateway;
use crate::webui::hub::WebuiHub;
use crate::webui::protocol::{
    AssistantPart, AssistantState, AttachmentInfo, AttachmentKind, AttachmentPreviewKind,
    ChatMessage, ClarifyReason, ClarifyState, ContextUsageSource, ConversationEvent,
    ConversationMeta, NoticeTone, ToolStatus, UserMessage, UserRole,
};
use crate::webui::view;

#[test]
fn auth_sessions_and_single_use_tickets() {
    let auth = AuthState::new("secret-token".to_string());
    assert!(auth.token_matches(" secret-token "));
    assert!(!auth.token_matches("wrong"));
    assert!(!auth.token_matches(""));

    let session = auth.create_session();
    assert!(auth.verify_session(&session));
    auth.remove_session(&session);
    assert!(!auth.verify_session(&session));

    let (ticket, ttl) = auth.mint_ticket();
    assert_eq!(ttl, 30);
    assert!(auth.consume_ticket(&ticket));
    assert!(!auth.consume_ticket(&ticket));
    assert!(!auth.consume_ticket("missing"));
}

#[test]
fn auth_sessions_survive_restart_and_follow_the_token() {
    let dir = temp_webui_dir("auth-persist");
    let path = dir.join("webui.sessions.json");
    let first = AuthState::persistent("token-a".to_string(), path.clone());
    let session = first.create_session();
    assert!(first.verify_session(&session));
    drop(first);

    let restarted = AuthState::persistent("token-a".to_string(), path.clone());
    assert!(
        restarted.verify_session(&session),
        "a restarted daemon with the same token keeps the login session"
    );
    restarted.remove_session(&session);
    drop(restarted);
    let after_logout = AuthState::persistent("token-a".to_string(), path.clone());
    assert!(!after_logout.verify_session(&session));

    let rotated = AuthState::persistent("token-b".to_string(), path.clone());
    let rotated_session = rotated.create_session();
    drop(rotated);
    assert!(
        AuthState::persistent("token-b".to_string(), path.clone()).verify_session(&rotated_session)
    );
    assert!(
        !AuthState::persistent("token-a".to_string(), path).verify_session(&rotated_session),
        "a different login token must not accept another token's sessions"
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn effective_reasoning_falls_back_to_global_default() {
    use crate::reasoning::ReasoningLevel;
    assert_eq!(
        view::effective_reasoning(None, Some(ReasoningLevel::Max)),
        ReasoningLevel::Max
    );
    assert_eq!(
        view::effective_reasoning(Some("auto"), Some(ReasoningLevel::Max)),
        ReasoningLevel::Max
    );
    assert_eq!(
        view::effective_reasoning(Some("low"), Some(ReasoningLevel::Max)),
        ReasoningLevel::Low
    );
    assert_eq!(view::effective_reasoning(None, None), ReasoningLevel::Auto);
}

#[test]
fn background_process_display_strips_origin_assignment() {
    let make = |command: &str| crate::process::ProcessInfo {
        id: "proc-1".to_string(),
        command: command.to_string(),
        pid: Some(42),
        status: crate::process::ProcessStatus::Running,
        exit_code: None,
        started_at: "2026-01-01T00:00:00Z".to_string(),
    };
    let windows = view::background_process_info(&make(
        "$env:PISH_ORIGIN = 'webui:abc';\nWrite-Output 'hello'",
    ));
    assert_eq!(windows.command, "Write-Output 'hello'");
    let unix =
        view::background_process_info(&make("export PISH_ORIGIN='telegram:42';\necho hello"));
    assert_eq!(unix.command, "echo hello");
    let plain = view::background_process_info(&make("echo hello"));
    assert_eq!(plain.command, "echo hello");
}

#[tokio::test]
async fn hub_tracks_replay_window_and_live_parts() {
    let hub = WebuiHub::new();
    let id = "conv-1";
    hub.publish_event(
        id,
        ConversationEvent::UserMessage {
            message: UserMessage {
                id: "u1".to_string(),
                role: UserRole::User,
                text: "hello".to_string(),
                at: "2026-01-01T00:00:00Z".to_string(),
                attachments: Vec::new(),
            },
        },
    )
    .await;
    hub.publish_event(
        id,
        ConversationEvent::AssistantStarted {
            message_id: "a1".to_string(),
            turn_id: "t1".to_string(),
        },
    )
    .await;
    hub.publish_event(
        id,
        ConversationEvent::TextDelta {
            message_id: "a1".to_string(),
            delta: "hi".to_string(),
        },
    )
    .await;
    hub.publish_event(
        id,
        ConversationEvent::TextDelta {
            message_id: "a1".to_string(),
            delta: " there".to_string(),
        },
    )
    .await;

    let (latest, replay, gap) = hub.subscribe_cursor(id, Some(1), Some(hub.epoch()));
    assert_eq!(latest, 4);
    assert!(!gap);
    assert_eq!(
        replay.iter().map(|entry| entry.seq).collect::<Vec<_>>(),
        vec![2, 3, 4]
    );

    let (_, replay, gap) = hub.subscribe_cursor(id, Some(0), Some(hub.epoch()));
    assert!(!gap);
    assert_eq!(replay.len(), 4);

    let live = hub.live(id).expect("live conversation");
    assert_eq!(live.assistant.id, "a1");
    match &live.assistant.parts[0] {
        AssistantPart::Text { text } => assert_eq!(text, "hi there"),
        other => panic!("unexpected part: {other:?}"),
    }

    hub.publish_event(
        id,
        ConversationEvent::AttachmentAdded {
            message_id: "a1".to_string(),
            attachment: AttachmentInfo {
                id: "f1".to_string(),
                name: "report.txt".to_string(),
                mime: "text/plain".to_string(),
                size: 5,
                kind: AttachmentKind::File,
                url: "/api/conversations/conv-1/attachments/f1".to_string(),
                width: None,
                height: None,
                preview_kind: Some(AttachmentPreviewKind::Text),
            },
        },
    )
    .await;
    assert_eq!(hub.live(id).unwrap().assistant.attachments.len(), 1);

    for _ in 0..600 {
        hub.publish_event(id, ConversationEvent::QueueUpdated { queue: Vec::new() })
            .await;
    }
    let (latest, replay, gap) = hub.subscribe_cursor(id, Some(1), Some(hub.epoch()));
    assert!(latest > 600);
    assert!(gap);
    assert!(replay.is_empty());

    hub.publish_event(
        id,
        ConversationEvent::Completed {
            message_id: "a1".to_string(),
        },
    )
    .await;
    assert!(hub.live(id).is_none());
}

#[tokio::test]
async fn hub_requires_snapshot_for_unknown_or_ahead_cursor() {
    let hub = WebuiHub::new();
    let epoch = hub.epoch().to_string();
    let id = "conv-empty";

    let (latest, replay, gap) = hub.subscribe_cursor(id, Some(0), Some(&epoch));
    assert_eq!((latest, replay.len(), gap), (0, 0, true));
    let (latest, replay, gap) = hub.subscribe_cursor(id, None, Some(&epoch));
    assert_eq!((latest, replay.len(), gap), (0, 0, false));

    hub.ensure_stream(id);
    let (latest, replay, gap) = hub.subscribe_cursor(id, Some(0), Some(&epoch));
    assert_eq!((latest, replay.len(), gap), (0, 0, false));

    let with_events = "conv-events";
    hub.publish_event(
        with_events,
        ConversationEvent::TodoUpdated { todos: Vec::new() },
    )
    .await;
    let (latest, replay, gap) = hub.subscribe_cursor(with_events, Some(2), Some(&epoch));
    assert_eq!((latest, replay.len(), gap), (1, 0, true));
}

#[tokio::test]
async fn hub_rejects_cursor_from_previous_run_epoch() {
    let old_hub = WebuiHub::new();
    let old_epoch = old_hub.epoch().to_string();
    old_hub
        .publish_event(
            "conv-redo",
            ConversationEvent::TodoUpdated { todos: Vec::new() },
        )
        .await;

    let new_hub = WebuiHub::new();
    let new_epoch = new_hub.epoch().to_string();
    assert_ne!(old_epoch, new_epoch);
    // Another client reconnects first and establishes the restarted stream at seq 0.
    new_hub.ensure_stream("conv-redo");
    let (latest, replay, gap) = new_hub.subscribe_cursor("conv-redo", Some(0), Some(&old_epoch));
    assert_eq!((latest, replay.len(), gap), (0, 0, true));
    let (_, replay, gap) = new_hub.subscribe_cursor("conv-redo", Some(0), None);
    assert!(gap);
    assert!(replay.is_empty());

    // Even once the new run reaches the old cursor, the stale epoch is a gap.
    new_hub
        .publish_event(
            "conv-redo",
            ConversationEvent::TodoUpdated { todos: Vec::new() },
        )
        .await;
    let (latest, replay, gap) = new_hub.subscribe_cursor("conv-redo", Some(1), Some(&old_epoch));
    assert_eq!((latest, replay.len(), gap), (1, 0, true));

    // The current epoch still gets delta replay without forcing a snapshot.
    let (latest, replay, gap) = new_hub.subscribe_cursor("conv-redo", Some(0), Some(&new_epoch));
    assert_eq!((latest, replay.len(), gap), (1, 1, false));
    let (_, replay, gap) = new_hub.subscribe_cursor("conv-redo", Some(1), Some(&new_epoch));
    assert!(!gap);
    assert!(replay.is_empty());
}

#[tokio::test]
async fn hub_live_activity_clears_when_output_arrives() {
    use crate::webui::protocol::AssistantActivity;

    let hub = WebuiHub::new();
    let id = "conv-activity";
    hub.publish_event(
        id,
        ConversationEvent::AssistantStarted {
            message_id: "a1".to_string(),
            turn_id: "t1".to_string(),
        },
    )
    .await;
    let activity = AssistantActivity::Waiting {
        started_at_ms: 1_700_000_000_000,
    };
    hub.publish_event(
        id,
        ConversationEvent::Activity {
            message_id: "a1".to_string(),
            activity: Some(activity.clone()),
        },
    )
    .await;
    assert_eq!(
        hub.live(id).expect("live").assistant.activity,
        Some(activity)
    );

    hub.publish_event(
        id,
        ConversationEvent::Notice {
            message_id: "a1".to_string(),
            tone: NoticeTone::Info,
            text: "上下文已压缩".to_string(),
        },
    )
    .await;
    let live = hub.live(id).expect("live");
    assert!(live.assistant.activity.is_none());
    assert!(matches!(
        live.assistant.parts.last(),
        Some(AssistantPart::Notice { .. })
    ));

    hub.publish_event(
        id,
        ConversationEvent::Activity {
            message_id: "a1".to_string(),
            activity: Some(AssistantActivity::Compacting {
                phase: "pre_api".to_string(),
                before_tokens: 100,
                attempt: 1,
                max_attempts: 3,
                started_at_ms: 1_700_000_000_000,
            }),
        },
    )
    .await;
    hub.publish_event(
        id,
        ConversationEvent::TextDelta {
            message_id: "a1".to_string(),
            delta: "hello".to_string(),
        },
    )
    .await;
    assert!(hub.live(id).expect("live").assistant.activity.is_none());
}

#[tokio::test]
async fn conversation_context_usage_tracks_anchor_and_appended_rows() {
    let dir = temp_webui_dir("context-usage");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let store = state.sessions.store();
    let session = state
        .sessions
        .create("m", "system prompt".to_string())
        .await
        .unwrap();
    session
        .push_message(store, "user", "hello context")
        .await
        .unwrap();

    let detail = view::conversation_detail(&state, &session).await.unwrap();
    let usage = detail.context_usage;
    assert_eq!(usage.context_window, 128_000);
    assert_eq!(usage.reserved_output_tokens, 0);
    assert_eq!(usage.compression_threshold, 64_000);
    assert_eq!(usage.source, ContextUsageSource::Estimated);
    assert_eq!(usage.message_count, 1);
    assert!(usage.tool_tokens > 0);
    assert!(
        usage.used_tokens >= usage.system_prompt_tokens + usage.tool_tokens + usage.message_tokens
    );

    let history = session.messages_snapshot();
    let last = history.last().unwrap();
    let tool_tokens =
        crate::daemon::tool_payload_for(&state, session.toolsets().as_deref(), &[]).tokens;
    let anchor = crate::compression::UsageAnchor {
        prompt_tokens: 5_000,
        completion_tokens: 120,
        base_len: history.len(),
        base_last_id: last.id.clone(),
        base_last_seq: last.seq,
        revision: crate::compression::ANCHOR_REVISION,
        system_prompt_hash: crate::compression::system_prompt_hash(&session.system_prompt()),
        tool_tokens: tool_tokens as u64,
        hint_tokens: 50,
    };
    session.set_usage_anchor(store, &anchor).await.unwrap();
    let detail = view::conversation_detail(&state, &session).await.unwrap();
    assert_eq!(detail.context_usage.source, ContextUsageSource::Provider);
    assert_eq!(detail.context_usage.used_tokens, 5_070);

    session
        .push_message(store, "user", "another message after the anchor")
        .await
        .unwrap();
    let detail = view::conversation_detail(&state, &session).await.unwrap();
    assert_eq!(
        detail.context_usage.source,
        ContextUsageSource::ProviderDelta
    );
    assert!(detail.context_usage.used_tokens > 5_070);
    assert_eq!(detail.context_usage.message_count, 2);

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn uncached_conversation_context_usage_uses_anchor_or_estimate() {
    let dir = temp_webui_dir("context-usage-uncached");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let sid = "uncached-context";
    let store = state.sessions.store();
    store
        .create_session_with_kind_channel(sid, "Context", "m", "system prompt", "user", "webui")
        .await
        .unwrap();
    let content = "x".repeat(400);
    store
        .insert_message_with_meta(
            "m1",
            sid,
            crate::store::NewMessage {
                role: "user",
                content: &content,
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            MessageMeta::default(),
        )
        .await
        .unwrap();

    let detail = view::conversation_detail_by_id(&state, sid)
        .await
        .unwrap()
        .unwrap();
    let usage = detail.context_usage;
    assert_eq!(usage.context_window, 128_000);
    assert_eq!(usage.source, ContextUsageSource::Estimated);
    assert_eq!(usage.message_count, 1);
    assert!(usage.message_tokens >= 80);
    assert!(usage.tool_tokens > 0);
    assert!(
        usage.used_tokens >= usage.system_prompt_tokens + usage.tool_tokens + usage.message_tokens
    );

    let anchor = crate::compression::UsageAnchor {
        prompt_tokens: 777,
        completion_tokens: 23,
        base_len: 1,
        base_last_id: "m1".to_string(),
        base_last_seq: 1,
        revision: crate::compression::ANCHOR_REVISION,
        system_prompt_hash: 0,
        tool_tokens: 0,
        hint_tokens: 0,
    };
    let anchor_json = serde_json::to_string(&anchor).unwrap();
    store
        .set_usage_anchor(sid, Some(&anchor_json))
        .await
        .unwrap();
    let detail = view::conversation_detail_by_id(&state, sid)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.context_usage.source, ContextUsageSource::Provider);
    assert_eq!(detail.context_usage.used_tokens, 800);

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn hub_keeps_tool_attachments_on_live_tool_part() {
    let hub = WebuiHub::new();
    let id = "conv-1";
    hub.publish_event(
        id,
        ConversationEvent::UserMessage {
            message: UserMessage {
                id: "u1".to_string(),
                role: UserRole::User,
                text: "看图".to_string(),
                at: "2026-01-01T00:00:00Z".to_string(),
                attachments: Vec::new(),
            },
        },
    )
    .await;
    hub.publish_event(
        id,
        ConversationEvent::AssistantStarted {
            message_id: "a1".to_string(),
            turn_id: "t1".to_string(),
        },
    )
    .await;
    hub.publish_event(
        id,
        ConversationEvent::ToolStarted {
            message_id: "a1".to_string(),
            call_id: "c1".to_string(),
            name: "view_image".to_string(),
            arguments: r#"{"path":"shot.png"}"#.to_string(),
            index: 1,
            total: 1,
        },
    )
    .await;
    let attachment = AttachmentInfo {
        id: "b".repeat(64),
        name: "image.png".to_string(),
        mime: "image/png".to_string(),
        size: 20,
        kind: AttachmentKind::Image,
        url: format!("/api/conversations/{id}/images/{}", "b".repeat(64)),
        width: Some(8),
        height: Some(8),
        preview_kind: Some(AttachmentPreviewKind::Image),
    };
    let output = ToolOutput {
        text: "image metadata".to_string(),
        truncated: false,
        total_chars: 14,
    };
    hub.publish_event(
        id,
        ConversationEvent::ToolCompleted {
            message_id: "a1".to_string(),
            call_id: "c1".to_string(),
            name: "view_image".to_string(),
            status: ToolStatus::Ok,
            duration_ms: 5,
            attachments: vec![attachment.clone()],
            output: Some(output.clone()),
        },
    )
    .await;
    let live = hub.live(id).expect("live conversation");
    let AssistantPart::Tool {
        attachments,
        output: part_output,
        ..
    } = &live.assistant.parts[0]
    else {
        panic!("expected tool part");
    };
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].url, attachment.url);
    assert_eq!(part_output.as_ref(), Some(&output));
}

#[test]
fn tool_output_preview_truncates_preserves_newlines_and_skips_blank() {
    assert!(tool_output_preview(" \n\t ").is_none());
    let content = format!("第一行\r\n{}\tend", "x".repeat(TOOL_OUTPUT_MAX_CHARS + 100));
    let normalized = content.replace("\r\n", "\n");
    let output = tool_output_preview(&content).expect("truncated output");
    assert!(output.truncated);
    assert!(output.text.starts_with("第一行\nxx"));
    assert_eq!(output.text.chars().count(), TOOL_OUTPUT_MAX_CHARS);
    assert_eq!(output.total_chars, normalized.chars().count() as u64);
    let control = tool_output_preview("a\u{0007}b\tc\nd").expect("sanitized output");
    assert_eq!(control.text, "a b\tc\nd");
    assert!(!control.truncated);
    assert_eq!(control.total_chars, 7);
}

#[test]
fn history_messages_merge_tool_rows_and_reasoning() {
    let user = MessageRow {
        id: "u1".to_string(),
        role: "user".to_string(),
        content: "check the repo".to_string(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        ..Default::default()
    };
    let assistant_tool = MessageRow {
        id: "a1".to_string(),
        role: "assistant".to_string(),
        content: "running shell".to_string(),
        tool_calls: Some(
            r#"[{"id":"call-1","name":"terminal","arguments":"{\"command\":\"ls -la\"}"}]"#
                .to_string(),
        ),
        reasoning_content: Some("thinking".to_string()),
        created_at: "2026-01-01T00:00:01Z".to_string(),
        ..Default::default()
    };
    let tool_result = MessageRow {
        id: "t1".to_string(),
        role: "tool".to_string(),
        content: "repo contents".to_string(),
        tool_call_id: Some("call-1".to_string()),
        tool_status: Some("ok".to_string()),
        tool_duration_ms: Some(42),
        created_at: "2026-01-01T00:00:02Z".to_string(),
        ..Default::default()
    };
    let assistant_final = MessageRow {
        id: "a2".to_string(),
        role: "assistant".to_string(),
        content: "all done".to_string(),
        created_at: "2026-01-01T00:00:03Z".to_string(),
        ..Default::default()
    };

    let messages = view::history_messages(&[
        Arc::new(user),
        Arc::new(assistant_tool),
        Arc::new(tool_result),
        Arc::new(assistant_final),
    ]);
    assert_eq!(messages.len(), 2);
    let ChatMessage::Assistant(assistant) = &messages[1] else {
        panic!("expected assistant message");
    };
    assert_eq!(assistant.id, "a1");
    assert_eq!(assistant.parts.len(), 4);
    assert!(matches!(
        &assistant.parts[0],
        AssistantPart::Reasoning { text, .. } if text == "thinking"
    ));
    assert!(matches!(
        &assistant.parts[1],
        AssistantPart::Text { text } if text == "running shell"
    ));
    match &assistant.parts[2] {
        AssistantPart::Tool {
            call_id,
            name,
            status,
            duration_ms,
            arguments,
            output,
            ..
        } => {
            assert_eq!(call_id, "call-1");
            assert_eq!(name, "terminal");
            assert_eq!(*status, ToolStatus::Ok);
            assert_eq!(*duration_ms, Some(42));
            assert_eq!(arguments, r#"{"command":"ls -la"}"#);
            let output = output.as_ref().expect("tool output");
            assert_eq!(output.text, "repo contents");
            assert!(!output.truncated);
            assert_eq!(output.total_chars, 13);
        }
        other => panic!("unexpected tool part: {other:?}"),
    }
    assert!(matches!(
        &assistant.parts[3],
        AssistantPart::Text { text } if text == "all done"
    ));
}

#[test]
fn history_strips_user_steering_prefix_for_display() {
    let row = Arc::new(MessageRow {
        id: "steer-1".to_string(),
        session_id: "s1".to_string(),
        role: "user".to_string(),
        content: "[Steering instruction]\nuse the other file".to_string(),
        finish_reason: Some("steer".to_string()),
        seq: 1,
        created_at: "2026-01-01T00:00:00.000Z".to_string(),
        ..Default::default()
    });
    let messages = view::history_messages(&[row]);
    let ChatMessage::User(user) = &messages[0] else {
        panic!("expected user message");
    };
    assert_eq!(user.text, "use the other file");
}

#[test]
fn history_hides_steering_checkpoint_rows() {
    let rows = vec![
        Arc::new(MessageRow {
            id: "u1".to_string(),
            session_id: "s1".to_string(),
            role: "user".to_string(),
            content: "hello".to_string(),
            seq: 1,
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
            ..Default::default()
        }),
        Arc::new(MessageRow {
            id: "cp1".to_string(),
            session_id: "s1".to_string(),
            role: "assistant".to_string(),
            content: "[Steering checkpoint]".to_string(),
            finish_reason: Some("steering".to_string()),
            seq: 2,
            created_at: "2026-01-01T00:00:01.000Z".to_string(),
            ..Default::default()
        }),
        Arc::new(MessageRow {
            id: "u2".to_string(),
            session_id: "s1".to_string(),
            role: "user".to_string(),
            content: "[Steering instruction]\nfix it".to_string(),
            finish_reason: Some("steer".to_string()),
            seq: 3,
            created_at: "2026-01-01T00:00:02.000Z".to_string(),
            ..Default::default()
        }),
    ];
    let messages = view::history_messages(&rows);
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(messages.iter().all(|message| match message {
        ChatMessage::Assistant(assistant) => assistant
            .parts
            .iter()
            .all(|part| !matches!(part, AssistantPart::Text { text } if text.contains("Steering checkpoint"))),
        _ => true,
    }));
}

#[test]
fn history_messages_strip_partial_markers() {
    let interrupted = MessageRow {
        id: "a1".to_string(),
        role: "assistant".to_string(),
        content: "partial answer\n\n[interrupted]".to_string(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        ..Default::default()
    };
    let next_user = MessageRow {
        id: "u1".to_string(),
        role: "user".to_string(),
        content: "try again".to_string(),
        created_at: "2026-01-01T00:00:01Z".to_string(),
        ..Default::default()
    };
    let failed = MessageRow {
        id: "a2".to_string(),
        role: "assistant".to_string(),
        content: "failed answer\n\n[failed]".to_string(),
        created_at: "2026-01-01T00:00:02Z".to_string(),
        ..Default::default()
    };
    let messages =
        view::history_messages(&[Arc::new(interrupted), Arc::new(next_user), Arc::new(failed)]);
    assert_eq!(messages.len(), 3);
    let ChatMessage::Assistant(first) = &messages[0] else {
        panic!("expected assistant message");
    };
    assert_eq!(first.state, AssistantState::Interrupted);
    assert_eq!(first.parts.len(), 2);
    assert!(matches!(
        &first.parts[0],
        AssistantPart::Text { text } if text == "partial answer"
    ));
    assert!(matches!(
        &first.parts[1],
        AssistantPart::Notice { tone: NoticeTone::Warn, text } if text == "本轮已中断"
    ));
    let ChatMessage::Assistant(second) = &messages[2] else {
        panic!("expected assistant message");
    };
    assert_eq!(second.state, AssistantState::Failed);
    assert!(matches!(
        &second.parts[0],
        AssistantPart::Text { text } if text == "failed answer"
    ));
    assert!(matches!(
        &second.parts[1],
        AssistantPart::Notice { tone: NoticeTone::Error, text } if text == "本轮处理失败"
    ));
}

#[test]
fn history_renders_failed_turn_boundary_as_failed_notice() {
    let user = MessageRow {
        id: "u1".to_string(),
        role: "user".to_string(),
        content: "please answer".to_string(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        ..Default::default()
    };
    let failed = MessageRow {
        id: "a1".to_string(),
        role: "assistant".to_string(),
        content: "[Previous turn ended before a reply was produced.]".to_string(),
        finish_reason: Some("failed_turn".to_string()),
        created_at: "2026-01-01T00:00:01Z".to_string(),
        ..Default::default()
    };
    let messages = view::history_messages(&[Arc::new(user), Arc::new(failed)]);
    let ChatMessage::Assistant(turn) = &messages[1] else {
        panic!("expected assistant message");
    };
    assert_eq!(turn.state, AssistantState::Failed);
    assert!(
        !turn
            .parts
            .iter()
            .any(|part| matches!(part, AssistantPart::Text { .. })),
        "internal boundary placeholder must stay hidden: {:?}",
        turn.parts
    );
    assert!(matches!(
        turn.parts.as_slice(),
        [AssistantPart::Notice { tone: NoticeTone::Error, text }]
            if text.contains("重试") && text.contains("撤回")
    ));
}

#[tokio::test]
async fn webui_conversation_rewind_archives_tail_and_returns_editor_payload() {
    let dir = temp_webui_dir("rewind");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let store = state.sessions.store();
    let first = session.push_message(store, "user", "first").await.unwrap();
    session
        .push_message(store, "assistant", "first answer")
        .await
        .unwrap();
    let second = session.push_message(store, "user", "second").await.unwrap();
    session
        .push_message_meta(
            store,
            "assistant",
            "[Previous turn ended before a reply was produced.]",
            None,
            None,
            None,
            MessageMeta {
                finish_reason: Some("failed_turn".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let mut conn = gateway::ConnState::default();
    // A busy session refuses the rewind before touching any history.
    let (events, _rx) = crate::turn::turn_events();
    assert!(matches!(
        session
            .begin_or_enqueue(
                crate::session::QueuedPrompt {
                    admission_id: uuid::Uuid::new_v4().to_string(),
                    turn_id: uuid::Uuid::new_v4().to_string(),
                    input: crate::turn::TurnInput::text("blocker"),
                    kind: crate::session::PromptKind::User,
                    created_at: crate::store::now(),
                    cancel: CancellationToken::new(),
                    events,
                    from_steer: false,
                },
                crate::session::QueuePlacement::Back,
                8,
            )
            .unwrap(),
        crate::session::StartOutcome::Started(_)
    ));
    let busy = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.rewind",
        serde_json::json!({"id": session.id}),
    )
    .await
    .unwrap_err();
    assert_eq!(busy.code, "invalid_state");
    assert!(busy.message.contains("运行"), "{}", busy.message);
    assert_eq!(session.messages_snapshot().len(), 4);
    session.finish_turn();

    let before = state.webui.subscribe_cursor(&session.id, None, None).0;
    let rewound = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.rewind",
        serde_json::json!({"id": session.id}),
    )
    .await
    .unwrap();
    assert_eq!(rewound["editorText"], "second");
    assert_eq!(rewound["archivedMessages"], 2);
    assert_eq!(session.messages_snapshot().len(), 2);
    assert_eq!(store.load_messages(&session.id).await.unwrap().len(), 2);
    // Archived rows stay in the database for search/audit.
    assert!(
        store
            .load_message(&session.id, &second.id)
            .await
            .unwrap()
            .is_some()
    );
    let (latest, replay, gap) =
        state
            .webui
            .subscribe_cursor(&session.id, Some(before), Some(state.webui.epoch()));
    assert!(!gap);
    assert_eq!(latest, before + 1);
    match &replay.last().expect("snapshot event").event {
        ConversationEvent::Snapshot { conversation } => {
            assert_eq!(conversation.messages.len(), 2);
        }
        other => panic!("expected snapshot event, got {other:?}"),
    }

    // Rewinding an explicit older user message cuts everything from that row on.
    let older = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.rewind",
        serde_json::json!({"id": session.id, "messageId": first.id}),
    )
    .await
    .unwrap();
    assert_eq!(older["editorText"], "first");
    assert_eq!(older["archivedMessages"], 2);
    assert!(session.messages_snapshot().is_empty());
    let empty = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.retry",
        serde_json::json!({"id": session.id}),
    )
    .await
    .unwrap_err();
    assert_eq!(empty.code, "invalid_state");

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_conversation_rewind_uses_user_offset_for_live_messages() {
    let dir = temp_webui_dir("rewind-offset");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let store = state.sessions.store();
    session.push_message(store, "user", "first").await.unwrap();
    session
        .push_message(store, "assistant", "first answer")
        .await
        .unwrap();
    session.push_message(store, "user", "second").await.unwrap();
    session
        .push_message(store, "assistant", "second answer")
        .await
        .unwrap();
    let mut conn = gateway::ConnState::default();
    // Live bubbles carry temporary ids; the client targets them by offset
    // counting user turns back from the newest.
    let rewound = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.rewind",
        serde_json::json!({"id": session.id, "userOffset": 1}),
    )
    .await
    .unwrap();
    assert_eq!(rewound["editorText"], "first");
    assert_eq!(rewound["archivedMessages"], 4);
    assert!(session.messages_snapshot().is_empty());
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_conversation_retry_refuses_notice_turn_instead_of_rewinding_previous_prompt() {
    let dir = temp_webui_dir("retry-notice");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let store = state.sessions.store();
    session
        .push_message(store, "user", "real question")
        .await
        .unwrap();
    session
        .push_message(store, "assistant", "real answer")
        .await
        .unwrap();
    session
        .push_message_meta(
            store,
            "user",
            "background notice",
            None,
            None,
            None,
            MessageMeta {
                finish_reason: Some("notice".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    session
        .push_message_meta(
            store,
            "assistant",
            "[Previous turn ended before a reply was produced.]",
            None,
            None,
            None,
            MessageMeta {
                finish_reason: Some("failed_turn".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let before: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    let mut conn = gateway::ConnState::default();
    for method in ["conversation.retry", "conversation.rewind"] {
        let error = gateway::handle_request(
            &state,
            &mut conn,
            method,
            serde_json::json!({"id": session.id}),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "invalid_state", "{method}: {}", error.message);
        assert!(
            error.message.contains("后台通知"),
            "{method}: {}",
            error.message
        );
    }
    let after: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    assert_eq!(after, before, "refused retry must keep the transcript");
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_conversation_retry_does_not_rewind_on_replayed_submission_id() {
    let dir = temp_webui_dir("retry-replay");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let store = state.sessions.store();
    session.push_message(store, "user", "first").await.unwrap();
    session
        .push_message(store, "assistant", "first answer")
        .await
        .unwrap();
    session.push_message(store, "user", "second").await.unwrap();
    session
        .push_message_meta(
            store,
            "assistant",
            "[Previous turn ended before a reply was produced.]",
            None,
            None,
            None,
            MessageMeta {
                finish_reason: Some("failed_turn".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let admission_id = uuid::Uuid::new_v4().to_string();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &admission_id,
            session_id: &session.id,
            submission_id: "retry-replay-1",
            text: "second",
            origin: Some("webui:test"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    store
        .mark_admission_started(&admission_id, "turn-replay-1")
        .await
        .unwrap();
    store
        .finish_admission(
            &admission_id,
            crate::store::AdmissionStatus::Completed,
            "completed",
            None,
        )
        .await
        .unwrap();
    let before: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    let mut conn = gateway::ConnState::default();
    let replayed = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.retry",
        serde_json::json!({
            "id": session.id,
            "submissionId": "retry-replay-1",
        }),
    )
    .await
    .unwrap();
    assert_eq!(replayed["admissionId"], admission_id);
    assert_eq!(replayed["turnId"], "turn-replay-1");
    assert_eq!(replayed["queued"], false);
    let after: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    assert_eq!(after, before, "replayed retry must not archive history");
    assert_eq!(store.load_messages(&session.id).await.unwrap().len(), 4);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webui_conversation_retry_rewinds_and_resends_latest_prompt() {
    use crate::turn_loop::test_support::{spawn, stop_stream, text_stream};
    let dir = temp_webui_dir("retry");
    let server = spawn(vec![stop_stream(&text_stream("fresh reply"))]).await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{}/v1", server.port);
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let store = state.sessions.store();
    session.push_message(store, "user", "first").await.unwrap();
    session
        .push_message(store, "assistant", "first answer")
        .await
        .unwrap();
    let second = session.push_message(store, "user", "second").await.unwrap();
    session
        .push_message_meta(
            store,
            "assistant",
            "[Previous turn ended before a reply was produced.]",
            None,
            None,
            None,
            MessageMeta {
                finish_reason: Some("failed_turn".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let mut conn = gateway::ConnState::default();
    let started = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.retry",
        serde_json::json!({"id": session.id}),
    )
    .await
    .unwrap();
    assert_eq!(started["queued"], false, "{started}");
    assert_eq!(started["steered"], false, "{started}");
    assert!(
        started["admissionId"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let rows = store.load_messages(&session.id).await.unwrap();
        let done = rows
            .iter()
            .any(|row| row.role == "assistant" && row.content.contains("fresh reply"));
        if done && !session.is_busy() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("retried turn did not finish: {rows:?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let rows = store.load_messages(&session.id).await.unwrap();
    let contents: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| (row.role.as_str(), row.content.as_str()))
        .collect();
    assert_eq!(
        contents,
        vec![
            ("user", "first"),
            ("assistant", "first answer"),
            ("user", "second"),
            ("assistant", "fresh reply"),
        ]
    );
    // The old failed turn is archived, not deleted.
    assert!(
        store
            .load_message(&session.id, &second.id)
            .await
            .unwrap()
            .is_some()
    );

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webui_conversation_retry_after_interruption_resolves_unknown_and_resends_prompt() {
    use crate::turn_loop::test_support::{spawn, stop_stream, text_stream};
    let dir = temp_webui_dir("retry-recovery");
    let server = spawn(vec![stop_stream(&text_stream("fresh reply"))]).await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{}/v1", server.port);
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    session.push_message(&store, "user", "first").await.unwrap();
    session
        .push_message(&store, "assistant", "first answer")
        .await
        .unwrap();
    let crash_id = uuid::Uuid::new_v4().to_string();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &crash_id,
            session_id: &id,
            submission_id: "crashed-1",
            text: "second",
            origin: Some("webui:test"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    store
        .mark_admission_started(&crash_id, "turn-crashed")
        .await
        .unwrap();
    let second = session
        .push_message(&store, "user", "second")
        .await
        .unwrap();
    let report = store.recover_turn_runtime().await.unwrap();
    assert_eq!(report.paused_sessions, vec![id.clone()]);

    // Simulate daemon restart: the cached session is gone and reloads paused.
    drop(session);
    assert!(state.sessions.forget(&id));
    let session = state.sessions.resume(&id).await.unwrap();
    assert!(session.is_queue_paused());
    assert!(
        session
            .messages_snapshot()
            .iter()
            .any(|row| row.content == crate::store::RECOVERY_NOTICE),
        "recovery notice must be visible before retry"
    );

    let mut conn = gateway::ConnState::default();
    let started = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.retry",
        serde_json::json!({"id": id, "submissionId": "retry-recovery-1"}),
    )
    .await
    .unwrap();
    assert_eq!(started["paused"], false, "{started}");
    assert_eq!(started["queued"], false, "{started}");
    assert_eq!(
        store
            .get_admission(&crash_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::store::AdmissionStatus::Interrupted.as_str()
    );
    assert_eq!(
        store.get_session(&id).await.unwrap().unwrap().queue_paused,
        0
    );
    assert!(!session.is_queue_paused());

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let rows = store.load_messages(&id).await.unwrap();
        let done = rows
            .iter()
            .any(|row| row.role == "assistant" && row.content.contains("fresh reply"));
        if done && !session.is_busy() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("recovery retry turn did not finish: {rows:?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let rows = store.load_messages(&id).await.unwrap();
    let contents: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| (row.role.as_str(), row.content.as_str()))
        .collect();
    assert_eq!(
        contents,
        vec![
            ("user", "first"),
            ("assistant", "first answer"),
            ("user", "second"),
            ("assistant", "fresh reply"),
        ],
        "recovery notice and interrupted tail must be archived before resending"
    );
    assert!(
        store.load_message(&id, &second.id).await.unwrap().is_some(),
        "the original prompt stays archived for audit"
    );
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_conversation_retry_with_paused_queue_keeps_unknown_and_queued_message() {
    let dir = temp_webui_dir("retry-recovery-queue");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    session.push_message(&store, "user", "first").await.unwrap();
    session
        .push_message(&store, "assistant", "first answer")
        .await
        .unwrap();
    session
        .push_message(&store, "user", "second")
        .await
        .unwrap();
    let crash_id = uuid::Uuid::new_v4().to_string();
    let queued_id = uuid::Uuid::new_v4().to_string();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &crash_id,
            session_id: &id,
            submission_id: "crashed-1",
            text: "second",
            origin: Some("webui:test"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    store
        .mark_admission_started(&crash_id, "turn-crashed")
        .await
        .unwrap();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &queued_id,
            session_id: &id,
            submission_id: "queued-1",
            text: "queued follow-up",
            origin: Some("webui:test"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    let report = store.recover_turn_runtime().await.unwrap();
    assert_eq!(report.paused_sessions, vec![id.clone()]);
    drop(session);
    assert!(state.sessions.forget(&id));
    let session = state.sessions.resume(&id).await.unwrap();
    crate::daemon::restore_queued_admissions(state.clone(), report.queued)
        .await
        .unwrap();
    assert!(session.is_queue_paused());
    assert_eq!(session.queued_len(), 1);

    let before: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    let mut conn = gateway::ConnState::default();
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.retry",
        serde_json::json!({"id": id}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_state");
    assert!(error.message.contains("清空排队消息"), "{}", error.message);
    assert_eq!(
        store
            .get_admission(&crash_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::store::AdmissionStatus::Unknown.as_str(),
        "a refused retry must leave the unknown admission untouched"
    );
    assert_eq!(
        store.get_session(&id).await.unwrap().unwrap().queue_paused,
        1
    );
    assert!(session.is_queue_paused());
    assert_eq!(session.queued_len(), 1);
    assert_eq!(
        store
            .get_admission(&queued_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::store::AdmissionStatus::Queued.as_str(),
        "queued messages must not be dropped or started by a refused retry"
    );
    let after: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    assert_eq!(after, before);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webui_conversation_discard_after_interruption_resolves_unknown_and_resumes_queue() {
    use crate::turn_loop::test_support::{spawn, stop_stream, text_stream};
    let dir = temp_webui_dir("discard-recovery");
    let server = spawn(vec![stop_stream(&text_stream("queued reply"))]).await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{}/v1", server.port);
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    let crash_id = uuid::Uuid::new_v4().to_string();
    let queued_id = uuid::Uuid::new_v4().to_string();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &crash_id,
            session_id: &id,
            submission_id: "crashed-1",
            text: "crashed prompt",
            origin: Some("webui:test"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    store
        .mark_admission_started(&crash_id, "turn-crashed")
        .await
        .unwrap();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &queued_id,
            session_id: &id,
            submission_id: "queued-1",
            text: "queued follow-up",
            origin: Some("webui:test"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    let report = store.recover_turn_runtime().await.unwrap();
    assert_eq!(report.paused_sessions, vec![id.clone()]);
    drop(session);
    assert!(state.sessions.forget(&id));
    let session = state.sessions.resume(&id).await.unwrap();
    crate::daemon::restore_queued_admissions(state.clone(), report.queued)
        .await
        .unwrap();
    assert!(session.is_queue_paused());
    assert_eq!(session.queued_len(), 1);

    let mut conn = gateway::ConnState::default();
    let discarded = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.discard",
        serde_json::json!({"id": id}),
    )
    .await
    .unwrap();
    assert_eq!(discarded["ok"], true, "{discarded}");
    assert_eq!(discarded["resolved"], 1, "{discarded}");
    assert_eq!(
        store
            .get_admission(&crash_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::store::AdmissionStatus::Interrupted.as_str()
    );
    let persisted = store.get_session(&id).await.unwrap().unwrap();
    assert_eq!(persisted.queue_paused, 0);
    assert!(persisted.interrupted_at.is_none());
    assert!(!session.is_queue_paused());
    assert!(session.info().interrupted_at.is_none());

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let rows = store.load_messages(&id).await.unwrap();
        let done = rows
            .iter()
            .any(|row| row.role == "assistant" && row.content.contains("queued reply"));
        if done && !session.is_busy() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("queued follow-up did not run after discard: {rows:?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(
        store
            .get_admission(&queued_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::store::AdmissionStatus::Completed.as_str()
    );
    assert_eq!(session.queued_len(), 0);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn channel_queries_are_isolated() {
    let dir = std::env::temp_dir().join(format!("pish-webui-channels-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = crate::paths::PishPaths {
        home: dir.clone(),
        config: dir.join("config.json"),
        db: dir.join("state.db"),
        lock: dir.join("pish.lock"),
        socket: dir.join("pish.sock"),
        logs: dir.join("logs"),
        memories: dir.join("memories"),
        skills: dir.join("skills"),
        attachments: dir.join("attachments"),
    };
    let store = crate::store::Store::open(&paths).await.unwrap();
    store
        .create_session_with_kind_channel("tg", "Telegram", "m", "sys", "user", "telegram")
        .await
        .unwrap();
    store
        .create_session_with_kind_channel("web", "WebUI", "m", "sys", "user", "webui")
        .await
        .unwrap();

    let webui = store
        .list_sessions_for_channel(20, crate::store::SessionListScope::HideCron, "webui")
        .await
        .unwrap();
    assert_eq!(webui.len(), 1);
    assert_eq!(webui[0].id, "web");
    let telegram = store
        .list_sessions_for_channel(20, crate::store::SessionListScope::HideCron, "telegram")
        .await
        .unwrap();
    assert_eq!(telegram.len(), 1);
    assert_eq!(telegram[0].id, "tg");
    assert_eq!(
        store.session_channel("web").await.unwrap().as_deref(),
        Some("webui")
    );
    assert_eq!(store.session_channel("missing").await.unwrap(), None);

    store
        .insert_message_with_meta(
            "p1",
            "web",
            crate::store::NewMessage {
                role: "assistant",
                content: "预设开场",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            crate::store::MessageMeta {
                is_preset: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(store.last_message_preview("web").await.unwrap(), "");
    store
        .insert_message_with_meta(
            "r1",
            "web",
            crate::store::NewMessage {
                role: "user",
                content: "真实消息",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            crate::store::MessageMeta::default(),
        )
        .await
        .unwrap();
    assert_eq!(store.last_message_preview("web").await.unwrap(), "真实消息");
    store
        .insert_message_with_meta(
            "t1",
            "tg",
            crate::store::NewMessage {
                role: "user",
                content: "真实消息 telegram",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            crate::store::MessageMeta::default(),
        )
        .await
        .unwrap();
    store
        .insert_message_with_meta(
            "p2",
            "web",
            crate::store::NewMessage {
                role: "assistant",
                content: "隐藏预设词",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            crate::store::MessageMeta {
                is_preset: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let hits = store
        .search_messages(
            "真实消息",
            10,
            crate::store::SearchOptions {
                channel: Some("webui"),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, "web");
    let hits = store
        .search_messages(
            "真实消息",
            10,
            crate::store::SearchOptions {
                channel: Some("telegram"),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, "tg");
    let hits = store
        .search_messages(
            "隐藏预设词",
            10,
            crate::store::SearchOptions {
                channel: Some("webui"),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(hits.is_empty());
}

#[test]
fn history_messages_hide_preset_rows() {
    let preset_user = MessageRow {
        id: "p-user".to_string(),
        role: "user".to_string(),
        content: "预设用户".to_string(),
        is_preset: true,
        ..Default::default()
    };
    let preset_assistant = MessageRow {
        id: "p-assistant".to_string(),
        role: "assistant".to_string(),
        content: "预设助手".to_string(),
        is_preset: true,
        ..Default::default()
    };
    let real_user = MessageRow {
        id: "u1".to_string(),
        role: "user".to_string(),
        content: "真实问题".to_string(),
        ..Default::default()
    };
    let real_assistant = MessageRow {
        id: "a1".to_string(),
        role: "assistant".to_string(),
        content: "真实回答".to_string(),
        ..Default::default()
    };
    let messages = view::history_messages(&[
        Arc::new(preset_user),
        Arc::new(preset_assistant),
        Arc::new(real_user),
        Arc::new(real_assistant),
    ]);
    assert_eq!(messages.len(), 2);
    assert!(matches!(
        &messages[0],
        ChatMessage::User(user) if user.text == "真实问题"
    ));
    assert!(matches!(
        &messages[1],
        ChatMessage::Assistant(assistant)
            if matches!(&assistant.parts[0], AssistantPart::Text { text } if text == "真实回答")
    ));
}

#[test]
fn history_page_paginates_groups_and_renders_summary_and_notice() {
    let summary = MessageRow {
        id: "s1".to_string(),
        session_id: "s".to_string(),
        role: "summary".to_string(),
        content: "早期摘要".to_string(),
        seq: 1,
        created_at: "2026-01-01T00:00:00Z".to_string(),
        ..Default::default()
    };
    let user1 = MessageRow {
        id: "u1".to_string(),
        session_id: "s".to_string(),
        role: "user".to_string(),
        content: "第一问".to_string(),
        seq: 2,
        created_at: "2026-01-01T00:00:01Z".to_string(),
        ..Default::default()
    };
    let assistant1 = MessageRow {
        id: "a1".to_string(),
        session_id: "s".to_string(),
        role: "assistant".to_string(),
        content: "第一答".to_string(),
        seq: 3,
        created_at: "2026-01-01T00:00:02Z".to_string(),
        ..Default::default()
    };
    let user2 = MessageRow {
        id: "u2".to_string(),
        session_id: "s".to_string(),
        role: "user".to_string(),
        content: "第二问".to_string(),
        seq: 4,
        created_at: "2026-01-01T00:00:03Z".to_string(),
        ..Default::default()
    };
    let assistant2 = MessageRow {
        id: "a2".to_string(),
        session_id: "s".to_string(),
        role: "assistant".to_string(),
        content: "第二答".to_string(),
        seq: 5,
        created_at: "2026-01-01T00:00:04Z".to_string(),
        ..Default::default()
    };
    let notice = MessageRow {
        id: "n1".to_string(),
        session_id: "s".to_string(),
        role: "user".to_string(),
        content: "后台任务完成".to_string(),
        seq: 6,
        created_at: "2026-01-01T00:00:05Z".to_string(),
        finish_reason: Some("notice".to_string()),
        ..Default::default()
    };
    let assistant3 = MessageRow {
        id: "a3".to_string(),
        session_id: "s".to_string(),
        role: "assistant".to_string(),
        content: "后台结果已整理".to_string(),
        seq: 7,
        created_at: "2026-01-01T00:00:06Z".to_string(),
        ..Default::default()
    };
    let rows = [
        summary, user1, assistant1, user2, assistant2, notice, assistant3,
    ]
    .into_iter()
    .map(Arc::new)
    .collect::<Vec<_>>();
    let latest = view::history_page(&rows, None, 2);
    assert!(latest.has_more);
    assert_eq!(latest.next_before_seq, Some(4));
    assert_eq!(latest.messages.len(), 4);
    assert!(matches!(&latest.messages[0], ChatMessage::User(user) if user.text == "第二问"));
    let ChatMessage::System(notice_message) = &latest.messages[2] else {
        panic!("expected notice system message");
    };
    assert!(notice_message.text.contains("后台任务通知"));
    let older = view::history_page(&rows, latest.next_before_seq, 2);
    assert!(!older.has_more);
    assert_eq!(older.next_before_seq, None);
    assert_eq!(older.messages.len(), 3);
    let ChatMessage::System(summary_message) = &older.messages[0] else {
        panic!("expected summary system message");
    };
    assert!(summary_message.text.contains("上下文摘要"));
}

#[test]
fn history_restores_clarify_cards_and_hides_raw_json_tool() {
    let assistant = MessageRow {
        id: "a1".to_string(),
        session_id: "s".to_string(),
        role: "assistant".to_string(),
        content: String::new(),
        tool_calls: Some(
            r#"[{"id":"call-1","name":"clarify","arguments":"{\"questions\":[{\"question\":\"选哪个？\",\"choices\":[\"A\",\"B\"],\"multi_select\":false}]}"}]"#
                .to_string(),
        ),
        seq: 2,
        created_at: "2026-01-01T00:00:01Z".to_string(),
        ..Default::default()
    };
    let tool = MessageRow {
        id: "t1".to_string(),
        session_id: "s".to_string(),
        role: "tool".to_string(),
        content: r#"{"responses":[{"question":"选哪个？","choices_offered":["A","B"],"status":"answered","user_response":"B"}],"outcome":"submitted"}"#
            .to_string(),
        tool_call_id: Some("call-1".to_string()),
        tool_status: Some("ok".to_string()),
        seq: 3,
        created_at: "2026-01-01T00:00:02Z".to_string(),
        ..Default::default()
    };
    let messages = view::history_messages(&[Arc::new(assistant), Arc::new(tool)]);
    assert_eq!(messages.len(), 1);
    let ChatMessage::Assistant(assistant) = &messages[0] else {
        panic!("expected assistant message");
    };
    assert_eq!(assistant.parts.len(), 1);
    match &assistant.parts[0] {
        AssistantPart::Clarify {
            question,
            choices,
            state,
            reason,
            detail,
            selected,
            ..
        } => {
            assert_eq!(question, "选哪个？");
            let labels = choices.as_ref().map(|items| {
                items
                    .iter()
                    .map(|item| item.label.clone())
                    .collect::<Vec<_>>()
            });
            assert_eq!(labels, Some(vec!["A".to_string(), "B".to_string()]));
            assert_eq!(*state, ClarifyState::Settled);
            assert_eq!(*reason, Some(ClarifyReason::Answered));
            assert_eq!(detail.as_deref(), Some("B"));
            assert_eq!(*selected, Some(vec![1]));
        }
        other => panic!("expected clarify part, got {other:?}"),
    }
}

#[test]
fn history_renders_file_attachments_without_exposing_local_paths() {
    let files = serde_json::to_string(&vec![crate::attachments::StoredFile {
        id: "file-1".to_string(),
        name: "report.txt".to_string(),
        mime: "text/plain".to_string(),
        size: 5,
        kind: "file".to_string(),
        width: None,
        height: None,
        path: Some("C:/secret/workspace/report.txt".to_string()),
    }])
    .unwrap();
    let user = MessageRow {
        id: "u1".to_string(),
        session_id: "s".to_string(),
        role: "user".to_string(),
        content: String::new(),
        files_json: Some(files),
        seq: 1,
        created_at: "2026-01-01T00:00:00Z".to_string(),
        ..Default::default()
    };
    let images = serde_json::to_string(&vec![crate::attachments::StoredImage {
        mime: "image/png".to_string(),
        sha256: "a".repeat(64),
        bytes: 10,
        width: 4,
        height: 4,
        path: None,
    }])
    .unwrap();
    let user_with_image = MessageRow {
        id: "u2".to_string(),
        session_id: "s".to_string(),
        role: "user".to_string(),
        content: "看图".to_string(),
        attachments_json: Some(images),
        seq: 2,
        created_at: "2026-01-01T00:00:01Z".to_string(),
        ..Default::default()
    };
    let messages = view::history_messages(&[Arc::new(user), Arc::new(user_with_image)]);
    let ChatMessage::User(first) = &messages[0] else {
        panic!("expected user message");
    };
    assert_eq!(first.text, crate::attachments::ATTACHMENT_ONLY_TEXT);
    assert_eq!(first.attachments.len(), 1);
    assert_eq!(first.attachments[0].kind, AttachmentKind::File);
    assert_eq!(
        first.attachments[0].preview_kind,
        Some(AttachmentPreviewKind::Text)
    );
    assert_eq!(
        first.attachments[0].url,
        "/api/conversations/s/attachments/file-1"
    );
    let serialized = serde_json::to_string(&first).unwrap();
    assert!(!serialized.contains("secret"));
    let ChatMessage::User(second) = &messages[1] else {
        panic!("expected user message");
    };
    assert_eq!(second.attachments.len(), 1);
    assert_eq!(second.attachments[0].kind, AttachmentKind::Image);
    assert!(
        second.attachments[0]
            .url
            .starts_with("/api/conversations/s/images/")
    );
}

#[test]
fn history_attaches_view_image_to_tool_call_and_hides_synthetic_user() {
    let image = crate::attachments::StoredImage {
        mime: "image/png".to_string(),
        sha256: "b".repeat(64),
        bytes: 20,
        width: 8,
        height: 8,
        path: None,
    };
    let attachments_json = serde_json::to_string(&vec![image.clone()]).unwrap();
    let cases = [
        (
            serde_json::json!({
                "ok": true,
                "path": "shot.png",
                "mode": "main",
                "attachment": image.reference(),
                "image": image.clone(),
                "note": "image attached; you can see it in the next message"
            })
            .to_string(),
            Some("view_image".to_string()),
        ),
        (
            serde_json::json!({
                "ok": true,
                "path": "shot.png",
                "mode": "main",
                "attachment": image.reference(),
                "note": "image attached; you can see it in the next message"
            })
            .to_string(),
            None,
        ),
    ];
    for (tool_content, finish_reason) in cases {
        let rows = vec![
            Arc::new(MessageRow {
                id: "u1".to_string(),
                session_id: "s".to_string(),
                role: "user".to_string(),
                content: "看看这张图".to_string(),
                seq: 1,
                created_at: "2026-01-01T00:00:00Z".to_string(),
                ..Default::default()
            }),
            Arc::new(MessageRow {
                id: "a1".to_string(),
                session_id: "s".to_string(),
                role: "assistant".to_string(),
                content: String::new(),
                tool_calls: Some(
                    r#"[{"id":"call-1","name":"view_image","arguments":"{\"path\":\"shot.png\"}"}]"#
                        .to_string(),
                ),
                seq: 2,
                created_at: "2026-01-01T00:00:01Z".to_string(),
                ..Default::default()
            }),
            Arc::new(MessageRow {
                id: "t1".to_string(),
                session_id: "s".to_string(),
                role: "tool".to_string(),
                content: tool_content,
                tool_call_id: Some("call-1".to_string()),
                name: Some("view_image".to_string()),
                tool_status: Some("ok".to_string()),
                tool_duration_ms: Some(12),
                seq: 3,
                created_at: "2026-01-01T00:00:02Z".to_string(),
                ..Default::default()
            }),
            Arc::new(MessageRow {
                id: "s1".to_string(),
                session_id: "s".to_string(),
                role: "user".to_string(),
                content: format!("[image attached: {}]", image.reference()),
                finish_reason,
                attachments_json: Some(attachments_json.clone()),
                seq: 4,
                created_at: "2026-01-01T00:00:03Z".to_string(),
                ..Default::default()
            }),
            Arc::new(MessageRow {
                id: "a2".to_string(),
                session_id: "s".to_string(),
                role: "assistant".to_string(),
                content: "看到了".to_string(),
                seq: 5,
                created_at: "2026-01-01T00:00:04Z".to_string(),
                ..Default::default()
            }),
        ];
        let messages = view::history_messages(&rows);
        assert_eq!(messages.len(), 2, "synthetic image row must be hidden");
        let ChatMessage::Assistant(assistant) = &messages[1] else {
            panic!("expected assistant message");
        };
        let tool = assistant
            .parts
            .iter()
            .find_map(|part| match part {
                AssistantPart::Tool {
                    name, attachments, ..
                } if name == "view_image" => Some(attachments),
                _ => None,
            })
            .expect("view_image tool part");
        assert_eq!(tool.len(), 1);
        assert_eq!(
            tool[0].url,
            format!("/api/conversations/s/images/{}", image.sha256)
        );
        assert!(
            assistant
                .parts
                .iter()
                .any(|part| matches!(part, AssistantPart::Text { text } if text == "看到了"))
        );
    }
}

async fn test_webui_state(
    dir: &std::path::Path,
) -> (
    Arc<AppState>,
    tokio::sync::mpsc::UnboundedReceiver<CronTrigger>,
) {
    test_webui_state_with(dir, |_| {}).await
}

async fn test_webui_state_with(
    dir: &std::path::Path,
    tweak: impl FnOnce(&mut Config),
) -> (
    Arc<AppState>,
    tokio::sync::mpsc::UnboundedReceiver<CronTrigger>,
) {
    let paths = PishPaths {
        home: dir.to_path_buf(),
        config: dir.join("config.json"),
        db: dir.join("state.db"),
        lock: dir.join("pish.lock"),
        socket: dir.join("pish.sock"),
        logs: dir.join("logs"),
        memories: dir.join("memories"),
        skills: dir.join("skills"),
        attachments: dir.join("attachments"),
    };
    paths.ensure().unwrap();
    let workspace = dir.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut config = Config {
        api_base: "http://127.0.0.1:1/v1".to_string(),
        api_key: "k".to_string(),
        model: "m".to_string(),
        context_window: 128_000,
        workspace: workspace.clone(),
        telegram: TelegramConfig {
            bot_token: "token".to_string(),
            allowed_user_id: Some(42),
            ..TelegramConfig::default()
        },
        cron: CronConfig::default(),
        ..Config::default()
    };
    tweak(&mut config);
    let store = Store::open(&paths).await.unwrap();
    let (cron, trigger_rx) = CronService::new(&paths, &config).await.unwrap();
    let state = Arc::new(AppState {
        sessions: SessionManager::new(store, workspace, dir.join("shell"), dir.join("attachments")),
        cron,
        config,
        memory_bank: crate::memory_bank::MemoryBank::new(&paths),
        paths,
        shutdown: CancellationToken::new(),
        processes: ProcessRegistry::default(),
        subagents: crate::subagent::registry::SubagentRegistry::default(),
        update: Arc::new(std::sync::Mutex::new(UpdateInfo::default())),
        instance_id: uuid::Uuid::new_v4().to_string(),
        providers: std::sync::Mutex::new(std::collections::HashMap::new()),
        tool_payloads: std::sync::Mutex::new(std::collections::HashMap::new()),
        telegram_client: std::sync::OnceLock::new(),
        telegram_albums: crate::telegram::album::Albums::default(),
        telegram_health: std::sync::Mutex::new(AdapterHealth::disabled()),
        webui: Arc::new(WebuiHub::new()),
        ipc_token: None,
        handoff_requested: std::sync::atomic::AtomicBool::new(false),
        auto_title: false,
    });
    (state, trigger_rx)
}

fn temp_webui_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pish-webui-{label}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn webui_settings_snapshot_and_update_are_validated_and_masked() {
    let dir = temp_webui_dir("settings");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    state.config.save(&state.paths).unwrap();
    let mut conn = gateway::ConnState::default();

    let snapshot =
        gateway::handle_request(&state, &mut conn, "settings.get", serde_json::json!({}))
            .await
            .unwrap();
    assert_eq!(snapshot["restartRequired"], false);
    let groups = snapshot["groups"].as_array().unwrap();
    assert!(groups.len() >= 10);
    let group_ids = groups
        .iter()
        .map(|group| group["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    let fields = snapshot["fields"].as_array().unwrap();
    assert!(
        fields
            .iter()
            .all(|field| group_ids.contains(&field["group"].as_str().unwrap())),
        "every field must reference a returned group"
    );
    let api_key = fields
        .iter()
        .find(|field| field["key"] == "api_key")
        .unwrap();
    assert_eq!(api_key["value"], "");
    assert_eq!(api_key["configured"], true);
    assert_eq!(api_key["secret"], true);
    assert_eq!(api_key["envVars"], serde_json::json!(["PISH_API_KEY"]));
    let reasoning = fields
        .iter()
        .find(|field| field["key"] == "reasoning_effort")
        .unwrap();
    assert_eq!(reasoning["value"], "auto");
    assert_eq!(reasoning["defaultValue"], "auto");
    assert_eq!(reasoning["nullable"], true);
    assert!(fields.iter().any(|field| field["key"] == "cron.timezone"));
    for (key, group) in [
        ("api_base", "model"),
        ("api_key", "model"),
        ("model", "model"),
        ("reasoning_effort", "model"),
        ("vision_model", "model"),
        ("context_window", "model"),
        ("max_output_tokens", "model"),
        ("compression_model", "model"),
        ("pricing", "pricing"),
        ("preset", "general"),
        ("workspace", "general"),
        ("turn_inactivity_timeout_seconds", "context"),
        ("clarify_timeout_seconds", "context"),
    ] {
        let field = fields
            .iter()
            .find(|field| field["key"] == key)
            .unwrap_or_else(|| panic!("missing settings field {key}"));
        assert_eq!(field["group"], group, "unexpected group for {key}");
    }
    let threshold = fields
        .iter()
        .find(|field| field["key"] == "compression_threshold")
        .unwrap();
    assert_eq!(threshold["min"], 0.05);
    assert_eq!(threshold["max"], 0.95);

    let before = std::fs::read_to_string(&state.paths.config).unwrap();
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "settings.update",
        serde_json::json!({"changes": {"nope": "1"}}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_params");
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "settings.update",
        serde_json::json!({"changes": {"compression_threshold": 0.99}}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_params");
    assert_eq!(
        std::fs::read_to_string(&state.paths.config).unwrap(),
        before,
        "rejected updates must not touch config.json"
    );

    let updated = gateway::handle_request(
        &state,
        &mut conn,
        "settings.update",
        serde_json::json!({"changes": {
            "context_window": 64000,
            "telegram.reactions": false,
            "cron.timezone": "UTC",
            "api_key": "new-secret"
        }}),
    )
    .await
    .unwrap();
    assert_eq!(updated["restartRequired"], true);
    let fields = updated["fields"].as_array().unwrap();
    let field_value = |key: &str| {
        fields.iter().find(|field| field["key"] == key).unwrap()["value"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(field_value("context_window"), "64000");
    assert_eq!(field_value("telegram.reactions"), "false");
    assert_eq!(field_value("cron.timezone"), "UTC");
    assert_eq!(field_value("api_key"), "");
    let saved = crate::config::Config::load_raw(&state.paths).unwrap();
    assert_eq!(saved.context_window, 64_000);
    assert!(!saved.telegram.reactions);
    assert_eq!(saved.cron.timezone.as_deref(), Some("UTC"));
    assert_eq!(saved.api_key, "new-secret");
    assert!(!updated.to_string().contains("new-secret"));

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_settings_update_creates_missing_nested_memory_embedding() {
    let dir = temp_webui_dir("settings-upgrade");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    state.config.save(&state.paths).unwrap();
    let mut raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state.paths.config).unwrap()).unwrap();
    raw["memory"].as_object_mut().unwrap().remove("embedding");
    std::fs::write(
        &state.paths.config,
        serde_json::to_string_pretty(&raw).unwrap(),
    )
    .unwrap();
    let mut conn = gateway::ConnState::default();
    let updated = gateway::handle_request(
        &state,
        &mut conn,
        "settings.update",
        serde_json::json!({"changes": {"memory.embedding.model": "bge-m3"}}),
    )
    .await
    .unwrap();
    let field = updated["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["key"] == "memory.embedding.model")
        .unwrap();
    assert_eq!(field["value"], "bge-m3");
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_settings_lists_and_prunes_unused_config_keys() {
    let dir = temp_webui_dir("settings-prune");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    state.config.save(&state.paths).unwrap();
    let mut raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state.paths.config).unwrap()).unwrap();
    let root = raw.as_object_mut().unwrap();
    root.insert(
        "legacy_feature".into(),
        serde_json::json!({"enabled": true}),
    );
    root["cron"]
        .as_object_mut()
        .unwrap()
        .insert("allow_agent_scheduling".into(), serde_json::json!(false));
    root["telegram"]
        .as_object_mut()
        .unwrap()
        .insert("legacy_token".into(), serde_json::json!("old"));
    root["pricing"] = serde_json::json!({
        "gpt-x": {
            "input_per_million": 1.0,
            "output_per_million": 2.0,
            "cached_input_per_million": 0.5
        }
    });
    std::fs::write(
        &state.paths.config,
        serde_json::to_string_pretty(&raw).unwrap(),
    )
    .unwrap();
    let mut conn = gateway::ConnState::default();

    let snapshot =
        gateway::handle_request(&state, &mut conn, "settings.get", serde_json::json!({}))
            .await
            .unwrap();
    assert_eq!(
        snapshot["unusedKeys"],
        serde_json::json!([
            "cron.allow_agent_scheduling",
            "legacy_feature",
            "telegram.legacy_token"
        ])
    );

    let pruned =
        gateway::handle_request(&state, &mut conn, "settings.prune", serde_json::json!({}))
            .await
            .unwrap();
    assert_eq!(pruned["unusedKeys"], serde_json::json!([]));
    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state.paths.config).unwrap()).unwrap();
    assert!(after.get("legacy_feature").is_none());
    assert!(after["cron"].get("allow_agent_scheduling").is_none());
    assert!(after["telegram"].get("legacy_token").is_none());
    assert!(after["cron"].is_object());
    assert!(after["telegram"].is_object());
    assert!(after["pricing"].get("gpt-x").is_some());
    assert!(after.get("model").is_some());

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_memory_and_entry_management_roundtrip() {
    let dir = temp_webui_dir("memory-manage");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let mut conn = gateway::ConnState::default();

    let snapshot = gateway::handle_request(&state, &mut conn, "memory.get", serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(snapshot["memory"]["limit"], 2200);
    assert_eq!(snapshot["user"]["limit"], 1375);
    assert_eq!(snapshot["memory"]["entries"], serde_json::json!([]));
    assert_eq!(snapshot["entries"], serde_json::json!([]));
    assert_eq!(snapshot["embeddingEnabled"], false);
    assert!(
        snapshot["dbPath"]
            .as_str()
            .unwrap_or_default()
            .ends_with("memory.db")
    );

    let saved = gateway::handle_request(
        &state,
        &mut conn,
        "memory.save",
        serde_json::json!({"target": "memory", "entries": ["alpha", "beta", "alpha"]}),
    )
    .await
    .unwrap();
    assert_eq!(
        saved["memory"]["entries"],
        serde_json::json!(["alpha", "beta"])
    );
    assert_eq!(
        std::fs::read_to_string(state.paths.memories.join("MEMORY.md")).unwrap(),
        "alpha\n§\nbeta"
    );

    let saved = gateway::handle_request(
        &state,
        &mut conn,
        "memory.save",
        serde_json::json!({"target": "user", "entries": ["用户偏好简洁"]}),
    )
    .await
    .unwrap();
    assert_eq!(
        saved["user"]["entries"],
        serde_json::json!(["用户偏好简洁"])
    );

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "memory.save",
        serde_json::json!({"target": "memory", "entries": ["x".repeat(2300)]}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_params");
    assert_eq!(
        std::fs::read_to_string(state.paths.memories.join("MEMORY.md")).unwrap(),
        "alpha\n§\nbeta",
        "an over-budget save must leave the store untouched"
    );

    // Clearing snapshots the previous content.
    let cleared = gateway::handle_request(
        &state,
        &mut conn,
        "memory.save",
        serde_json::json!({"target": "memory", "entries": []}),
    )
    .await
    .unwrap();
    assert_eq!(cleared["memory"]["entries"], serde_json::json!([]));
    let backups = std::fs::read_dir(&state.paths.memories)
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .contains("MEMORY.md.bak.")
        })
        .count();
    assert_eq!(backups, 1);

    let saved = gateway::handle_request(
        &state,
        &mut conn,
        "memory.entry.save",
        serde_json::json!({
            "name": "deploy",
            "description": "发布流程",
            "content": "先跑测试，再发布。"
        }),
    )
    .await
    .unwrap();
    assert_eq!(saved["entries"][0]["name"], "deploy");
    assert_eq!(saved["entries"][0]["description"], "发布流程");
    assert!(saved["entries"][0]["bytes"].as_u64().unwrap() > 0);
    assert!(
        saved["entries"][0]["updatedAt"]
            .as_str()
            .is_some_and(|value| !value.is_empty()),
        "memory entries must expose their updated timestamp"
    );

    let detail = gateway::handle_request(
        &state,
        &mut conn,
        "memory.entry.get",
        serde_json::json!({"name": "deploy"}),
    )
    .await
    .unwrap();
    assert_eq!(detail["description"], "发布流程");
    assert_eq!(detail["content"], "先跑测试，再发布。");
    assert!(
        detail["updatedAt"]
            .as_str()
            .is_some_and(|value| !value.is_empty()),
        "memory entry detail must expose its updated timestamp"
    );

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "memory.entry.save",
        serde_json::json!({"name": "../escape", "description": "x", "content": "y"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_params");

    let deleted = gateway::handle_request(
        &state,
        &mut conn,
        "memory.entry.delete",
        serde_json::json!({"name": "deploy"}),
    )
    .await
    .unwrap();
    assert_eq!(deleted["entries"], serde_json::json!([]));
    assert!(state.paths.memory_db().is_file());
    assert!(state.memory_bank.get("deploy").await.unwrap().is_none());

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_skill_management_roundtrip() {
    let dir = temp_webui_dir("skill-manage");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    state.config.save(&state.paths).unwrap();
    let mut conn = gateway::ConnState::default();
    let content = "---\nname: demo-skill\ndescription: \"演示技能\"\n---\n\n# Demo\n\nSteps.\n";

    let created = gateway::handle_request(
        &state,
        &mut conn,
        "skills.create",
        serde_json::json!({
            "name": "demo-skill",
            "category": "devops/ci",
            "content": content
        }),
    )
    .await
    .unwrap();
    assert_eq!(created["key"], "devops/ci/demo-skill");
    assert_eq!(created["name"], "demo-skill");
    assert_eq!(created["category"], "devops/ci");
    assert_eq!(created["available"], true);
    assert_eq!(created["autoLoad"], false);
    assert_eq!(created["content"], content);

    let catalog =
        gateway::handle_request(&state, &mut conn, "skills.catalog", serde_json::json!({}))
            .await
            .unwrap();
    assert_eq!(catalog["skills"].as_array().unwrap().len(), 1);
    assert_eq!(catalog["skills"][0]["key"], "devops/ci/demo-skill");
    assert_eq!(catalog["skills"][0]["usage"]["viewCount"], 0);

    // Support files are written and read back through the same containment rules.
    let saved = gateway::handle_request(
        &state,
        &mut conn,
        "skills.save",
        serde_json::json!({
            "name": "devops/ci/demo-skill",
            "filePath": "references/guide.md",
            "content": "# Guide\n\nStep one."
        }),
    )
    .await
    .unwrap();
    assert_eq!(saved["files"][0]["path"], "references/guide.md");
    assert_eq!(saved["files"][0]["group"], "references");
    let file = gateway::handle_request(
        &state,
        &mut conn,
        "skills.file",
        serde_json::json!({
            "name": "devops/ci/demo-skill",
            "filePath": "references/guide.md"
        }),
    )
    .await
    .unwrap();
    assert_eq!(file["content"], "# Guide\n\nStep one.");
    assert_eq!(file["binary"], false);
    assert_eq!(file["truncated"], false);

    for file_path in ["../secret.md", "docs/readme.md", "/etc/passwd"] {
        let error = gateway::handle_request(
            &state,
            &mut conn,
            "skills.file",
            serde_json::json!({
                "name": "devops/ci/demo-skill",
                "filePath": file_path
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.code, "invalid_params",
            "path {file_path} must be rejected"
        );
    }

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "skills.save",
        serde_json::json!({
            "name": "devops/ci/demo-skill",
            "content": "---\nname: other\ndescription: \"x\"\n---\nbody"
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_params");
    assert_eq!(
        std::fs::read_to_string(dir.join("skills/devops/ci/demo-skill/SKILL.md")).unwrap(),
        content,
        "an invalid edit must leave SKILL.md untouched"
    );

    let updated = gateway::handle_request(
        &state,
        &mut conn,
        "skills.save",
        serde_json::json!({
            "name": "devops/ci/demo-skill",
            "content": "---\nname: demo-skill\ndescription: \"更新后的描述\"\n---\n\n# Demo v2\n"
        }),
    )
    .await
    .unwrap();
    assert_eq!(updated["description"], "更新后的描述");
    assert_eq!(updated["files"][0]["path"], "references/guide.md");

    gateway::handle_request(
        &state,
        &mut conn,
        "settings.update",
        serde_json::json!({"changes": {"skills.auto_load": ["demo-skill"]}}),
    )
    .await
    .unwrap();
    let catalog =
        gateway::handle_request(&state, &mut conn, "skills.catalog", serde_json::json!({}))
            .await
            .unwrap();
    assert_eq!(catalog["skills"][0]["autoLoad"], true);

    gateway::handle_request(
        &state,
        &mut conn,
        "skills.delete",
        serde_json::json!({"name": "devops/ci/demo-skill"}),
    )
    .await
    .unwrap();
    assert!(!dir.join("skills/devops/ci/demo-skill").exists());
    let raw = std::fs::read_to_string(&state.paths.config).unwrap();
    let disk: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(disk["skills"]["auto_load"], serde_json::json!([]));

    let catalog =
        gateway::handle_request(&state, &mut conn, "skills.catalog", serde_json::json!({}))
            .await
            .unwrap();
    assert_eq!(catalog["skills"], serde_json::json!([]));

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_preset_management_roundtrip() {
    let dir = temp_webui_dir("preset-manage");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    state.config.save(&state.paths).unwrap();
    let mut conn = gateway::ConnState::default();

    let saved = gateway::handle_request(
        &state,
        &mut conn,
        "preset.save",
        serde_json::json!({
            "name": "demo",
            "messages": [
                {"role": "user", "content": "你好"},
                {"role": "assistant", "content": "你好，我是 pish。", "reasoning": "直接回应"}
            ]
        }),
    )
    .await
    .unwrap();
    let find_preset = |result: &serde_json::Value, name: &str| {
        result["presets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|preset| preset["name"] == name)
            .cloned()
    };
    let demo = find_preset(&saved, "demo").expect("demo preset listed");
    assert_eq!(demo["messageCount"], 2);
    assert_eq!(demo["active"], false);
    assert!(find_preset(&saved, "default").is_some());
    assert_eq!(saved["active"], "default");
    assert_eq!(saved["restartRequired"], false);

    let detail = gateway::handle_request(
        &state,
        &mut conn,
        "preset.get",
        serde_json::json!({"name": "demo"}),
    )
    .await
    .unwrap();
    assert_eq!(detail["messages"][1]["reasoning"], "直接回应");

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "preset.save",
        serde_json::json!({
            "name": "bad",
            "messages": [{"role": "user", "content": "只有用户消息"}]
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_params");
    assert!(!state.paths.home.join("presets/bad.json").exists());

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "preset.save",
        serde_json::json!({
            "name": "../escape",
            "messages": [
                {"role": "user", "content": "a"},
                {"role": "assistant", "content": "b"}
            ]
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_params");

    let activated = gateway::handle_request(
        &state,
        &mut conn,
        "preset.activate",
        serde_json::json!({"name": "demo"}),
    )
    .await
    .unwrap();
    assert_eq!(activated["active"], "demo");
    assert_eq!(activated["restartRequired"], true);
    assert_eq!(find_preset(&activated, "demo").unwrap()["active"], true);
    assert_eq!(
        crate::config::Config::load_raw(&state.paths)
            .unwrap()
            .preset,
        "demo"
    );

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "preset.delete",
        serde_json::json!({"name": "demo"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_params");
    assert!(error.message.contains("当前激活"));

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "preset.activate",
        serde_json::json!({"name": "missing"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_params");

    let deactivated = gateway::handle_request(
        &state,
        &mut conn,
        "preset.activate",
        serde_json::json!({"name": ""}),
    )
    .await
    .unwrap();
    assert_eq!(deactivated["active"], "");
    let deleted = gateway::handle_request(
        &state,
        &mut conn,
        "preset.delete",
        serde_json::json!({"name": "demo"}),
    )
    .await
    .unwrap();
    assert!(find_preset(&deleted, "demo").is_none());
    assert!(find_preset(&deleted, "default").is_some());

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

fn collect_leaf_paths(value: &serde_json::Value, prefix: &mut String, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                let saved = prefix.len();
                if !prefix.is_empty() {
                    prefix.push('.');
                }
                prefix.push_str(key);
                // `pricing` is a map-valued field edited as one object.
                if prefix == "pricing" {
                    out.push(prefix.clone());
                } else {
                    collect_leaf_paths(child, prefix, out);
                }
                prefix.truncate(saved);
            }
        }
        _ => out.push(prefix.clone()),
    }
}

#[test]
fn settings_catalog_covers_every_config_leaf() {
    let root = serde_json::to_value(crate::config::Config::default()).unwrap();
    let mut leaves = Vec::new();
    collect_leaf_paths(&root, &mut String::new(), &mut leaves);
    leaves.sort();
    let mut keys = crate::webui::ops::editable_keys()
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    keys.sort();
    assert_eq!(
        keys, leaves,
        "the settings catalog must expose every Config field exactly once"
    );
    assert_eq!(
        keys.len(),
        keys.iter().collect::<std::collections::BTreeSet<_>>().len(),
        "catalog keys must be unique"
    );
}

#[tokio::test]
async fn webui_settings_update_handles_lists_pricing_and_bounds() {
    let dir = temp_webui_dir("settings-lists");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    state.config.save(&state.paths).unwrap();
    let mut conn = gateway::ConnState::default();

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "settings.update",
        serde_json::json!({"changes": {"memory.embedding.model": 5}}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_params");
    assert!(
        error.message.contains("memory.embedding.model"),
        "{}",
        error.message
    );
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "settings.update",
        serde_json::json!({"changes": {"context_window": "64000"}}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_params");
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "settings.update",
        serde_json::json!({"changes": {"cron.timezone": "Mars/Olympus"}}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_params");
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "settings.update",
        serde_json::json!({"changes": {"model": ""}}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_params");

    let updated = gateway::handle_request(
        &state,
        &mut conn,
        "settings.update",
        serde_json::json!({"changes": {
            "skills.auto_load": ["alpha", "beta", "alpha"],
            "pricing": {
                "gpt-x": {
                    "input_per_million": 1.5,
                    "output_per_million": 3,
                    "cached_input_per_million": 0.25
                }
            },
            "cron.max_parallel_jobs": null,
            "webui.token": ""
        }}),
    )
    .await
    .unwrap();
    let fields = updated["fields"].as_array().unwrap();
    let field = |key: &str| fields.iter().find(|field| field["key"] == key).unwrap();
    assert_eq!(field("skills.auto_load")["value"], "alpha, beta");
    assert_eq!(field("cron.max_parallel_jobs")["value"], "");
    assert_eq!(field("webui.token")["configured"], false);
    let pricing = field("pricing");
    assert_eq!(pricing["entries"][0]["model"], "gpt-x");
    assert_eq!(pricing["entries"][0]["inputPerMillion"], "1.5");
    assert_eq!(pricing["entries"][0]["cachedInputPerMillion"], "0.25");
    let saved = crate::config::Config::load_raw(&state.paths).unwrap();
    assert_eq!(saved.skills.auto_load, vec!["alpha", "beta"]);
    assert_eq!(saved.cron.max_parallel_jobs, None);
    assert!(saved.webui.token.is_empty());
    let price = saved.pricing.get("gpt-x").unwrap();
    assert_eq!(price.input_per_million, 1.5);
    assert_eq!(price.output_per_million, 3.0);
    assert_eq!(price.cached_input_per_million, 0.25);

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_runtime_status_logs_and_update_guards() {
    let dir = temp_webui_dir("runtime-ops");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    state.config.save(&state.paths).unwrap();
    let mut conn = gateway::ConnState::default();

    let status =
        gateway::handle_request(&state, &mut conn, "runtime.status", serde_json::json!({}))
            .await
            .unwrap();
    assert_eq!(status["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(status["pid"], std::process::id());
    assert_eq!(status["model"], "m");
    assert_eq!(status["restartRequired"], false);
    assert_eq!(status["telegramState"], "disabled");
    assert!(
        status["configPath"]
            .as_str()
            .is_some_and(|path| path.ends_with("config.json"))
    );
    assert_eq!(status["usageSummary"]["totals"]["totalTokens"], 0);
    assert_eq!(status["usageSummary"]["bySource"], serde_json::json!([]));
    assert_eq!(status["usageSummary"]["byModel"], serde_json::json!([]));
    assert_eq!(status["usageSummary"]["pricingConfigured"], false);
    assert_eq!(status["usageSummary"]["currentModelPriced"], false);
    assert_eq!(
        status["usageSummary"]["unpricedModels"],
        serde_json::json!([])
    );

    std::fs::create_dir_all(&state.paths.logs).unwrap();
    let log_path = state.paths.logs.join("pish.log");
    let content = (1..=30)
        .map(|index| format!("line-{index}"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&log_path, content).unwrap();
    let logs = gateway::handle_request(
        &state,
        &mut conn,
        "runtime.logs",
        serde_json::json!({"limit": 10}),
    )
    .await
    .unwrap();
    assert_eq!(logs["file"], "pish.log");
    assert_eq!(logs["truncated"], true);
    let lines: Vec<&str> = logs["content"].as_str().unwrap().lines().collect();
    assert_eq!(lines.len(), 10);
    assert_eq!(lines[0], "line-21");
    assert_eq!(lines[9], "line-30");

    let mut without_repo = state.config.clone();
    without_repo.update_repo = None;
    without_repo.save(&state.paths).unwrap();
    let mut raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state.paths.config).unwrap()).unwrap();
    raw.as_object_mut()
        .unwrap()
        .remove("clarify_timeout_seconds");
    raw.as_object_mut().unwrap().remove("webui");
    std::fs::write(
        &state.paths.config,
        serde_json::to_string_pretty(&raw).unwrap(),
    )
    .unwrap();
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "runtime.update.check",
        serde_json::json!({}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "update_unavailable");
    let completed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state.paths.config).unwrap()).unwrap();
    assert!(
        completed.get("clarify_timeout_seconds").is_some(),
        "update.check must complete missing config keys"
    );
    assert!(
        completed.get("webui").is_some(),
        "update.check must complete missing nested config"
    );

    raw = completed;
    raw.as_object_mut().unwrap().remove("preset");
    std::fs::write(
        &state.paths.config,
        serde_json::to_string_pretty(&raw).unwrap(),
    )
    .unwrap();
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "runtime.update",
        serde_json::json!({"force": true}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "update_unavailable");
    let completed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state.paths.config).unwrap()).unwrap();
    assert!(
        completed.get("preset").is_some(),
        "update must complete missing config keys"
    );
    assert_eq!(
        completed.get("update_repo"),
        Some(&serde_json::Value::Null),
        "explicit null update_repo must be preserved"
    );

    assert!(state.begin_handoff());
    let restarted = gateway::handle_request(
        &state,
        &mut conn,
        "runtime.restart",
        serde_json::json!({"force": true}),
    )
    .await
    .unwrap();
    assert_eq!(restarted["started"], false);
    assert!(restarted["message"].as_str().unwrap().contains("进行中"));
    state.abort_handoff();

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_runtime_status_reports_usage_breakdown_and_pricing_gaps() {
    let dir = temp_webui_dir("runtime-usage");
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.pricing.insert(
            "priced-model".to_string(),
            crate::usage::ModelPrice {
                input_per_million: 1.0,
                output_per_million: 2.0,
                cached_input_per_million: 0.5,
            },
        );
    })
    .await;
    state.config.save(&state.paths).unwrap();
    let mut conn = gateway::ConnState::default();
    let store = state.sessions.store();

    for (id, model, kind, channel) in [
        ("user-1", "priced-model", "user", "webui"),
        ("cron-1", "unpriced-model", "cron", ""),
        ("subagent-1", "priced-model", "subagent", ""),
        ("ephemeral-1", "other-model", "ephemeral", ""),
    ] {
        store
            .create_session_with_kind_channel(id, id, model, "system", kind, channel)
            .await
            .unwrap();
    }
    let usage =
        |prompt: u64, completion: u64, cached: u64, reasoning: u64| crate::usage::TokenUsage {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: prompt + completion,
            cached_tokens: cached,
            reasoning_tokens: reasoning,
        };
    store
        .add_usage_priced("user-1", &usage(60, 40, 10, 5), 0.1, true)
        .await
        .unwrap();
    store
        .add_usage_priced("cron-1", &usage(30, 20, 5, 0), 0.0, false)
        .await
        .unwrap();
    store
        .add_usage_priced("subagent-1", &usage(100, 50, 20, 10), 0.2, true)
        .await
        .unwrap();
    store
        .add_usage_priced("ephemeral-1", &usage(10, 10, 0, 2), 0.0, false)
        .await
        .unwrap();

    let status =
        gateway::handle_request(&state, &mut conn, "runtime.status", serde_json::json!({}))
            .await
            .unwrap();
    let summary = &status["usageSummary"];
    assert_eq!(summary["totals"]["promptTokens"], 200);
    assert_eq!(summary["totals"]["completionTokens"], 120);
    assert_eq!(summary["totals"]["totalTokens"], 320);
    assert_eq!(summary["totals"]["cachedTokens"], 35);
    assert_eq!(summary["totals"]["reasoningTokens"], 17);
    assert!(
        (summary["totals"]["estimatedCostUsd"].as_f64().unwrap() - 0.3).abs() < 1e-9,
        "{summary}"
    );

    let sources = summary["bySource"].as_array().unwrap();
    let source_names: Vec<&str> = sources
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert_eq!(source_names, vec!["user", "cron", "subagent", "ephemeral"]);
    let source_total: i64 = sources
        .iter()
        .map(|entry| entry["usage"]["totalTokens"].as_i64().unwrap())
        .sum();
    assert_eq!(source_total, 320);

    let models = summary["byModel"].as_array().unwrap();
    let model_names: Vec<&str> = models
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        model_names,
        vec!["priced-model", "unpriced-model", "other-model"]
    );
    assert_eq!(models[0]["usage"]["promptTokens"], 160);
    assert_eq!(models[0]["usage"]["cachedTokens"], 30);
    assert_eq!(models[0]["usage"]["reasoningTokens"], 15);
    assert_eq!(models[0]["usage"]["totalTokens"], 250);

    assert_eq!(summary["pricingConfigured"], true);
    assert_eq!(summary["currentModelPriced"], false);
    assert_eq!(
        summary["unpricedModels"],
        serde_json::json!(["other-model", "unpriced-model"])
    );
    assert_eq!(
        summary["currentlyUnpricedModels"],
        serde_json::json!(["other-model", "unpriced-model"])
    );

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_runtime_status_attributes_switched_models_and_keeps_deleted_usage() {
    let dir = temp_webui_dir("runtime-usage-ledger");
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.pricing.insert(
            "alpha".to_string(),
            crate::usage::ModelPrice {
                input_per_million: 1.0,
                output_per_million: 2.0,
                cached_input_per_million: 0.5,
            },
        );
    })
    .await;
    state.config.save(&state.paths).unwrap();
    let mut conn = gateway::ConnState::default();
    let store = state.sessions.store();
    store
        .create_session_with_kind_channel("switched", "Switch", "alpha", "system", "user", "webui")
        .await
        .unwrap();
    store
        .create_session_with_kind_channel("zeta", "Zeta", "zeta", "system", "user", "webui")
        .await
        .unwrap();
    store
        .add_usage_model(
            "switched",
            "alpha",
            &crate::usage::TokenUsage::new(100, 50),
            0.1,
            true,
        )
        .await
        .unwrap();
    store.update_model("switched", "beta").await.unwrap();
    store
        .add_usage_model(
            "switched",
            "beta",
            &crate::usage::TokenUsage::new(10, 5),
            0.0,
            false,
        )
        .await
        .unwrap();
    store
        .add_usage_model(
            "zeta",
            "zeta",
            &crate::usage::TokenUsage::new(1, 1),
            0.0,
            false,
        )
        .await
        .unwrap();
    // Deleting the session must not shrink historical global totals.
    store.delete_session_tree("switched", &[]).await.unwrap();

    let status =
        gateway::handle_request(&state, &mut conn, "runtime.status", serde_json::json!({}))
            .await
            .unwrap();
    let summary = &status["usageSummary"];
    assert_eq!(summary["totals"]["totalTokens"], 167);
    assert!(
        (summary["totals"]["estimatedCostUsd"].as_f64().unwrap() - 0.1).abs() < 1e-9,
        "{summary}"
    );
    let models = summary["byModel"].as_array().unwrap();
    let names: Vec<&str> = models
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["alpha", "beta", "zeta"]);
    assert_eq!(models[0]["usage"]["totalTokens"], 150);
    assert_eq!(models[1]["usage"]["totalTokens"], 15);
    assert_eq!(
        summary["unpricedModels"],
        serde_json::json!(["beta", "zeta"])
    );
    assert_eq!(
        summary["currentlyUnpricedModels"],
        serde_json::json!(["beta", "zeta"])
    );

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_conversation_snapshot_and_events_carry_todos() {
    let dir = temp_webui_dir("todos");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let store = state.sessions.store();
    store
        .replace_todos(
            &session.id,
            &[
                NewTodo {
                    id: Some("t1"),
                    content: "设计",
                    status: "completed",
                    parent: None,
                },
                NewTodo {
                    id: Some("t2"),
                    content: "实现",
                    status: "in_progress",
                    parent: Some("t1"),
                },
            ],
        )
        .await
        .unwrap();
    let detail = view::conversation_detail(&state, &session).await.unwrap();
    assert_eq!(detail.todos.len(), 2);
    assert_eq!(detail.todos[0].content, "设计");
    assert_eq!(detail.todos[1].status, "in_progress");
    assert_eq!(detail.todos[1].parent.as_deref(), Some("t1"));

    let before = state.webui.subscribe_cursor(&session.id, None, None).0;
    state
        .webui
        .publish_event(
            &session.id,
            ConversationEvent::TodoUpdated {
                todos: detail.todos.clone(),
            },
        )
        .await;
    let (latest, replay, gap) =
        state
            .webui
            .subscribe_cursor(&session.id, Some(before), Some(state.webui.epoch()));
    assert!(!gap);
    assert_eq!(latest, before + 1);
    assert_eq!(replay.len(), 1);
    match &replay[0].event {
        ConversationEvent::TodoUpdated { todos } => assert_eq!(todos.len(), 2),
        other => panic!("expected todo event, got {other:?}"),
    }

    // An uncached conversation still reports its persisted todos.
    let sid = "uncached-todos";
    store
        .create_session_with_kind_channel(sid, "Todos", "m", "sys", "user", "webui")
        .await
        .unwrap();
    store
        .replace_todos(
            sid,
            &[NewTodo {
                id: Some("x1"),
                content: "离线快照",
                status: "pending",
                parent: None,
            }],
        )
        .await
        .unwrap();
    let detail = view::conversation_detail_by_id(&state, sid)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.todos.len(), 1);
    assert_eq!(detail.todos[0].content, "离线快照");

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_session_resume_loads_persisted_review_summary() {
    let dir = temp_webui_dir("review");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let sid = "resume-review";
    let store = state.sessions.store();
    store
        .create_session_with_kind_channel(sid, "Review", "m", "sys", "user", "webui")
        .await
        .unwrap();
    store
        .set_review_summary(sid, "[自审] 技能 foo 更新")
        .await
        .unwrap();
    let resumed = state.sessions.resume(sid).await.unwrap();
    assert_eq!(
        resumed.last_review_summary().as_deref(),
        Some("[自审] 技能 foo 更新")
    );

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn history_parses_rich_clarify_choices() {
    let assistant = MessageRow {
        id: "a1".to_string(),
        session_id: "s1".to_string(),
        role: "assistant".to_string(),
        content: String::new(),
        tool_calls: Some(
            serde_json::json!([{
                "id": "call-1",
                "name": "clarify",
                "arguments": "{\"questions\":[{\"question\":\"**选哪个**？\",\"choices\":[\"A\",{\"label\":\"B\",\"description\":\"更稳\",\"preview\":\"![x](https://example.com/x.png)\"}]}]}"
            }])
            .to_string(),
        ),
        ..Default::default()
    };
    let tool = MessageRow {
        id: "t1".to_string(),
        session_id: "s1".to_string(),
        role: "tool".to_string(),
        content: r#"{"responses":[{"question":"**选哪个**？","status":"answered","user_response":"B"}],"outcome":"submitted"}"#
            .to_string(),
        tool_call_id: Some("call-1".to_string()),
        tool_status: Some("ok".to_string()),
        ..Default::default()
    };
    let messages = view::history_messages(&[Arc::new(assistant), Arc::new(tool)]);
    let ChatMessage::Assistant(assistant) = &messages[0] else {
        panic!("expected assistant message");
    };
    match &assistant.parts[0] {
        AssistantPart::Clarify {
            choices,
            selected,
            detail,
            ..
        } => {
            let choices = choices.as_ref().unwrap();
            assert_eq!(choices.len(), 2);
            assert_eq!(choices[0].label, "A");
            assert_eq!(choices[1].label, "B");
            assert_eq!(choices[1].description.as_deref(), Some("更稳"));
            assert_eq!(
                choices[1].preview.as_deref(),
                Some("![x](https://example.com/x.png)")
            );
            assert_eq!(*selected, Some(vec![1]));
            assert_eq!(detail.as_deref(), Some("B"));
        }
        other => panic!("expected clarify part, got {other:?}"),
    }
}

#[tokio::test]
async fn notification_store_crud_and_channel_isolation() {
    let dir = temp_webui_dir("notifications");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let store = state.sessions.store();

    let make = |title: &str, channel: &str, target: &str| NewNotification {
        channel: channel.to_string(),
        target: target.to_string(),
        kind: "cron_result".to_string(),
        title: title.to_string(),
        body: format!("body:{title}"),
        source_session_id: None,
        source_job_id: None,
        source_run_id: None,
        files: Vec::new(),
    };
    let mut webui_ids = Vec::new();
    for index in 0..3 {
        let row = store
            .insert_notification(make(&format!("n{index}"), "webui", "inbox"))
            .await
            .unwrap();
        webui_ids.push(row.id);
    }
    let telegram = store
        .insert_notification(make("tg", "telegram", "42"))
        .await
        .unwrap();

    assert_eq!(store.unread_notification_count("webui").await.unwrap(), 3);
    let webui = store
        .list_notifications("webui", 10, 0, false)
        .await
        .unwrap();
    assert_eq!(webui.len(), 3);
    assert!(webui.iter().all(|row| row.channel == "webui"));
    assert!(!webui.iter().any(|row| row.id == telegram.id));
    let telegram_rows = store
        .list_notifications("telegram", 10, 0, false)
        .await
        .unwrap();
    assert_eq!(telegram_rows.len(), 1);
    assert_eq!(telegram_rows[0].id, telegram.id);

    assert!(
        store
            .mark_notification_read("webui", &webui_ids[0])
            .await
            .unwrap()
    );
    assert_eq!(store.unread_notification_count("webui").await.unwrap(), 2);
    assert!(
        !store
            .mark_notification_read("webui", &telegram.id)
            .await
            .unwrap(),
        "another channel's notification must not be markable as webui"
    );
    assert_eq!(
        store.unread_notification_count("telegram").await.unwrap(),
        1
    );

    assert_eq!(store.mark_all_notifications_read("webui").await.unwrap(), 2);
    assert_eq!(store.unread_notification_count("webui").await.unwrap(), 0);
    assert!(
        store
            .list_notifications("webui", 10, 0, true)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.unread_notification_count("telegram").await.unwrap(),
        1
    );
    assert_eq!(store.mark_all_notifications_read("webui").await.unwrap(), 0);

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_gateway_cron_views_and_actions_are_channel_isolated() {
    let dir = temp_webui_dir("gateway-cron");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let webui_job = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("webui job\n  第二行详细请求".to_string()),
            origin_channel: Some("webui".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    let telegram_job = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("telegram job".to_string()),
            origin_channel: Some("telegram".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    let mut conn = gateway::ConnState::default();

    let listed = gateway::handle_request(&state, &mut conn, "cron.list", serde_json::json!({}))
        .await
        .unwrap();
    let jobs = listed["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1, "{listed}");
    assert_eq!(jobs[0]["id"], webui_job.id.as_str());
    assert_eq!(jobs[0]["originChannel"], "webui");
    assert_eq!(jobs[0]["running"], false);
    assert_eq!(jobs[0]["deliver"], "webui");
    assert_eq!(jobs[0]["prompt"], "webui job\n  第二行详细请求");
    assert_eq!(jobs[0]["promptPreview"], "webui job 第二行详细请求");
    assert!(!listed.to_string().contains(&telegram_job.id));

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "cron.pause",
        serde_json::json!({"id": telegram_job.id}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "not_found");
    assert_eq!(error.message, "计划任务不存在");
    assert!(
        state
            .cron
            .jobs
            .get(&telegram_job.id)
            .unwrap()
            .unwrap()
            .is_runnable()
    );
    gateway::handle_request(
        &state,
        &mut conn,
        "cron.pause",
        serde_json::json!({"id": webui_job.id}),
    )
    .await
    .unwrap();
    assert!(
        state
            .cron
            .jobs
            .get(&webui_job.id)
            .unwrap()
            .unwrap()
            .is_paused()
    );
    gateway::handle_request(
        &state,
        &mut conn,
        "cron.resume",
        serde_json::json!({"id": webui_job.id}),
    )
    .await
    .unwrap();

    let webui_exec = state
        .cron
        .store
        .create_execution(&webui_job.id, "manual", None)
        .await
        .unwrap();
    let telegram_exec = state
        .cron
        .store
        .create_execution(&telegram_job.id, "manual", None)
        .await
        .unwrap();
    let session = state
        .sessions
        .create_cron(
            "m",
            "system".to_string(),
            state.config.workspace.clone(),
            None,
            "cron: webui job",
            "webui",
            &webui_job.id,
            &webui_exec,
        )
        .await
        .unwrap();
    state
        .cron
        .store
        .set_execution_session(&webui_exec, &session.id)
        .await
        .unwrap();
    let file = crate::attachments::store_upload(
        &state.paths,
        &session.id,
        "report.txt",
        Some("text/plain"),
        "测试文件报告内容".as_bytes(),
    )
    .unwrap();
    let files_json = crate::attachments::stored_files_json(std::slice::from_ref(&file));
    session
        .push_message_meta(
            state.sessions.store(),
            "user",
            "run prompt",
            None,
            None,
            None,
            MessageMeta::default(),
        )
        .await
        .unwrap();
    session
        .push_message_meta(
            state.sessions.store(),
            "assistant",
            "report body",
            None,
            None,
            None,
            MessageMeta {
                files_json: files_json.clone(),
                ..MessageMeta::default()
            },
        )
        .await
        .unwrap();
    state
        .cron
        .store
        .set_execution_files(&webui_exec, files_json.as_deref())
        .await
        .unwrap();
    state
        .cron
        .store
        .finish_execution(
            &webui_exec,
            "completed",
            None,
            None,
            Some("delivered"),
            Some("report body"),
        )
        .await
        .unwrap();

    let runs = gateway::handle_request(
        &state,
        &mut conn,
        "cron.runs.list",
        serde_json::json!({"jobId": webui_job.id}),
    )
    .await
    .unwrap();
    let runs = runs["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0]["id"], webui_exec.as_str());
    assert_eq!(runs[0]["jobName"], webui_job.name.as_str());
    assert_eq!(runs[0]["resultPreview"], "report body");
    assert_eq!(runs[0]["sessionCleared"], false);
    assert_eq!(
        runs[0]["attachments"][0]["url"],
        format!("/api/conversations/{}/attachments/{}", session.id, file.id)
    );
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "cron.runs.list",
        serde_json::json!({"jobId": telegram_job.id}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "not_found");

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "cron.run.get",
        serde_json::json!({"id": telegram_exec}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "not_found");

    let detail = gateway::handle_request(
        &state,
        &mut conn,
        "cron.run.get",
        serde_json::json!({"id": webui_exec}),
    )
    .await
    .unwrap();
    assert_eq!(detail["run"]["id"], webui_exec.as_str());
    assert_eq!(detail["resultText"], "report body");
    assert_eq!(detail["run"]["sessionCleared"], false);
    assert_eq!(
        detail["run"]["attachments"][0]["url"],
        format!("/api/conversations/{}/attachments/{}", session.id, file.id)
    );
    let messages = detail["messages"].as_array().unwrap();
    assert!(!messages.is_empty());
    assert!(
        detail.to_string().contains("run prompt"),
        "cron run detail must include the session transcript"
    );
    assert_eq!(detail["hasMore"], false);

    // Pruning the run session keeps the returned text available, and the
    // detail reports that the transcript itself is gone.
    state
        .cron
        .store
        .clear_execution_session(&session.id)
        .await
        .unwrap();
    let detail = gateway::handle_request(
        &state,
        &mut conn,
        "cron.run.get",
        serde_json::json!({"id": webui_exec}),
    )
    .await
    .unwrap();
    assert_eq!(detail["resultText"], "report body");
    assert_eq!(detail["run"]["sessionCleared"], true);
    assert!(detail["run"].get("sessionId").is_none(), "{detail}");
    assert_eq!(detail["messages"].as_array().unwrap().len(), 0);

    for method in ["conversation.get", "conversation.history"] {
        let error = gateway::handle_request(
            &state,
            &mut conn,
            method,
            serde_json::json!({"id": session.id}),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "not_found", "{method}: {error:?}");
    }

    let notification = state
        .sessions
        .store()
        .insert_notification(NewNotification {
            channel: "webui".to_string(),
            target: "inbox".to_string(),
            kind: "cron_result".to_string(),
            title: webui_job.name.clone(),
            body: "report body".to_string(),
            source_session_id: Some(session.id.clone()),
            source_job_id: Some(webui_job.id.clone()),
            source_run_id: Some(webui_exec.clone()),
            files: vec![file.clone()],
        })
        .await
        .unwrap();
    let shell_dir = state.paths.home.join("shell").join(&session.id);
    std::fs::create_dir_all(&shell_dir).unwrap();
    let output_dir = state
        .paths
        .home
        .join("cron")
        .join("output")
        .join(&webui_job.id);
    std::fs::create_dir_all(&output_dir).unwrap();
    std::fs::write(output_dir.join("run.md"), "output").unwrap();
    assert!(
        state.paths.attachments.join(&session.id).exists(),
        "cron session upload directory exists before delete"
    );
    assert_eq!(
        state
            .sessions
            .store()
            .unread_notification_count("webui")
            .await
            .unwrap(),
        1
    );

    gateway::handle_request(
        &state,
        &mut conn,
        "cron.remove",
        serde_json::json!({"id": webui_job.id}),
    )
    .await
    .unwrap();
    assert!(state.cron.jobs.get(&webui_job.id).unwrap().is_none());
    assert!(
        state
            .sessions
            .store()
            .get_session(&session.id)
            .await
            .unwrap()
            .is_none(),
        "cron session row and messages are deleted with the job"
    );
    assert!(
        state
            .sessions
            .store()
            .get_notification(&notification.id)
            .await
            .unwrap()
            .is_none(),
        "job notifications are deleted with the job"
    );
    assert_eq!(
        state
            .sessions
            .store()
            .unread_notification_count("webui")
            .await
            .unwrap(),
        0
    );
    assert!(
        state
            .cron
            .store
            .get_execution(&webui_exec)
            .await
            .unwrap()
            .is_none(),
        "execution ledger row is deleted with the job"
    );
    assert!(
        state
            .cron
            .store
            .list_executions(Some(&webui_job.id), 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!state.paths.attachments.join(&session.id).exists());
    assert!(!shell_dir.exists());
    assert!(!output_dir.exists());
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "cron.remove",
        serde_json::json!({"id": telegram_job.id}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "not_found");
    assert!(state.cron.jobs.get(&telegram_job.id).unwrap().is_some());

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

async fn fake_slow_webui_reply_stream() -> u16 {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let _ = crate::turn_loop::test_support::read_request(&mut socket).await;
            if socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
                )
                .await
                .is_err()
            {
                continue;
            }
            let first = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n";
            let _ = socket.write_all(first.as_bytes()).await;
            let _ = socket.flush().await;
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        }
    });
    port
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webui_gateway_cron_run_and_cancel_are_channel_isolated() {
    let dir = temp_webui_dir("gateway-cron-run");
    let port = fake_slow_webui_reply_stream().await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{port}/v1");
        config.cron.max_parallel_jobs = Some(1);
    })
    .await;
    let webui_job = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("manual run".to_string()),
            origin_channel: Some("webui".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    let second_job = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("second manual run".to_string()),
            origin_channel: Some("webui".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    let telegram_job = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("telegram job".to_string()),
            origin_channel: Some("telegram".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    let mut conn = gateway::ConnState::default();

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "cron.run",
        serde_json::json!({"id": telegram_job.id}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "not_found");

    let started = gateway::handle_request(
        &state,
        &mut conn,
        "cron.run",
        serde_json::json!({"id": webui_job.id}),
    )
    .await
    .unwrap();
    assert_eq!(started["ok"], true);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while !state.cron.is_running(&webui_job.id) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "manual run did not start"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    let listed = gateway::handle_request(&state, &mut conn, "cron.list", serde_json::json!({}))
        .await
        .unwrap();
    let listed_running = listed["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == webui_job.id)
        .and_then(|job| job["running"].as_bool());
    assert_eq!(listed_running, Some(true));
    let parallel = gateway::handle_request(
        &state,
        &mut conn,
        "cron.run",
        serde_json::json!({"id": second_job.id}),
    )
    .await
    .unwrap_err();
    assert_eq!(parallel.code, "conflict");
    let busy = gateway::handle_request(
        &state,
        &mut conn,
        "cron.run",
        serde_json::json!({"id": webui_job.id}),
    )
    .await
    .unwrap_err();
    assert_eq!(busy.code, "conflict");
    gateway::handle_request(
        &state,
        &mut conn,
        "cron.cancel",
        serde_json::json!({"id": webui_job.id}),
    )
    .await
    .unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while state.cron.is_running(&webui_job.id) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "cancelled run did not stop"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let listed = gateway::handle_request(&state, &mut conn, "cron.list", serde_json::json!({}))
        .await
        .unwrap();
    let listed_running = listed["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == webui_job.id)
        .and_then(|job| job["running"].as_bool());
    assert_eq!(listed_running, Some(false));

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turn_bridge_closed_without_terminal_marks_stream_failed() {
    let dir = temp_webui_dir("bridge-closed");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let turn_id = "turn-closed".to_string();
    let (events, rx) = crate::turn::turn_events();
    gateway::spawn_turn_bridge(
        state.clone(),
        session.clone(),
        "hello".to_string(),
        Vec::new(),
        false,
        rx,
    );
    events
        .send(crate::turn::TurnEvent::Started {
            turn_id: turn_id.clone(),
            admission_id: Some("admission-1".to_string()),
        })
        .unwrap();
    drop(events);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let (_, replay, _) =
            state
                .webui
                .subscribe_cursor(&session.id, Some(0), Some(state.webui.epoch()));
        if replay.iter().any(|entry| {
            matches!(
                entry.event,
                ConversationEvent::Failed { ref message_id, .. } if message_id == "turn-turn-closed"
            )
        }) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "bridge close must publish a terminal Failed event: {replay:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(state.webui.live(&session.id).is_none());

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_gateway_notifications_list_and_mark_read() {
    let dir = temp_webui_dir("gateway-notifications");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let store = state.sessions.store();
    let mut ids = Vec::new();
    for index in 0..3 {
        let row = store
            .insert_notification(NewNotification {
                channel: "webui".to_string(),
                target: "inbox".to_string(),
                kind: "cron_result".to_string(),
                title: format!("job{index}"),
                body: "done".to_string(),
                source_session_id: None,
                source_job_id: None,
                source_run_id: None,
                files: Vec::new(),
            })
            .await
            .unwrap();
        ids.push(row.id);
    }
    let telegram = store
        .insert_notification(NewNotification {
            channel: "telegram".to_string(),
            target: "42".to_string(),
            kind: "cron_result".to_string(),
            title: "tg".to_string(),
            body: "done".to_string(),
            source_session_id: None,
            source_job_id: None,
            source_run_id: None,
            files: Vec::new(),
        })
        .await
        .unwrap();
    let orphan = store
        .insert_notification(NewNotification {
            channel: "webui".to_string(),
            target: "inbox".to_string(),
            kind: "cron_result".to_string(),
            title: "deleted job".to_string(),
            body: "orphan".to_string(),
            source_session_id: None,
            source_job_id: Some("deleted-job".to_string()),
            source_run_id: Some("run".to_string()),
            files: Vec::new(),
        })
        .await
        .unwrap();
    let mut conn = gateway::ConnState::default();
    let listed = gateway::handle_request(
        &state,
        &mut conn,
        "notifications.list",
        serde_json::json!({}),
    )
    .await
    .unwrap();
    assert_eq!(listed["notifications"].as_array().unwrap().len(), 3);
    assert_eq!(listed["unreadCount"], 3);
    assert!(!listed.to_string().contains("orphan"));
    assert!(
        store.get_notification(&orphan.id).await.unwrap().is_none(),
        "orphaned notifications are cleaned up on list"
    );
    assert!(listed.to_string().contains("job0"));

    gateway::handle_request(
        &state,
        &mut conn,
        "notifications.mark_read",
        serde_json::json!({"id": ids[0]}),
    )
    .await
    .unwrap();
    let unread = gateway::handle_request(
        &state,
        &mut conn,
        "notifications.list",
        serde_json::json!({"unreadOnly": true}),
    )
    .await
    .unwrap();
    assert_eq!(unread["notifications"].as_array().unwrap().len(), 2);
    assert_eq!(unread["unreadCount"], 2);

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "notifications.mark_read",
        serde_json::json!({"id": telegram.id}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "not_found");

    gateway::handle_request(
        &state,
        &mut conn,
        "notifications.mark_all_read",
        serde_json::json!({}),
    )
    .await
    .unwrap();
    let all = gateway::handle_request(
        &state,
        &mut conn,
        "notifications.list",
        serde_json::json!({}),
    )
    .await
    .unwrap();
    assert_eq!(all["unreadCount"], 0);
    assert!(
        all["notifications"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["read"] == true)
    );
    assert_eq!(
        store.unread_notification_count("telegram").await.unwrap(),
        1
    );

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_attachment_preview_headers_and_ranges() {
    let dir = temp_webui_dir("preview-headers");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "system".to_string(), None, "webui")
        .await
        .unwrap();
    let auth = Arc::new(AuthState::new("token".to_string()));
    let cookie = auth.create_session();
    let server = super::ServerState {
        app: state.clone(),
        auth,
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        HeaderValue::from_str(&format!("{}={cookie}", auth::SESSION_COOKIE)).unwrap(),
    );

    let text = crate::attachments::store_upload(
        &state.paths,
        &session.id,
        "notes.json",
        Some("application/json"),
        br#"{"ok":true}"#,
    )
    .unwrap();
    let response = super::download_attachment(
        State(server.clone()),
        Path((session.id.clone(), text.id.clone())),
        headers.clone(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap(),
        "text/plain; charset=utf-8"
    );
    assert!(
        response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("inline;")
    );
    assert_eq!(
        response
            .headers()
            .get(header::ACCEPT_RANGES)
            .unwrap()
            .to_str()
            .unwrap(),
        "bytes"
    );
    let bytes = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&bytes[..], br#"{"ok":true}"#);

    let archive = crate::attachments::store_upload(
        &state.paths,
        &session.id,
        "bundle.zip",
        Some("application/zip"),
        b"PK-test",
    )
    .unwrap();
    let response = super::download_attachment(
        State(server.clone()),
        Path((session.id.clone(), archive.id.clone())),
        headers.clone(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("attachment;")
    );

    let audio = crate::attachments::store_upload(
        &state.paths,
        &session.id,
        "clip.mp3",
        Some("application/octet-stream"),
        b"0123456789",
    )
    .unwrap();
    assert_eq!(audio.mime, "audio/mpeg");
    let mut range_headers = headers.clone();
    range_headers.insert(header::RANGE, HeaderValue::from_static("bytes=2-5"));
    let response = super::download_attachment(
        State(server.clone()),
        Path((session.id.clone(), audio.id.clone())),
        range_headers,
    )
    .await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_RANGE)
            .unwrap()
            .to_str()
            .unwrap(),
        "bytes 2-5/10"
    );
    assert!(
        response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("inline;")
    );
    let bytes = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&bytes[..], b"2345");

    let mut bad_range_headers = headers;
    bad_range_headers.insert(header::RANGE, HeaderValue::from_static("bytes=50-"));
    let response = super::download_attachment(
        State(server),
        Path((session.id.clone(), audio.id.clone())),
        bad_range_headers,
    )
    .await;
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_attachment_download_allows_cron_session_and_rejects_telegram() {
    let dir = temp_webui_dir("download-permissions");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let cron = state
        .sessions
        .create_cron(
            "m",
            "system".to_string(),
            state.config.workspace.clone(),
            None,
            "cron: webui",
            "webui",
            "job-1",
            "run-1",
        )
        .await
        .unwrap();
    let telegram = state
        .sessions
        .create_with_preset_channel("m", "system".to_string(), None, "telegram")
        .await
        .unwrap();
    let regular = state
        .sessions
        .create_with_preset_channel("m", "system".to_string(), None, "webui")
        .await
        .unwrap();
    let cron_file = crate::attachments::store_upload(
        &state.paths,
        &cron.id,
        "report.txt",
        Some("text/plain"),
        b"hello",
    )
    .unwrap();
    let telegram_file = crate::attachments::store_upload(
        &state.paths,
        &telegram.id,
        "secret.txt",
        Some("text/plain"),
        b"secret",
    )
    .unwrap();

    let auth = Arc::new(AuthState::new("token".to_string()));
    let cookie = auth.create_session();
    let server = super::ServerState {
        app: state.clone(),
        auth,
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        HeaderValue::from_str(&format!("{}={cookie}", auth::SESSION_COOKIE)).unwrap(),
    );

    let response = super::download_attachment(
        State(server.clone()),
        Path((cron.id.clone(), cron_file.id.clone())),
        headers.clone(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&bytes[..], b"hello");

    let response = super::download_attachment(
        State(server.clone()),
        Path((telegram.id.clone(), telegram_file.id.clone())),
        headers.clone(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let mut upload_headers = headers.clone();
    upload_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    let response = super::upload_attachment(
        State(server.clone()),
        Path(cron.id.clone()),
        axum::extract::Query(super::UploadQuery {
            name: Some("cron-upload.txt".to_string()),
        }),
        upload_headers.clone(),
        Body::from("x"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = super::upload_attachment(
        State(server),
        Path(regular.id.clone()),
        axum::extract::Query(super::UploadQuery {
            name: Some("normal.txt".to_string()),
        }),
        upload_headers,
        Body::from("x"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    drop(cron);
    drop(telegram);
    drop(regular);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_subagents_list_and_get_are_channel_scoped() {
    let dir = temp_webui_dir("subagents");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let store = state.sessions.store().clone();
    let parent = state
        .sessions
        .create_with_kind_channel(
            "m",
            "system".to_string(),
            state.config.workspace.clone(),
            None,
            "WebUI Parent",
            "user",
            "webui",
        )
        .await
        .unwrap();
    let telegram_parent = state
        .sessions
        .create_with_kind_channel(
            "m",
            "system".to_string(),
            state.config.workspace.clone(),
            None,
            "Telegram Parent",
            "user",
            "telegram",
        )
        .await
        .unwrap();
    let child_done = state
        .sessions
        .create_with_kind_channel(
            "m",
            "subagent system".to_string(),
            state.config.workspace.clone(),
            None,
            "subagent: done",
            "subagent",
            "webui",
        )
        .await
        .unwrap();
    let child_live = state
        .sessions
        .create_with_kind_channel(
            "m",
            "subagent system".to_string(),
            state.config.workspace.clone(),
            None,
            "subagent: live",
            "subagent",
            "webui",
        )
        .await
        .unwrap();
    let telegram_child = state
        .sessions
        .create_with_kind_channel(
            "m",
            "subagent system".to_string(),
            state.config.workspace.clone(),
            None,
            "subagent: telegram",
            "subagent",
            "telegram",
        )
        .await
        .unwrap();
    child_done
        .push_message(&store, "user", "do the work")
        .await
        .unwrap();
    child_done
        .push_message(&store, "assistant", "finished child result")
        .await
        .unwrap();
    child_live
        .push_message(&store, "user", "watch the live task")
        .await
        .unwrap();
    store
        .add_usage(
            &child_done.id,
            &crate::usage::TokenUsage {
                prompt_tokens: 120,
                completion_tokens: 45,
                total_tokens: 165,
                cached_tokens: 90,
                reasoning_tokens: 0,
            },
            0.012,
        )
        .await
        .unwrap();
    child_live
        .add_usage(
            &store,
            &crate::usage::TokenUsage {
                prompt_tokens: 40,
                completion_tokens: 10,
                total_tokens: 50,
                cached_tokens: 20,
                reasoning_tokens: 0,
            },
            0.002,
        )
        .await
        .unwrap();

    store
        .create_subagent_delegation("deleg_webui", &parent.id, Some("webui"))
        .await
        .unwrap();
    store
        .create_subagent_run(
            "sa-done",
            "deleg_webui",
            &child_done.id,
            0,
            "finish the task",
        )
        .await
        .unwrap();
    store
        .create_subagent_run(
            "sa-live",
            "deleg_webui",
            &child_live.id,
            1,
            "watch the live task",
        )
        .await
        .unwrap();
    let result = crate::subagent::SubagentResult {
        task_index: 0,
        subagent_id: "sa-done".to_string(),
        session_id: child_done.id.clone(),
        status: "completed".to_string(),
        exit_reason: "completed".to_string(),
        truncated: false,
        summary: Some("child summary".to_string()),
        error: None,
        api_calls: 2,
        duration_seconds: 1.25,
        model: "m".to_string(),
        tokens: crate::subagent::SubagentTokens {
            input: 120,
            output: 45,
            cached: 90,
        },
        cost_usd: 0.012,
        summary_truncated: false,
        summary_full_path: None,
        error_full_path: None,
        missed_steer: None,
        missed_steer_full_path: None,
    };
    store
        .finish_subagent_run(
            "sa-done",
            "completed",
            Some(&serde_json::to_string(&result).unwrap()),
        )
        .await
        .unwrap();
    store
        .create_subagent_delegation("deleg_tg", &telegram_parent.id, Some("telegram"))
        .await
        .unwrap();
    store
        .create_subagent_run(
            "sa-tg",
            "deleg_tg",
            &telegram_child.id,
            0,
            "telegram secret",
        )
        .await
        .unwrap();

    state
        .subagents
        .register(crate::subagent::registry::RunningSubagent {
            subagent_id: "sa-live".to_string(),
            delegation_id: "deleg_webui".to_string(),
            parent_session_id: parent.id.clone(),
            child_session_id: child_live.id.clone(),
            goal: "watch the live task".to_string(),
            started_at: std::time::Instant::now(),
            status: "running".to_string(),
            session: child_live.clone(),
            cancel: CancellationToken::new(),
            tool_count: std::sync::atomic::AtomicU32::new(0),
            last_tool: std::sync::Mutex::new(String::new()),
            requests: std::sync::atomic::AtomicU32::new(0),
            iteration: std::sync::atomic::AtomicU32::new(0),
            max_iterations: std::sync::atomic::AtomicU32::new(0),
            last_text: std::sync::Mutex::new(String::new()),
            last_tool_preview: std::sync::Mutex::new(String::new()),
            retry: std::sync::Mutex::new(None),
        });
    state.subagents.note_step("sa-live", 2, 8);
    state.subagents.note_tool_started("sa-live", "read_file");
    state.subagents.note_tool_completed("sa-live", "ok preview");
    state.subagents.note_text("sa-live", "live text");
    state.subagents.note_usage("sa-live");

    let mut conn = gateway::ConnState::default();
    let listed = gateway::handle_request(
        &state,
        &mut conn,
        "subagents.list",
        serde_json::json!({"conversationId": parent.id}),
    )
    .await
    .unwrap();
    assert_eq!(listed["totalCount"], 2);
    assert_eq!(listed["runningCount"], 1);
    let rows = listed["subagents"].as_array().unwrap();
    let done = rows
        .iter()
        .find(|row| row["subagentId"] == "sa-done")
        .unwrap();
    assert_eq!(done["status"], "completed");
    assert_eq!(done["delegationStatus"], "running");
    assert_eq!(done["model"], "m");
    assert_eq!(done["result"]["summary"], "child summary");
    assert_eq!(done["result"]["promptTokens"], 120);
    assert_eq!(done["result"]["completionTokens"], 45);
    assert_eq!(done["result"]["cachedTokens"], 90);
    let live = rows
        .iter()
        .find(|row| row["subagentId"] == "sa-live")
        .unwrap();
    assert_eq!(live["status"], "running");
    assert_eq!(live["live"]["lastTool"], "read_file");
    assert_eq!(live["live"]["lastToolPreview"], "ok preview");
    assert_eq!(live["live"]["toolCount"], 1);
    assert_eq!(live["live"]["requests"], 1);
    assert_eq!(live["live"]["iteration"], 2);
    assert_eq!(live["live"]["maxIterations"], 8);
    assert_eq!(live["live"]["lastText"], "live text");
    assert_eq!(live["live"]["cachedTokens"], 20);
    assert!(live.get("result").is_none());

    let detail = gateway::handle_request(
        &state,
        &mut conn,
        "subagent.get",
        serde_json::json!({"conversationId": parent.id, "subagentId": "sa-done"}),
    )
    .await
    .unwrap();
    assert_eq!(detail["subagent"]["subagentId"], "sa-done");
    assert_eq!(detail["messages"].as_array().unwrap().len(), 2);
    assert!(
        detail["messages"]
            .to_string()
            .contains("finished child result")
    );
    assert_eq!(detail["hasMore"], false);
    let live_detail = gateway::handle_request(
        &state,
        &mut conn,
        "subagent.get",
        serde_json::json!({"conversationId": parent.id, "subagentId": "sa-live"}),
    )
    .await
    .unwrap();
    assert_eq!(live_detail["messages"].as_array().unwrap().len(), 1);
    assert_eq!(live_detail["subagent"]["live"]["lastText"], "live text");
    let conversation = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.get",
        serde_json::json!({"id": parent.id}),
    )
    .await
    .unwrap();
    assert_eq!(conversation["conversation"]["usage"]["promptTokens"], 0);
    assert_eq!(
        conversation["conversation"]["subagentUsage"]["promptTokens"],
        160
    );
    assert_eq!(
        conversation["conversation"]["subagentUsage"]["completionTokens"],
        55
    );
    assert_eq!(
        conversation["conversation"]["subagentUsage"]["totalTokens"],
        215
    );
    assert_eq!(
        conversation["conversation"]["subagentUsage"]["cachedTokens"],
        110
    );
    assert!(
        (conversation["conversation"]["subagentUsage"]["costUsd"]
            .as_f64()
            .unwrap()
            - 0.014)
            .abs()
            < 1e-9
    );

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "subagents.list",
        serde_json::json!({"conversationId": telegram_parent.id}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "not_found");
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "subagent.get",
        serde_json::json!({"conversationId": parent.id, "subagentId": "sa-tg"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "not_found");
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "subagent.get",
        serde_json::json!({"conversationId": telegram_parent.id, "subagentId": "sa-tg"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "not_found");

    // A subagent inherits its parent's channel for search scoping, but it is
    // not an interactive WebUI conversation.
    assert!(
        !view::webui_conversation_exists(&state, &child_done.id)
            .await
            .unwrap()
    );
    assert!(
        view::conversation_detail_by_id(&state, &child_done.id)
            .await
            .unwrap()
            .is_none()
    );
    for (method, params) in [
        (
            "conversation.history",
            serde_json::json!({"id": child_done.id}),
        ),
        (
            "conversation.send",
            serde_json::json!({"id": child_done.id, "text": "hi"}),
        ),
        (
            "conversations.delete",
            serde_json::json!({"id": child_done.id}),
        ),
    ] {
        let error = gateway::handle_request(&state, &mut conn, method, params)
            .await
            .unwrap_err();
        assert_eq!(error.code, "not_found", "{method}");
    }

    let child_file = crate::attachments::store_upload(
        &state.paths,
        &child_done.id,
        "child.txt",
        Some("text/plain"),
        b"webui child",
    )
    .unwrap();
    let tg_file = crate::attachments::store_upload(
        &state.paths,
        &telegram_child.id,
        "tg.txt",
        Some("text/plain"),
        b"telegram child",
    )
    .unwrap();
    let auth = Arc::new(AuthState::new("token".to_string()));
    let cookie = auth.create_session();
    let server = super::ServerState {
        app: state.clone(),
        auth,
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        HeaderValue::from_str(&format!("{}={cookie}", auth::SESSION_COOKIE)).unwrap(),
    );
    let response = super::download_attachment(
        State(server.clone()),
        Path((child_done.id.clone(), child_file.id.clone())),
        headers.clone(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&bytes[..], b"webui child");
    let response = super::download_attachment(
        State(server.clone()),
        Path((telegram_child.id.clone(), tg_file.id.clone())),
        headers.clone(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let mut upload_headers = headers;
    upload_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    let response = super::upload_attachment(
        State(server),
        Path(child_done.id.clone()),
        axum::extract::Query(super::UploadQuery {
            name: Some("child-upload.txt".to_string()),
        }),
        upload_headers,
        Body::from("x"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    state.subagents.finish("sa-live");
    drop(child_done);
    drop(child_live);
    drop(telegram_child);
    drop(parent);
    drop(telegram_parent);
    drop(store);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

async fn start_test_process(
    state: &Arc<AppState>,
    session: &Arc<crate::session::Session>,
    command: &str,
) -> crate::process::ProcessInfo {
    state
        .processes
        .start(
            crate::process::ProcessRequest {
                command: command.to_string(),
                cwd: state.config.workspace.clone(),
                env: None,
                script_dir: state.paths.home.join("shell").join(&session.id),
                notify: false,
            },
            session.clone(),
            state.sessions.store().clone(),
            None,
        )
        .await
        .unwrap()
}

async fn wait_test_process(
    state: &Arc<AppState>,
    session_id: &str,
    id: &str,
    wanted: crate::process::ProcessStatus,
) -> bool {
    for _ in 0..120 {
        let found = state
            .processes
            .list_for_session(session_id)
            .await
            .iter()
            .any(|process| process.id == id && process.status == wanted);
        if found {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn webui_processes_are_session_scoped_and_manageable() {
    use crate::process::ProcessStatus;
    let dir = temp_webui_dir("processes");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let store = state.sessions.store().clone();
    let parent = state
        .sessions
        .create_with_kind_channel(
            "m",
            "system".to_string(),
            state.config.workspace.clone(),
            None,
            "WebUI Parent",
            "user",
            "webui",
        )
        .await
        .unwrap();
    let telegram_parent = state
        .sessions
        .create_with_kind_channel(
            "m",
            "system".to_string(),
            state.config.workspace.clone(),
            None,
            "Telegram Parent",
            "user",
            "telegram",
        )
        .await
        .unwrap();
    let sleep_cmd = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };
    let echo_cmd = if cfg!(windows) {
        "Write-Output 'hello-webui-process'"
    } else {
        "echo hello-webui-process"
    };
    let stdin_cmd = if cfg!(windows) {
        "$line = [Console]::In.ReadLine(); Write-Output ('got:' + $line)"
    } else {
        "IFS= read -r line; echo \"got:$line\""
    };
    let close_cmd = if cfg!(windows) {
        "Write-Output 'waiting-eof'; [void][Console]::In.ReadToEnd()"
    } else {
        "echo waiting-eof; cat >/dev/null"
    };
    let webui_sleep = start_test_process(&state, &parent, sleep_cmd).await;
    let telegram_sleep = start_test_process(&state, &telegram_parent, sleep_cmd).await;
    let echo = start_test_process(&state, &parent, echo_cmd).await;
    let stdin = start_test_process(&state, &parent, stdin_cmd).await;
    let eof = start_test_process(&state, &parent, close_cmd).await;
    assert!(
        wait_test_process(&state, &parent.id, &echo.id, ProcessStatus::Exited).await,
        "echo process did not exit"
    );

    let mut conn = gateway::ConnState::default();
    let listed = gateway::handle_request(
        &state,
        &mut conn,
        "processes.list",
        serde_json::json!({"conversationId": parent.id}),
    )
    .await
    .unwrap();
    assert_eq!(listed["totalCount"], 4);
    assert_eq!(listed["runningCount"], 3);
    let rows = listed["processes"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["id"] == webui_sleep.id));
    assert!(rows.iter().any(|row| row["id"] == echo.id));
    assert!(!listed.to_string().contains(&telegram_sleep.id));
    assert_eq!(rows.last().unwrap()["id"], echo.id);
    assert_eq!(rows.last().unwrap()["status"], "exited");

    let log = gateway::handle_request(
        &state,
        &mut conn,
        "processes.log",
        serde_json::json!({"conversationId": parent.id, "id": echo.id, "limit": 50}),
    )
    .await
    .unwrap();
    assert!(
        log["output"]
            .as_str()
            .unwrap()
            .contains("hello-webui-process"),
        "{log}"
    );
    assert_eq!(log["process"]["status"], "exited");
    assert_eq!(log["truncated"], false);

    gateway::handle_request(
        &state,
        &mut conn,
        "processes.write",
        serde_json::json!({
            "conversationId": parent.id,
            "id": stdin.id,
            "data": "hello",
            "submit": true
        }),
    )
    .await
    .unwrap();
    assert!(
        wait_test_process(&state, &parent.id, &stdin.id, ProcessStatus::Exited).await,
        "stdin process did not exit after write"
    );
    let stdin_log = gateway::handle_request(
        &state,
        &mut conn,
        "processes.log",
        serde_json::json!({"conversationId": parent.id, "id": stdin.id}),
    )
    .await
    .unwrap();
    assert!(
        stdin_log["output"].as_str().unwrap().contains("got:hello"),
        "{stdin_log}"
    );

    gateway::handle_request(
        &state,
        &mut conn,
        "processes.close",
        serde_json::json!({"conversationId": parent.id, "id": eof.id}),
    )
    .await
    .unwrap();
    assert!(
        wait_test_process(&state, &parent.id, &eof.id, ProcessStatus::Exited).await,
        "eof process did not exit after closing stdin"
    );

    let killed = gateway::handle_request(
        &state,
        &mut conn,
        "processes.kill",
        serde_json::json!({"conversationId": parent.id, "id": webui_sleep.id}),
    )
    .await
    .unwrap();
    assert_eq!(killed["process"]["status"], "killed");

    let error = gateway::handle_request(
        &state,
        &mut conn,
        "processes.list",
        serde_json::json!({"conversationId": telegram_parent.id}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "not_found");
    for (method, params) in [
        (
            "processes.log",
            serde_json::json!({"conversationId": parent.id, "id": telegram_sleep.id}),
        ),
        (
            "processes.kill",
            serde_json::json!({"conversationId": parent.id, "id": telegram_sleep.id}),
        ),
        (
            "processes.write",
            serde_json::json!({
                "conversationId": parent.id,
                "id": telegram_sleep.id,
                "data": "x",
                "submit": true
            }),
        ),
        (
            "processes.close",
            serde_json::json!({"conversationId": parent.id, "id": telegram_sleep.id}),
        ),
    ] {
        let error = gateway::handle_request(&state, &mut conn, method, params)
            .await
            .unwrap_err();
        assert_eq!(error.code, "not_found", "{method}");
    }
    assert_eq!(
        state
            .processes
            .list_for_session(&telegram_parent.id)
            .await
            .len(),
        1
    );
    assert!(
        state
            .processes
            .list()
            .await
            .iter()
            .any(|process| process.id == telegram_sleep.id
                && process.status == ProcessStatus::Running)
    );

    state.processes.kill_session(&parent.id).await;
    state.processes.kill_session(&telegram_parent.id).await;
    drop(store);
    drop(parent);
    drop(telegram_parent);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_gateway_compresses_large_frames_after_ws_gzip_negotiation() {
    use axum::extract::ws::WebSocketUpgrade;
    use axum::routing::get;
    use futures::{SinkExt, StreamExt};
    use std::io::Read;
    use tokio_tungstenite::tungstenite::Message as ClientMessage;

    let dir = temp_webui_dir("ws-compression");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let store = state.sessions.store();
    store
        .create_session_with_kind_channel("big", "Big", "m", "sys", "user", "webui")
        .await
        .unwrap();
    let content = "表格内容 ".repeat(400);
    for index in 0..4 {
        store
            .insert_message_with_meta(
                &format!("big-{index}"),
                "big",
                crate::store::NewMessage {
                    role: "user",
                    content: &content,
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
                crate::store::MessageMeta::default(),
            )
            .await
            .unwrap();
    }

    let socket_state = state.clone();
    let router = axum::Router::new().route(
        "/ws",
        get(move |ws: WebSocketUpgrade| {
            let state = socket_state.clone();
            async move {
                ws.max_message_size(gateway::MAX_PAYLOAD_BYTES as usize)
                    .max_frame_size(gateway::MAX_PAYLOAD_BYTES as usize)
                    .on_upgrade(move |socket| gateway::handle_socket(socket, state))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    for (caps, expect_binary) in [
        (serde_json::json!(["ws.gzip"]), true),
        (serde_json::json!([]), false),
    ] {
        let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
            .await
            .unwrap();
        let connect = serde_json::json!({
            "type": "req",
            "id": "1",
            "method": "connect",
            "params": {
                "minProtocol": 1,
                "maxProtocol": 1,
                "client": {"id": "test", "version": "0", "platform": "web"},
                "caps": caps,
            }
        });
        socket
            .send(ClientMessage::Text(connect.to_string().into()))
            .await
            .unwrap();
        loop {
            let message = socket.next().await.unwrap().unwrap();
            let ClientMessage::Text(text) = message else {
                panic!("hello-ok should stay plain text");
            };
            let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
            if parsed["id"] == "1" {
                assert_eq!(parsed["type"], "res");
                assert_eq!(parsed["ok"], true);
                break;
            }
        }

        let request = serde_json::json!({
            "type": "req",
            "id": "2",
            "method": "conversation.get",
            "params": {"id": "big"}
        });
        socket
            .send(ClientMessage::Text(request.to_string().into()))
            .await
            .unwrap();
        let (frame, delivered_binary, json_len) = loop {
            let message = socket.next().await.unwrap().unwrap();
            let (parsed, binary, len) = match message {
                ClientMessage::Text(text) => {
                    let len = text.len();
                    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
                    (parsed, false, len)
                }
                ClientMessage::Binary(payload) => {
                    assert_eq!(payload[0], 0x01);
                    let mut json = String::new();
                    flate2::read::GzDecoder::new(&payload[1..])
                        .read_to_string(&mut json)
                        .unwrap();
                    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
                    (parsed, true, json.len())
                }
                _ => continue,
            };
            // The immediate first tick is an unrelated event frame.
            if parsed["type"] == "res" && parsed["id"] == "2" {
                break (parsed, binary, len);
            }
        };
        assert_eq!(
            delivered_binary,
            expect_binary,
            "caps {:?} should {} a binary frame",
            caps,
            if expect_binary {
                "receive"
            } else {
                "not receive"
            }
        );
        assert!(
            json_len >= 16 * 1024,
            "test payload is only {json_len} bytes"
        );
        assert_eq!(frame["type"], "res");
        assert_eq!(frame["id"], "2");
        assert_eq!(frame["ok"], true);
        assert_eq!(frame["payload"]["conversation"]["meta"]["id"], "big");
    }

    server.abort();
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_gateway_subscribe_omits_snapshot_for_delta_and_keeps_legacy_snapshot() {
    use axum::extract::ws::WebSocketUpgrade;
    use axum::routing::get;
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as ClientMessage;

    type ClientSocket = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    async fn read_response(socket: &mut ClientSocket, id: &str) -> serde_json::Value {
        loop {
            let Some(Ok(message)) = socket.next().await else {
                panic!("socket closed before response {id}");
            };
            let ClientMessage::Text(text) = message else {
                continue;
            };
            let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
            if parsed["type"] == "res" && parsed["id"] == id {
                return parsed;
            }
        }
    }

    async fn request(
        socket: &mut ClientSocket,
        id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> serde_json::Value {
        let frame = serde_json::json!({
            "type": "req",
            "id": id,
            "method": method,
            "params": params,
        });
        socket
            .send(ClientMessage::Text(frame.to_string().into()))
            .await
            .unwrap();
        read_response(socket, id).await
    }

    async fn connect_client(addr: std::net::SocketAddr, caps: serde_json::Value) -> ClientSocket {
        let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
            .await
            .unwrap();
        let hello = request(
            &mut socket,
            "1",
            "connect",
            serde_json::json!({
                "minProtocol": 1,
                "maxProtocol": 1,
                "client": {"id": "test", "version": "0", "platform": "web"},
                "caps": caps,
            }),
        )
        .await;
        assert_eq!(hello["ok"], true);
        socket
    }

    let dir = temp_webui_dir("ws-delta-subscribe");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let store = state.sessions.store();
    store
        .create_session_with_kind_channel("delta", "Delta", "m", "sys", "user", "webui")
        .await
        .unwrap();

    let socket_state = state.clone();
    let router = axum::Router::new().route(
        "/ws",
        get(move |ws: WebSocketUpgrade| {
            let state = socket_state.clone();
            async move {
                ws.max_message_size(gateway::MAX_PAYLOAD_BYTES as usize)
                    .max_frame_size(gateway::MAX_PAYLOAD_BYTES as usize)
                    .on_upgrade(move |socket| gateway::handle_socket(socket, state))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let mut delta_client = connect_client(addr, serde_json::json!(["ws.delta-subscribe"])).await;
    let first = request(
        &mut delta_client,
        "2",
        "conversation.subscribe",
        serde_json::json!({"id": "delta", "sinceSeq": null}),
    )
    .await;
    assert_eq!(first["ok"], true);
    assert_eq!(first["payload"]["snapshot"]["meta"]["id"], "delta");
    assert_eq!(first["payload"]["latestSeq"], 0);
    assert_eq!(first["payload"]["replayGap"], false);
    let epoch = first["payload"]["epoch"]
        .as_str()
        .expect("subscribe result must carry the hub epoch")
        .to_string();
    assert!(!epoch.is_empty());

    state
        .webui
        .publish_event(
            "delta",
            ConversationEvent::TodoUpdated { todos: Vec::new() },
        )
        .await;

    let delta = request(
        &mut delta_client,
        "3",
        "conversation.subscribe",
        serde_json::json!({"id": "delta", "sinceSeq": 0, "epoch": epoch}),
    )
    .await;
    assert_eq!(delta["ok"], true);
    let payload = &delta["payload"];
    assert!(
        payload.get("snapshot").is_none(),
        "delta subscribe must omit snapshot: {payload}"
    );
    assert_eq!(payload["latestSeq"], 1);
    assert_eq!(payload["replayGap"], false);
    let replay = payload["replay"].as_array().unwrap();
    assert_eq!(replay.len(), 1);
    assert_eq!(replay[0]["seq"], 1);
    assert_eq!(replay[0]["event"]["type"], "todo_updated");

    let caught_up = request(
        &mut delta_client,
        "4",
        "conversation.subscribe",
        serde_json::json!({"id": "delta", "sinceSeq": 1, "epoch": epoch}),
    )
    .await;
    assert_eq!(caught_up["ok"], true);
    assert!(caught_up["payload"].get("snapshot").is_none());
    assert_eq!(caught_up["payload"]["replay"].as_array().unwrap().len(), 0);
    assert_eq!(caught_up["payload"]["latestSeq"], 1);

    let ahead = request(
        &mut delta_client,
        "5",
        "conversation.subscribe",
        serde_json::json!({"id": "delta", "sinceSeq": 99, "epoch": epoch}),
    )
    .await;
    assert_eq!(ahead["ok"], true);
    assert_eq!(ahead["payload"]["snapshot"]["meta"]["id"], "delta");
    assert_eq!(ahead["payload"]["replayGap"], true);

    let stale_epoch = request(
        &mut delta_client,
        "6",
        "conversation.subscribe",
        serde_json::json!({"id": "delta", "sinceSeq": 1, "epoch": "stale-run"}),
    )
    .await;
    assert_eq!(stale_epoch["ok"], true);
    assert_eq!(stale_epoch["payload"]["snapshot"]["meta"]["id"], "delta");
    assert_eq!(stale_epoch["payload"]["replayGap"], true);

    let missing = request(
        &mut delta_client,
        "7",
        "conversation.subscribe",
        serde_json::json!({"id": "missing", "sinceSeq": 0, "epoch": epoch}),
    )
    .await;
    assert_eq!(missing["ok"], false);
    assert_eq!(missing["error"]["code"], "not_found");

    let mut legacy_client = connect_client(addr, serde_json::json!([])).await;
    let legacy_first = request(
        &mut legacy_client,
        "2",
        "conversation.subscribe",
        serde_json::json!({"id": "delta", "sinceSeq": null}),
    )
    .await;
    assert_eq!(legacy_first["ok"], true);
    assert_eq!(legacy_first["payload"]["snapshot"]["meta"]["id"], "delta");

    let legacy_delta = request(
        &mut legacy_client,
        "3",
        "conversation.subscribe",
        serde_json::json!({"id": "delta", "sinceSeq": 1}),
    )
    .await;
    assert_eq!(legacy_delta["ok"], true);
    assert_eq!(legacy_delta["payload"]["snapshot"]["meta"]["id"], "delta");

    server.abort();
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_conversation_list_and_history_are_paginated() {
    let dir = temp_webui_dir("conversation-paging");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let store = state.sessions.store();
    for index in 0..5 {
        let id = format!("s{index}");
        let content = format!("preview-{index}");
        store
            .create_session_with_kind_channel(
                &id,
                &format!("Title {index}"),
                "m",
                "sys",
                "user",
                "webui",
            )
            .await
            .unwrap();
        store
            .insert_message_with_meta(
                &format!("msg-{index}"),
                &id,
                crate::store::NewMessage {
                    role: "user",
                    content: &content,
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
                crate::store::MessageMeta::default(),
            )
            .await
            .unwrap();
    }
    store
        .create_session_with_kind_channel("tg", "Telegram", "m", "sys", "user", "telegram")
        .await
        .unwrap();

    let mut conn = gateway::ConnState::default();
    let mut seen = Vec::new();
    for offset in [0, 2] {
        let page = gateway::handle_request(
            &state,
            &mut conn,
            "conversations.list",
            serde_json::json!({"limit": 2, "offset": offset}),
        )
        .await
        .unwrap();
        assert_eq!(page["hasMore"], true);
        let conversations = page["conversations"].as_array().unwrap();
        assert_eq!(conversations.len(), 2);
        assert!(conversations.iter().all(|row| {
            row["preview"]
                .as_str()
                .is_some_and(|text| text.starts_with("preview-"))
        }));
        for row in conversations {
            seen.push(row["id"].as_str().unwrap().to_string());
        }
    }
    let page = gateway::handle_request(
        &state,
        &mut conn,
        "conversations.list",
        serde_json::json!({"limit": 2, "offset": 4}),
    )
    .await
    .unwrap();
    assert_eq!(page["hasMore"], false);
    assert_eq!(page["conversations"].as_array().unwrap().len(), 1);
    seen.push(page["conversations"][0]["id"].as_str().unwrap().to_string());
    assert_eq!(seen.len(), 5);
    assert!(!seen.iter().any(|id| id == "tg"));

    let sid = "history";
    store
        .create_session_with_kind_channel(sid, "History", "m", "sys", "user", "webui")
        .await
        .unwrap();
    store
        .insert_message_with_meta(
            "h-u1",
            sid,
            crate::store::NewMessage {
                role: "user",
                content: "u1",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            crate::store::MessageMeta::default(),
        )
        .await
        .unwrap();
    store
        .insert_message_with_meta(
            "h-a1",
            sid,
            crate::store::NewMessage {
                role: "assistant",
                content: "a1",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            crate::store::MessageMeta::default(),
        )
        .await
        .unwrap();
    store
        .insert_message_with_meta(
            "h-u2",
            sid,
            crate::store::NewMessage {
                role: "user",
                content: "u2",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            crate::store::MessageMeta::default(),
        )
        .await
        .unwrap();
    store
        .insert_message_with_meta(
            "h-atool",
            sid,
            crate::store::NewMessage {
                role: "assistant",
                content: "",
                tool_calls: Some(
                    r#"[{"id":"call-1","name":"read_file","arguments":"{\"path\":\"x.txt\"}"}]"#,
                ),
                tool_call_id: None,
                name: None,
            },
            crate::store::MessageMeta::default(),
        )
        .await
        .unwrap();
    store
        .insert_message_with_meta(
            "h-t1",
            sid,
            crate::store::NewMessage {
                role: "tool",
                content: "tool result",
                tool_calls: None,
                tool_call_id: Some("call-1"),
                name: Some("read_file"),
            },
            crate::store::MessageMeta {
                tool_status: Some("ok".to_string()),
                tool_duration_ms: Some(7),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .insert_message_with_meta(
            "h-a2",
            sid,
            crate::store::NewMessage {
                role: "assistant",
                content: "a2",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            crate::store::MessageMeta::default(),
        )
        .await
        .unwrap();
    store
        .insert_message_with_meta(
            "h-u3",
            sid,
            crate::store::NewMessage {
                role: "user",
                content: "u3",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            crate::store::MessageMeta::default(),
        )
        .await
        .unwrap();
    store
        .insert_message_with_meta(
            "h-a3",
            sid,
            crate::store::NewMessage {
                role: "assistant",
                content: "a3",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            crate::store::MessageMeta::default(),
        )
        .await
        .unwrap();

    let latest = view::conversation_history_page(store, sid, None, Some(1))
        .await
        .unwrap();
    assert!(latest.has_more);
    assert_eq!(latest.messages.len(), 2);
    let before_second = latest.next_before_seq.unwrap();
    let middle = view::conversation_history_page(store, sid, Some(before_second), Some(1))
        .await
        .unwrap();
    assert!(middle.has_more);
    assert_eq!(middle.messages.len(), 2);
    let ChatMessage::Assistant(assistant) = &middle.messages[1] else {
        panic!("expected assistant message");
    };
    let tool_part = assistant
        .parts
        .iter()
        .find(|part| matches!(part, AssistantPart::Tool { .. }))
        .expect("tool part");
    match tool_part {
        AssistantPart::Tool { arguments, .. } => {
            assert_eq!(arguments, r#"{"path":"x.txt"}"#);
        }
        other => panic!("unexpected part: {other:?}"),
    }
    let before_first = middle.next_before_seq.unwrap();
    let first = view::conversation_history_page(store, sid, Some(before_first), Some(1))
        .await
        .unwrap();
    assert!(!first.has_more);
    assert_eq!(first.messages.len(), 2);

    let got = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.get",
        serde_json::json!({"id": sid}),
    )
    .await
    .unwrap();
    assert_eq!(got["conversation"]["messages"].as_array().unwrap().len(), 6);
    assert_eq!(
        state.sessions.cached_len(),
        0,
        "viewing history must not hydrate the full session"
    );

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_gateway_steers_a_running_turn_and_cancels_pending() {
    let dir = temp_webui_dir("gateway-steer");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let (events, _rx) = crate::turn::turn_events();
    assert!(matches!(
        session
            .begin_or_enqueue(
                crate::session::QueuedPrompt {
                    admission_id: uuid::Uuid::new_v4().to_string(),
                    turn_id: uuid::Uuid::new_v4().to_string(),
                    input: crate::turn::TurnInput::text("blocker"),
                    kind: crate::session::PromptKind::User,
                    created_at: crate::store::now(),
                    cancel: tokio_util::sync::CancellationToken::new(),
                    events,
                    from_steer: false,
                },
                crate::session::QueuePlacement::Back,
                8,
            )
            .unwrap(),
        crate::session::StartOutcome::Started(_)
    ));
    let mut conn = gateway::ConnState::default();
    let sent = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.send",
        serde_json::json!({
            "id": session.id,
            "text": "use the other file",
            "delivery": "steer",
            "submissionId": "steer-sub-1",
        }),
    )
    .await
    .unwrap();
    assert_eq!(sent["steered"], true, "{sent}");
    assert_eq!(sent["queued"], false);
    let admission_id = sent["admissionId"].as_str().unwrap().to_string();
    // A retried identical submission while the steer is still pending must
    // report it as steered instead of looking like a no-op.
    let duplicate = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.send",
        serde_json::json!({
            "id": session.id,
            "text": "use the other file",
            "delivery": "steer",
            "submissionId": "steer-sub-1",
        }),
    )
    .await
    .unwrap();
    assert_eq!(duplicate["steered"], true, "{duplicate}");
    assert_eq!(duplicate["queued"], false);
    assert_eq!(duplicate["admissionId"], sent["admissionId"]);
    assert_eq!(session.steer_snapshot().len(), 1);
    let detail = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.get",
        serde_json::json!({"id": session.id}),
    )
    .await
    .unwrap();
    let steers = detail["conversation"]["steers"].as_array().unwrap();
    assert_eq!(steers.len(), 1);
    assert_eq!(steers[0]["id"], admission_id);
    assert_eq!(steers[0]["text"], "use the other file");
    assert_eq!(steers[0]["kind"], "user");

    let removed = gateway::handle_request(
        &state,
        &mut conn,
        "steer.remove",
        serde_json::json!({"id": session.id, "itemId": admission_id}),
    )
    .await
    .unwrap();
    assert_eq!(removed["ok"], true);
    assert!(session.steer_snapshot().is_empty());
    let admission = state
        .sessions
        .store()
        .get_admission(&admission_id)
        .await
        .unwrap()
        .expect("admission remains as cancelled audit row");
    assert_eq!(admission.status, "cancelled");
    session.finish_turn();
    state.sessions.delete(&session.id).await.unwrap();
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn live_merge_keeps_persisted_rows_before_a_steered_notice() {
    let dir = temp_webui_dir("live-merge-steer");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let store = state.sessions.store();
    session.push_message(store, "user", "hello").await.unwrap();
    session
        .push_message(store, "assistant", "working tools")
        .await
        .unwrap();
    session
        .push_message_meta(
            store,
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
    let now = "2026-01-01T00:00:00.000Z".to_string();
    state
        .webui
        .publish_event(
            &session.id,
            ConversationEvent::UserMessage {
                message: UserMessage {
                    id: "user-live".to_string(),
                    role: UserRole::User,
                    text: "hello".to_string(),
                    at: now.clone(),
                    attachments: Vec::new(),
                },
            },
        )
        .await;
    state
        .webui
        .publish_event(
            &session.id,
            ConversationEvent::AssistantStarted {
                message_id: "a1".to_string(),
                turn_id: "t1".to_string(),
            },
        )
        .await;
    state
        .webui
        .publish_event(
            &session.id,
            ConversationEvent::TextDelta {
                message_id: "a1".to_string(),
                delta: "working tools".to_string(),
            },
        )
        .await;
    state
        .webui
        .publish_event(
            &session.id,
            ConversationEvent::SystemMessage {
                message: view::system_message("后台任务通知\n\nbackground done", NoticeTone::Info),
            },
        )
        .await;
    state
        .webui
        .publish_event(
            &session.id,
            ConversationEvent::AssistantStarted {
                message_id: "a2".to_string(),
                turn_id: "t1".to_string(),
            },
        )
        .await;
    state
        .webui
        .publish_event(
            &session.id,
            ConversationEvent::TextDelta {
                message_id: "a2".to_string(),
                delta: "new reply".to_string(),
            },
        )
        .await;
    let detail = view::conversation_detail(&state, &session).await.unwrap();
    let texts = detail
        .messages
        .iter()
        .filter_map(|message| match message {
            ChatMessage::User(user) => Some(user.text.clone()),
            ChatMessage::System(system) => Some(system.text.clone()),
            ChatMessage::Assistant(assistant) => assistant.parts.iter().find_map(|part| {
                if let AssistantPart::Text { text } = part {
                    Some(text.clone())
                } else {
                    None
                }
            }),
        })
        .collect::<Vec<_>>();
    assert!(
        texts.iter().any(|text| text == "working tools"),
        "{texts:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("background done")),
        "{texts:?}"
    );
    assert!(texts.iter().any(|text| text == "new reply"), "{texts:?}");
    assert_eq!(
        texts.iter().filter(|text| text.as_str() == "hello").count(),
        1,
        "live user bubble must not duplicate the persisted row: {texts:?}"
    );
    session.finish_turn();
    state.sessions.delete(&session.id).await.unwrap();
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn conversation_meta_serializes_camel_case() {
    let meta = ConversationMeta {
        id: "c1".to_string(),
        title: "Title".to_string(),
        model: "m".to_string(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        updated_at: "2026-01-01T00:00:00Z".to_string(),
        preview: "hello".to_string(),
        running: false,
    };
    let value = serde_json::to_value(meta).unwrap();
    assert_eq!(value["createdAt"], "2026-01-01T00:00:00Z");
    assert_eq!(value["updatedAt"], "2026-01-01T00:00:00Z");
}

#[tokio::test]
async fn webui_subscribe_missing_conversation_does_not_leak_snapshot_gate() {
    let dir = temp_webui_dir("subscribe-missing-gate");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let mut conn = gateway::ConnState::default();
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.subscribe",
        serde_json::json!({"id": "missing", "sinceSeq": null}),
    )
    .await
    .expect_err("subscribing to a missing conversation must fail");
    assert_eq!(error.code, "not_found");
    assert_eq!(state.webui.gate_count_for_tests(), 0);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_rewind_skips_recovery_notices_but_keeps_similar_user_text() {
    let dir = temp_webui_dir("rewind-notice-exact");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let store = state.sessions.store();
    session.push_message(store, "user", "first").await.unwrap();
    session
        .push_message(store, "assistant", "first answer")
        .await
        .unwrap();
    session.push_message(store, "user", "second").await.unwrap();
    session
        .push_message(
            store,
            "user",
            "[pish 通知] 上一回合因 daemon 中断结束。未完成的工具调用在回放时会标记为结果未知；请检查当前状态再 /discard。",
        )
        .await
        .unwrap();
    session
        .push_message(store, "user", crate::store::RECOVERY_NOTICE)
        .await
        .unwrap();
    let mut conn = gateway::ConnState::default();
    let rewound = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.rewind",
        serde_json::json!({"id": session.id}),
    )
    .await
    .unwrap();
    assert_eq!(rewound["editorText"], "second");
    assert_eq!(rewound["archivedMessages"], 3);

    // A user message with the same loose prefix is a real prompt, not a notice.
    let similar = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    similar.push_message(store, "user", "first").await.unwrap();
    similar
        .push_message(store, "assistant", "answer")
        .await
        .unwrap();
    similar
        .push_message(store, "user", "[pish 通知] 上一回合我还没写完，请继续")
        .await
        .unwrap();
    let rewound = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.rewind",
        serde_json::json!({"id": similar.id}),
    )
    .await
    .unwrap();
    assert_eq!(
        rewound["editorText"],
        "[pish 通知] 上一回合我还没写完，请继续"
    );
    assert_eq!(rewound["archivedMessages"], 1);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_recovery_retry_refuses_when_prompt_row_is_missing() {
    let dir = temp_webui_dir("retry-missing-row");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    session.push_message(&store, "user", "first").await.unwrap();
    session
        .push_message(&store, "assistant", "first answer")
        .await
        .unwrap();
    let crash_id = uuid::Uuid::new_v4().to_string();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &crash_id,
            session_id: &id,
            submission_id: "crashed-missing",
            text: "lost second prompt",
            origin: Some("webui:test"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    store
        .mark_admission_started(&crash_id, "turn-crashed")
        .await
        .unwrap();
    store.recover_turn_runtime().await.unwrap();
    drop(session);
    assert!(state.sessions.forget(&id));
    let session = state.sessions.resume(&id).await.unwrap();
    assert!(session.is_queue_paused());
    let before: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    let mut conn = gateway::ConnState::default();
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.retry",
        serde_json::json!({"id": id, "submissionId": "retry-missing-1"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_state", "{}", error.message);
    assert!(error.message.contains("尚未写入会话"), "{}", error.message);
    assert!(error.message.contains("丢弃未知回合"), "{}", error.message);
    let after: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    assert_eq!(after, before, "refused retry must keep the transcript");
    assert_eq!(
        store
            .get_admission(&crash_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::store::AdmissionStatus::Unknown.as_str()
    );
    assert!(session.is_queue_paused());
    assert_eq!(
        store.get_session(&id).await.unwrap().unwrap().queue_paused,
        1
    );
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_recovery_retry_refuses_stale_identical_prompt_row() {
    let dir = temp_webui_dir("retry-stale-identical");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    session.push_message(&store, "user", "first").await.unwrap();
    session
        .push_message(&store, "assistant", "first answer")
        .await
        .unwrap();
    // Same text as the crashed admission, but written before that admission
    // started: it is an older completed prompt, not the crashed turn's row.
    session
        .push_message(&store, "user", "second")
        .await
        .unwrap();
    let crash_id = uuid::Uuid::new_v4().to_string();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &crash_id,
            session_id: &id,
            submission_id: "crashed-stale-identical",
            text: "second",
            origin: Some("webui:test"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    // Ensure the stale row is strictly older than the admission start time.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    store
        .mark_admission_started(&crash_id, "turn-crashed")
        .await
        .unwrap();
    store.recover_turn_runtime().await.unwrap();
    drop(session);
    assert!(state.sessions.forget(&id));
    let session = state.sessions.resume(&id).await.unwrap();
    let before: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    let mut conn = gateway::ConnState::default();
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.retry",
        serde_json::json!({"id": id, "submissionId": "retry-stale-1"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_state", "{}", error.message);
    assert!(error.message.contains("尚未写入会话"), "{}", error.message);
    let after: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    assert_eq!(after, before);
    assert!(session.is_queue_paused());
    assert_eq!(
        store
            .get_admission(&crash_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::store::AdmissionStatus::Unknown.as_str()
    );
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_recovery_retry_refuses_non_user_admission() {
    let dir = temp_webui_dir("retry-notice-admission");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    session.push_message(&store, "user", "first").await.unwrap();
    session
        .push_message(&store, "assistant", "first answer")
        .await
        .unwrap();
    let crash_id = uuid::Uuid::new_v4().to_string();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &crash_id,
            session_id: &id,
            submission_id: "crashed-notice",
            text: "background notice",
            origin: Some("webui:test"),
            kind: "notice",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    store
        .mark_admission_started(&crash_id, "turn-crashed")
        .await
        .unwrap();
    store.recover_turn_runtime().await.unwrap();
    drop(session);
    assert!(state.sessions.forget(&id));
    let session = state.sessions.resume(&id).await.unwrap();
    let before: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    let mut conn = gateway::ConnState::default();
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.retry",
        serde_json::json!({"id": id, "submissionId": "retry-notice-1"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid_state", "{}", error.message);
    assert!(error.message.contains("后台通知"), "{}", error.message);
    assert!(error.message.contains("丢弃未知回合"), "{}", error.message);
    let after: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    assert_eq!(after, before);
    assert_eq!(
        store
            .get_admission(&crash_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::store::AdmissionStatus::Unknown.as_str()
    );
    assert!(session.is_queue_paused());
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webui_retry_replayed_incomplete_submission_returns_clear_error_and_clears_interrupted() {
    use crate::turn_loop::test_support::{spawn, stop_stream, text_stream};
    let dir = temp_webui_dir("retry-incomplete");
    let server = spawn(vec![stop_stream(&text_stream("fresh reply"))]).await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{}/v1", server.port);
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    session.push_message(&store, "user", "first").await.unwrap();
    session
        .push_message(&store, "assistant", "first answer")
        .await
        .unwrap();
    let crash_id = uuid::Uuid::new_v4().to_string();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &crash_id,
            session_id: &id,
            submission_id: "retry-incomplete-1",
            text: "second",
            origin: Some("webui:test"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    store
        .mark_admission_started(&crash_id, "turn-crashed")
        .await
        .unwrap();
    session
        .push_message(&store, "user", "second")
        .await
        .unwrap();
    store.recover_turn_runtime().await.unwrap();
    drop(session);
    assert!(state.sessions.forget(&id));
    let session = state.sessions.resume(&id).await.unwrap();
    let before: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();

    let mut conn = gateway::ConnState::default();
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.retry",
        serde_json::json!({"id": id, "submissionId": "retry-incomplete-1"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "submission_incomplete", "{}", error.message);
    assert!(error.retryable.unwrap_or(false));
    assert!(error.message.contains("丢弃未知回合"), "{}", error.message);
    assert!(session.is_queue_paused());
    assert_eq!(
        store
            .get_admission(&crash_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::store::AdmissionStatus::Unknown.as_str()
    );
    let after: Vec<String> = session
        .messages_snapshot()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    assert_eq!(after, before);

    // A fresh submission id still works and clears interrupted_at.
    let started = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.retry",
        serde_json::json!({"id": id, "submissionId": "retry-fresh-2"}),
    )
    .await
    .unwrap();
    assert_eq!(started["paused"], false, "{started}");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let rows = store.load_messages(&id).await.unwrap();
        let done = rows
            .iter()
            .any(|row| row.role == "assistant" && row.content.contains("fresh reply"));
        if done && !session.is_busy() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("recovery retry turn did not finish: {rows:?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let persisted = store.get_session(&id).await.unwrap().unwrap();
    assert!(persisted.interrupted_at.is_none());
    assert!(persisted.queue_paused == 0);
    assert!(session.info().interrupted_at.is_none());
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

async fn spawn_slow_model(delay_ms: u64, body: String) -> u16 {
    use crate::turn_loop::test_support::read_request;
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let _ = read_request(&mut socket).await;
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.flush().await;
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let _ = socket.shutdown().await;
        }
    });
    port
}

async fn wait_for_reply(store: &Store, id: &str, session: &crate::session::Session) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let rows = store.load_messages(id).await.unwrap();
        let done = rows
            .iter()
            .any(|row| row.role == "assistant" && row.content.contains("fresh reply"));
        if done && !session.is_busy() {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("retried turn did not finish: {rows:?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webui_concurrent_recovery_retries_execute_once() {
    use crate::turn_loop::test_support::text_stream;
    let dir = temp_webui_dir("retry-concurrent");
    let port = spawn_slow_model(600, text_stream("fresh reply")).await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{port}/v1");
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    session.push_message(&store, "user", "first").await.unwrap();
    session
        .push_message(&store, "assistant", "first answer")
        .await
        .unwrap();
    let crash_id = uuid::Uuid::new_v4().to_string();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &crash_id,
            session_id: &id,
            submission_id: "crashed-concurrent",
            text: "second",
            origin: Some("webui:test"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    store
        .mark_admission_started(&crash_id, "turn-crashed")
        .await
        .unwrap();
    session
        .push_message(&store, "user", "second")
        .await
        .unwrap();
    store.recover_turn_runtime().await.unwrap();
    drop(session);
    assert!(state.sessions.forget(&id));
    let session = state.sessions.resume(&id).await.unwrap();

    let mut conn_a = gateway::ConnState::default();
    let mut conn_b = gateway::ConnState::default();
    let state_a = state.clone();
    let state_b = state.clone();
    let id_a = id.clone();
    let id_b = id.clone();
    let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            gateway::handle_request(
                &state_a,
                &mut conn_a,
                "conversation.retry",
                serde_json::json!({"id": id_a, "submissionId": "retry-a"}),
            ),
            gateway::handle_request(
                &state_b,
                &mut conn_b,
                "conversation.retry",
                serde_json::json!({"id": id_b, "submissionId": "retry-b"}),
            ),
        )
    })
    .await
    .expect("concurrent retries must not deadlock");
    let outcomes = [first, second];
    let ok_count = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    let errors: Vec<_> = outcomes
        .iter()
        .filter_map(|outcome| outcome.as_ref().err())
        .collect();
    assert_eq!(
        ok_count, 1,
        "only one concurrent retry may submit: {outcomes:?}"
    );
    assert_eq!(errors.len(), 1, "{outcomes:?}");
    assert_eq!(errors[0].code, "invalid_state", "{}", errors[0].message);
    assert!(
        errors[0].message.contains("正在运行"),
        "{}",
        errors[0].message
    );

    wait_for_reply(&store, &id, &session).await;
    let rows = store.load_messages(&id).await.unwrap();
    let contents: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| (row.role.as_str(), row.content.as_str()))
        .collect();
    assert_eq!(
        contents,
        vec![
            ("user", "first"),
            ("assistant", "first answer"),
            ("user", "second"),
            ("assistant", "fresh reply"),
        ],
        "concurrent retries must not execute the prompt twice"
    );
    assert_eq!(
        store
            .get_admission(&crash_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::store::AdmissionStatus::Interrupted.as_str()
    );
    let retry_admissions = [
        store.admission_by_submission(&id, "retry-a").await.unwrap(),
        store.admission_by_submission(&id, "retry-b").await.unwrap(),
    ];
    assert_eq!(
        retry_admissions.iter().filter(|row| row.is_some()).count(),
        1
    );
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webui_concurrent_retry_and_discard_stay_consistent() {
    use crate::turn_loop::test_support::text_stream;
    let dir = temp_webui_dir("retry-discard-concurrent");
    let port = spawn_slow_model(200, text_stream("fresh reply")).await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{port}/v1");
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    session.push_message(&store, "user", "first").await.unwrap();
    session
        .push_message(&store, "assistant", "first answer")
        .await
        .unwrap();
    let crash_id = uuid::Uuid::new_v4().to_string();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &crash_id,
            session_id: &id,
            submission_id: "crashed-retry-discard",
            text: "second",
            origin: Some("webui:test"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    store
        .mark_admission_started(&crash_id, "turn-crashed")
        .await
        .unwrap();
    session
        .push_message(&store, "user", "second")
        .await
        .unwrap();
    store.recover_turn_runtime().await.unwrap();
    drop(session);
    assert!(state.sessions.forget(&id));
    let session = state.sessions.resume(&id).await.unwrap();

    let mut conn_retry = gateway::ConnState::default();
    let mut conn_discard = gateway::ConnState::default();
    let state_retry = state.clone();
    let state_discard = state.clone();
    let id_retry = id.clone();
    let id_discard = id.clone();
    let (retried, discarded) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            gateway::handle_request(
                &state_retry,
                &mut conn_retry,
                "conversation.retry",
                serde_json::json!({"id": id_retry, "submissionId": "retry-with-discard"}),
            ),
            gateway::handle_request(
                &state_discard,
                &mut conn_discard,
                "conversation.discard",
                serde_json::json!({"id": id_discard}),
            ),
        )
    })
    .await
    .expect("retry and discard must not deadlock");
    retried.expect("retry should succeed either before or after discard");
    discarded.expect("discard should succeed");
    wait_for_reply(&store, &id, &session).await;
    let rows = store.load_messages(&id).await.unwrap();
    let contents: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| (row.role.as_str(), row.content.as_str()))
        .collect();
    assert_eq!(
        contents,
        vec![
            ("user", "first"),
            ("assistant", "first answer"),
            ("user", "second"),
            ("assistant", "fresh reply"),
        ]
    );
    assert_eq!(
        store
            .get_admission(&crash_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::store::AdmissionStatus::Interrupted.as_str()
    );
    assert!(!session.is_queue_paused());
    assert!(store.get_session(&id).await.unwrap().unwrap().queue_paused == 0);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_retry_submit_failure_rolls_back_pause_and_unknown_state() {
    let dir = temp_webui_dir("retry-rollback");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    session.push_message(&store, "user", "first").await.unwrap();
    session
        .push_message(&store, "assistant", "first answer")
        .await
        .unwrap();
    let stored = crate::attachments::store_image(
        &state.paths,
        &id,
        &crate::turn::ImageData {
            mime: "image/png".to_string(),
            data: b"not-a-real-png".to_vec(),
        },
    )
    .unwrap();
    let attachments_json = serde_json::to_string(&vec![stored]).unwrap();
    let crash_id = uuid::Uuid::new_v4().to_string();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &crash_id,
            session_id: &id,
            submission_id: "crashed-rollback",
            text: "second",
            origin: Some("webui:test"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    store
        .mark_admission_started(&crash_id, "turn-crashed")
        .await
        .unwrap();
    session
        .push_message_meta(
            &store,
            "user",
            "second",
            None,
            None,
            None,
            MessageMeta {
                attachments_json: Some(attachments_json),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store.recover_turn_runtime().await.unwrap();
    drop(session);
    assert!(state.sessions.forget(&id));
    let session = state.sessions.resume(&id).await.unwrap();
    let before: Vec<(String, String)> = session
        .messages_snapshot()
        .iter()
        .map(|row| (row.role.clone(), row.content.clone()))
        .collect();
    let interrupted_before = session.info().interrupted_at.clone();
    assert!(interrupted_before.is_some());

    // Make queue image persistence fail after rewind + resolve: the retry
    // input loads from the stored image directory, while submit writes to the
    // per-session "queue" directory, which is sabotaged with a file here.
    let queue_path = state.paths.attachments.join(&id).join("queue");
    std::fs::write(&queue_path, b"blocks directory creation").unwrap();
    let mut conn = gateway::ConnState::default();
    let error = gateway::handle_request(
        &state,
        &mut conn,
        "conversation.retry",
        serde_json::json!({"id": id, "submissionId": "retry-rollback-1"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "submit_failed", "{}", error.message);

    let after: Vec<(String, String)> = session
        .messages_snapshot()
        .iter()
        .map(|row| (row.role.clone(), row.content.clone()))
        .collect();
    assert_eq!(after, before, "failed retry must restore the transcript");
    assert_eq!(
        store.load_messages(&id).await.unwrap().len(),
        before.len(),
        "persisted transcript must be restored too"
    );
    assert_eq!(
        store
            .get_admission(&crash_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        crate::store::AdmissionStatus::Unknown.as_str(),
        "resolved admission must reopen as unknown"
    );
    assert!(
        store
            .admission_by_submission(&id, "retry-rollback-1")
            .await
            .unwrap()
            .is_none(),
        "failed submit must not leave a retry admission behind"
    );
    assert!(session.is_queue_paused());
    assert!(session.info().queue_paused);
    assert_eq!(
        session.info().interrupted_at.as_deref(),
        interrupted_before.as_deref()
    );
    let persisted = store.get_session(&id).await.unwrap().unwrap();
    assert_eq!(persisted.queue_paused, 1);
    assert_eq!(
        persisted.interrupted_at.as_deref(),
        interrupted_before.as_deref()
    );
    std::fs::remove_file(&queue_path).unwrap();
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_retry_survives_connection_abort_after_rewind() {
    use crate::turn_loop::test_support::{spawn, stop_stream, text_stream};
    let dir = temp_webui_dir("retry-disconnect");
    let server = spawn(vec![stop_stream(&text_stream("fresh reply"))]).await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{}/v1", server.port);
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    session.push_message(&store, "user", "first").await.unwrap();
    session
        .push_message(&store, "assistant", "first answer")
        .await
        .unwrap();
    let second = session
        .push_message(&store, "user", "second")
        .await
        .unwrap();
    session
        .push_message_meta(
            &store,
            "assistant",
            "[Previous turn ended before a reply was produced.]",
            None,
            None,
            None,
            MessageMeta {
                finish_reason: Some("failed_turn".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Hold the snapshot publication gate so the retry task parks after
    // archiving the old turn and before it can submit the replacement.
    let gate = state.webui.begin_snapshot(&id).await;
    let retry_state = state.clone();
    let retry_id = id.clone();
    let retry_task = tokio::spawn(async move {
        let mut conn = gateway::ConnState::default();
        gateway::handle_request(
            &retry_state,
            &mut conn,
            "conversation.retry",
            serde_json::json!({"id": retry_id, "submissionId": "retry-disconnect-1"}),
        )
        .await
    });

    // Wait until the rewind has committed: only the earlier turn remains
    // active. The retry is now parked on the publication gate, so it cannot
    // have submitted the replacement yet.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let rows = store.load_messages(&id).await.unwrap();
        if rows.len() == 2 {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("retry did not archive the failed turn before resending: {rows:?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    // This is what dropping the connection-owned JoinSet does to an in-flight
    // async RPC.
    retry_task.abort();
    assert!(retry_task.await.unwrap_err().is_cancelled());
    assert_eq!(
        store.load_messages(&id).await.unwrap().len(),
        2,
        "retry must be aborted after archiving but before resending"
    );

    drop(gate);

    // The detached retry must still finish resending; otherwise the transcript
    // is left with the archived turn and no replacement.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let rows = store.load_messages(&id).await.unwrap();
        let done = rows
            .iter()
            .any(|row| row.role == "assistant" && row.content.contains("fresh reply"));
        if done && !session.is_busy() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("retry aborted with the connection never resent the turn: {rows:?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let rows = store.load_messages(&id).await.unwrap();
    let contents: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| (row.role.as_str(), row.content.as_str()))
        .collect();
    assert_eq!(
        contents,
        vec![
            ("user", "first"),
            ("assistant", "first answer"),
            ("user", "second"),
            ("assistant", "fresh reply"),
        ],
        "an aborted connection must not leave the old turn archived without a resend"
    );
    assert!(
        store.load_message(&id, &second.id).await.unwrap().is_some(),
        "the original prompt stays archived for audit"
    );
    assert_eq!(
        store.get_session(&id).await.unwrap().unwrap().queue_paused,
        0
    );
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_retry_over_websocket_survives_disconnect_after_rewind() {
    use crate::turn_loop::test_support::{spawn, stop_stream, text_stream};
    use axum::extract::ws::WebSocketUpgrade;
    use axum::routing::get;
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as ClientMessage;

    let dir = temp_webui_dir("retry-ws-disconnect");
    let model = spawn(vec![stop_stream(&text_stream("fresh reply"))]).await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{}/v1", model.port);
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    session.push_message(&store, "user", "first").await.unwrap();
    session
        .push_message(&store, "assistant", "first answer")
        .await
        .unwrap();
    session
        .push_message(&store, "user", "second")
        .await
        .unwrap();
    session
        .push_message_meta(
            &store,
            "assistant",
            "[Previous turn ended before a reply was produced.]",
            None,
            None,
            None,
            MessageMeta {
                finish_reason: Some("failed_turn".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let socket_state = state.clone();
    let router = axum::Router::new().route(
        "/ws",
        get(move |ws: WebSocketUpgrade| {
            let state = socket_state.clone();
            async move {
                ws.max_message_size(gateway::MAX_PAYLOAD_BYTES as usize)
                    .max_frame_size(gateway::MAX_PAYLOAD_BYTES as usize)
                    .on_upgrade(move |socket| gateway::handle_socket(socket, state))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
        .await
        .unwrap();
    let connect = serde_json::json!({
        "type": "req",
        "id": "1",
        "method": "connect",
        "params": {
            "minProtocol": 1,
            "maxProtocol": 1,
            "client": {"id": "test", "version": "0", "platform": "web"},
            "caps": [],
        }
    });
    socket
        .send(ClientMessage::Text(connect.to_string().into()))
        .await
        .unwrap();
    loop {
        let Some(Ok(ClientMessage::Text(text))) = socket.next().await else {
            panic!("gateway closed before connect response");
        };
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        if parsed["type"] == "res" && parsed["id"] == "1" {
            assert_eq!(parsed["ok"], true);
            break;
        }
    }

    // Hold the snapshot publication gate so the retry is guaranteed to be
    // parked after archiving the old turn and before submitting the new one.
    let gate = state.webui.begin_snapshot(&id).await;
    let retry = serde_json::json!({
        "type": "req",
        "id": "2",
        "method": "conversation.retry",
        "params": {"id": id, "submissionId": "retry-ws-disconnect-1"},
    });
    socket
        .send(ClientMessage::Text(retry.to_string().into()))
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let rows = store.load_messages(&id).await.unwrap();
        if rows.len() == 2 {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("retry did not archive the failed turn before resending: {rows:?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    // Close the client socket before the retry can resend. The gateway loop
    // exits and drops its connection-owned JoinSet, aborting pending async
    // RPC tasks; wait until the server has closed its side too.
    socket.close(None).await.unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        match tokio::time::timeout_at(deadline, socket.next()).await {
            Ok(None | Some(Err(_))) => break,
            Ok(Some(Ok(_))) => {}
            Err(_) => panic!("gateway did not close the socket after client disconnect"),
        }
    }
    assert_eq!(
        store.load_messages(&id).await.unwrap().len(),
        2,
        "retry must be interrupted after archiving but before resending"
    );

    drop(gate);

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let rows = store.load_messages(&id).await.unwrap();
        let done = rows
            .iter()
            .any(|row| row.role == "assistant" && row.content.contains("fresh reply"));
        if done && !session.is_busy() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("retry aborted with the WebSocket never resent the turn: {rows:?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let rows = store.load_messages(&id).await.unwrap();
    let contents: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| (row.role.as_str(), row.content.as_str()))
        .collect();
    assert_eq!(
        contents,
        vec![
            ("user", "first"),
            ("assistant", "first answer"),
            ("user", "second"),
            ("assistant", "fresh reply"),
        ],
        "closing the WebSocket must not leave the old turn archived without a resend"
    );
    assert_eq!(
        store.get_session(&id).await.unwrap().unwrap().queue_paused,
        0
    );
    server.abort();
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn webui_retry_shutdown_after_rewind_rolls_back_instead_of_resending() {
    let dir = temp_webui_dir("retry-shutdown");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    session.push_message(&store, "user", "first").await.unwrap();
    session
        .push_message(&store, "assistant", "first answer")
        .await
        .unwrap();
    session
        .push_message(&store, "user", "second")
        .await
        .unwrap();
    session
        .push_message_meta(
            &store,
            "assistant",
            "[Previous turn ended before a reply was produced.]",
            None,
            None,
            None,
            MessageMeta {
                finish_reason: Some("failed_turn".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let before: Vec<(String, String)> = session
        .messages_snapshot()
        .iter()
        .map(|row| (row.role.clone(), row.content.clone()))
        .collect();

    let gate = state.webui.begin_snapshot(&id).await;
    let retry_state = state.clone();
    let retry_id = id.clone();
    let retry_task = tokio::spawn(async move {
        let mut conn = gateway::ConnState::default();
        gateway::handle_request(
            &retry_state,
            &mut conn,
            "conversation.retry",
            serde_json::json!({"id": retry_id, "submissionId": "retry-shutdown-1"}),
        )
        .await
    });

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        if store.load_messages(&id).await.unwrap().len() == 2 {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("retry did not archive the failed turn before shutdown");
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    // The daemon starts shutting down while the detached retry is parked
    // between the rewind and the resend, and the connection disappears.
    state.shutdown.cancel();
    retry_task.abort();
    assert!(retry_task.await.unwrap_err().is_cancelled());
    drop(gate);

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    let after = loop {
        let rows = store.load_messages(&id).await.unwrap();
        let snapshot: Vec<(String, String)> = session
            .messages_snapshot()
            .iter()
            .map(|row| (row.role.clone(), row.content.clone()))
            .collect();
        // `restore_rewind` commits the rows before refreshing the in-memory
        // transcript, so wait for both views to settle before asserting.
        if rows.len() == before.len() && snapshot == before {
            break snapshot;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "shutdown must restore the archived transcript: db={rows:?} memory={snapshot:?}"
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    assert_eq!(
        after, before,
        "shutdown must roll back the rewind instead of leaving it archived"
    );
    assert!(
        store
            .admission_by_submission(&id, "retry-shutdown-1")
            .await
            .unwrap()
            .is_none(),
        "shutdown rollback must not leave a retry admission behind"
    );
    assert!(!session.is_busy());
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

fn drain_upserts(
    rx: &mut tokio::sync::broadcast::Receiver<crate::webui::hub::HubBroadcast>,
    id: &str,
    out: &mut Vec<ConversationMeta>,
) {
    while let Ok(item) = rx.try_recv() {
        if let crate::webui::hub::HubBroadcast::Upsert { conversation } = item
            && conversation.id == id
        {
            out.push(conversation);
        }
    }
}

async fn wait_settled_upserts(
    session: &Arc<crate::session::Session>,
    rx: &mut tokio::sync::broadcast::Receiver<crate::webui::hub::HubBroadcast>,
) -> Vec<ConversationMeta> {
    let mut upserts = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(crate::webui::hub::HubBroadcast::Upsert { conversation }))
                if conversation.id == session.id =>
            {
                let settled = !conversation.running && !session.is_busy();
                upserts.push(conversation);
                if settled {
                    break;
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                panic!("webui broadcast closed before settled upsert: {upserts:?}");
            }
            Err(_) => panic!("timed out waiting for settled upsert: {upserts:?}"),
        }
    }
    drain_upserts(rx, &session.id, &mut upserts);
    upserts
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_turn_upsert_reports_not_running() {
    use crate::turn_loop::test_support::{spawn, stop_stream, text_stream};
    let dir = temp_webui_dir("upsert-terminal");
    let server = spawn(vec![stop_stream(&text_stream("finished"))]).await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{}/v1", server.port);
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let mut broadcasts = state.webui.subscribe_broadcast();
    // No bridge spawned: before the queue-side authoritative publish this path
    // emitted no upsert at all, so the regression test deterministically times
    // out on the old code instead of depending on bridge scheduling.
    let (events, _rx) = crate::turn::turn_events();
    let outcome = crate::daemon::submit_turn(
        state.clone(),
        session.clone(),
        crate::turn::TurnInput::text("hello"),
        CancellationToken::new(),
        events,
        crate::session::PromptKind::User,
        crate::session::QueuePlacement::Back,
        None,
    )
    .await
    .unwrap();
    assert!(outcome.started);

    let upserts = wait_settled_upserts(&session, &mut broadcasts).await;
    assert_eq!(
        upserts.iter().map(|meta| meta.running).collect::<Vec<_>>(),
        vec![false],
        "the settled turn must publish exactly one running=false upsert: {upserts:?}"
    );
    let meta = view::conversation_meta(&state, &session).await.unwrap();
    assert!(!meta.running);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_turn_upsert_stays_running_until_queue_drains() {
    use crate::turn_loop::test_support::{spawn, stop_stream, text_stream};
    let dir = temp_webui_dir("upsert-queued");
    let server = spawn(vec![
        stop_stream(&text_stream("first reply")),
        stop_stream(&text_stream("second reply")),
    ])
    .await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{}/v1", server.port);
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();

    let store = state.sessions.store();
    let admission_id = uuid::Uuid::new_v4().to_string();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &admission_id,
            session_id: &session.id,
            submission_id: "queued-first",
            text: "first",
            origin: Some("webui:test"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    let (events1, _rx1) = crate::turn::turn_events();
    let first_prompt = crate::session::QueuedPrompt {
        admission_id,
        turn_id: uuid::Uuid::new_v4().to_string(),
        input: crate::turn::TurnInput::text("first"),
        kind: crate::session::PromptKind::User,
        created_at: crate::store::now(),
        cancel: CancellationToken::new(),
        events: events1,
        from_steer: false,
    };
    let first = match session
        .begin_or_enqueue(first_prompt, crate::session::QueuePlacement::Back, 32)
        .unwrap()
    {
        crate::session::StartOutcome::Started(prompt) => *prompt,
        other => panic!("first prompt must start: {other:?}"),
    };
    let (events2, _rx2) = crate::turn::turn_events();
    let queued = crate::daemon::submit_turn(
        state.clone(),
        session.clone(),
        crate::turn::TurnInput::text("second"),
        CancellationToken::new(),
        events2,
        crate::session::PromptKind::User,
        crate::session::QueuePlacement::Back,
        None,
    )
    .await
    .unwrap();
    assert!(queued.queued, "second prompt must queue behind the first");

    let mut broadcasts = state.webui.subscribe_broadcast();
    crate::daemon::spawn_run_queue(state.clone(), session.clone(), first);
    let upserts = wait_settled_upserts(&session, &mut broadcasts).await;
    let running_positions: Vec<bool> = upserts.iter().map(|meta| meta.running).collect();
    // Exactly one running=true when the first turn hands off to the queued
    // prompt, then one running=false when the queue drains: no intermediate
    // false and no duplicate boundary broadcasts.
    assert_eq!(
        running_positions,
        vec![true, false],
        "unexpected upsert sequence: {upserts:?}"
    );
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_queue_shutdown_publishes_not_running() {
    let dir = temp_webui_dir("upsert-shutdown");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let (events, _rx) = crate::turn::turn_events();
    let prompt = crate::session::QueuedPrompt {
        admission_id: uuid::Uuid::new_v4().to_string(),
        turn_id: uuid::Uuid::new_v4().to_string(),
        input: crate::turn::TurnInput::text("interrupted by shutdown"),
        kind: crate::session::PromptKind::User,
        created_at: crate::store::now(),
        cancel: CancellationToken::new(),
        events,
        from_steer: false,
    };
    let first = match session
        .begin_or_enqueue(prompt, crate::session::QueuePlacement::Back, 32)
        .unwrap()
    {
        crate::session::StartOutcome::Started(prompt) => *prompt,
        other => panic!("prompt must start: {other:?}"),
    };
    let mut broadcasts = state.webui.subscribe_broadcast();
    state.shutdown.cancel();
    crate::daemon::run_queue(state.clone(), session.clone(), first).await;
    let mut upserts = Vec::new();
    drain_upserts(&mut broadcasts, &session.id, &mut upserts);
    let last = upserts.last().expect("shutdown upsert");
    assert!(
        !last.running,
        "shutdown finish must publish idle: {upserts:?}"
    );
    assert!(!session.is_busy());
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compaction_upsert_reports_settled_state() {
    use crate::turn_loop::test_support::{spawn, stop_stream, text_stream};
    let dir = temp_webui_dir("upsert-compaction");
    let server = spawn(vec![stop_stream(&text_stream("summarized context"))]).await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{}/v1", server.port);
        config.context_window = 200_000;
        config.compression_threshold = 0.10;
        config.compression_keep_last_messages = 1;
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let store = state.sessions.store();
    session
        .push_message(store, "user", "please summarize")
        .await
        .unwrap();
    session
        .push_message(store, "assistant", &"x".repeat(100_000))
        .await
        .unwrap();
    session
        .push_message(store, "assistant", "tail")
        .await
        .unwrap();
    let mut broadcasts = state.webui.subscribe_broadcast();
    // Call start_compaction directly without spawning the compaction bridge.
    // On the old code nothing published an upsert after compaction finished, so
    // this test deterministically fails there instead of passing through the
    // bridge's post-close publish.
    let (events, _rx) = crate::turn::turn_events();
    crate::compression::start_compaction(state.clone(), session.clone(), events)
        .await
        .unwrap();
    let upserts = wait_settled_upserts(&session, &mut broadcasts).await;
    assert_eq!(
        upserts.iter().map(|meta| meta.running).collect::<Vec<_>>(),
        vec![false],
        "compaction must publish exactly one running=false upsert after finish_compaction: {upserts:?}"
    );
    assert!(!session.is_busy());
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

async fn wait_bridge_exit(events: &crate::turn::TurnEvents) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while events.receiver_count() > 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "turn bridge did not exit after the terminal event"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turn_bridge_terminal_events_while_busy_do_not_publish_stale_upserts() {
    let dir = temp_webui_dir("upsert-bridge-busy");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    for terminal_kind in 0..3 {
        let session = state
            .sessions
            .create_with_preset_channel("m", "sys".to_string(), None, "webui")
            .await
            .unwrap();
        // Keep the session busy, mirroring the window between finalize emitting
        // the terminal event and run_queue calling finish_turn().
        let (active_events, _active_rx) = crate::turn::turn_events();
        let active = crate::session::QueuedPrompt {
            admission_id: uuid::Uuid::new_v4().to_string(),
            turn_id: uuid::Uuid::new_v4().to_string(),
            input: crate::turn::TurnInput::text("still busy"),
            kind: crate::session::PromptKind::User,
            created_at: crate::store::now(),
            cancel: CancellationToken::new(),
            events: active_events,
            from_steer: false,
        };
        assert!(matches!(
            session
                .begin_or_enqueue(active, crate::session::QueuePlacement::Back, 8)
                .unwrap(),
            crate::session::StartOutcome::Started(_)
        ));
        assert!(session.is_busy());

        let (events, rx) = crate::turn::turn_events();
        let mut broadcasts = state.webui.subscribe_broadcast();
        crate::webui::spawn_turn_bridge(
            state.clone(),
            session.clone(),
            "hello".to_string(),
            Vec::new(),
            false,
            rx,
        );
        events
            .send(crate::turn::TurnEvent::Started {
                turn_id: "t1".to_string(),
                admission_id: Some("a1".to_string()),
            })
            .unwrap();
        let terminal = match terminal_kind {
            0 => crate::turn::TurnEvent::Completed {
                turn_id: "t1".to_string(),
                message_id: "m1".to_string(),
                exit_reason: "completed".to_string(),
                usage: Default::default(),
                estimated_cost_usd: 0.0,
            },
            1 => crate::turn::TurnEvent::Interrupted {
                turn_id: "t1".to_string(),
                reason: "user_stop".to_string(),
            },
            _ => crate::turn::TurnEvent::Failed {
                turn_id: "t1".to_string(),
                error: "panic cleanup".to_string(),
                exit_reason: "failed".to_string(),
            },
        };
        events.send(terminal).unwrap();
        // Waiting for the bridge receiver to drop guarantees the bridge finished
        // its terminal handler, including any buggy late upsert, without a
        // fixed settle sleep.
        wait_bridge_exit(&events).await;
        let mut upserts = Vec::new();
        drain_upserts(&mut broadcasts, &session.id, &mut upserts);
        assert_eq!(
            upserts.iter().map(|meta| meta.running).collect::<Vec<_>>(),
            vec![true],
            "terminal kind {terminal_kind} must not republish a stale running:true upsert: {upserts:?}"
        );
        assert!(session.is_busy());

        assert!(session.finish_turn().is_none());
        crate::webui::publish_upsert(&state, &session).await;
        let mut settled = Vec::new();
        drain_upserts(&mut broadcasts, &session.id, &mut settled);
        assert_eq!(
            settled.iter().map(|meta| meta.running).collect::<Vec<_>>(),
            vec![false],
            "the settled publish must report running=false: {settled:?}"
        );
    }
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_turn_upsert_reports_not_running() {
    use crate::turn_loop::test_support::{spawn, unauthorized};
    let dir = temp_webui_dir("upsert-failed");
    let server = spawn(vec![unauthorized()]).await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{}/v1", server.port);
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let mut broadcasts = state.webui.subscribe_broadcast();
    let (events, _rx) = crate::turn::turn_events();
    let outcome = crate::daemon::submit_turn(
        state.clone(),
        session.clone(),
        crate::turn::TurnInput::text("hello"),
        CancellationToken::new(),
        events,
        crate::session::PromptKind::User,
        crate::session::QueuePlacement::Back,
        None,
    )
    .await
    .unwrap();
    assert!(outcome.started);
    let upserts = wait_settled_upserts(&session, &mut broadcasts).await;
    assert_eq!(
        upserts.iter().map(|meta| meta.running).collect::<Vec<_>>(),
        vec![false],
        "failed turn must publish running=false after settle: {upserts:?}"
    );
    assert!(
        session
            .messages_snapshot()
            .iter()
            .any(|message| message.finish_reason.as_deref() == Some("failed_turn")),
        "the fake 401 should fail the turn"
    );
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_stop_upsert_reports_not_running() {
    let dir = temp_webui_dir("upsert-stop");
    let port = fake_slow_webui_reply_stream().await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{port}/v1");
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let mut broadcasts = state.webui.subscribe_broadcast();
    let (events, mut rx) = crate::turn::turn_events();
    let outcome = crate::daemon::submit_turn(
        state.clone(),
        session.clone(),
        crate::turn::TurnInput::text("hello"),
        CancellationToken::new(),
        events,
        crate::session::PromptKind::User,
        crate::session::QueuePlacement::Back,
        None,
    )
    .await
    .unwrap();
    assert!(outcome.started);
    let saw_text = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Ok(event) = rx.recv().await {
            if matches!(event, crate::turn::TurnEvent::Text { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(saw_text, "slow stream never produced first text");
    assert!(matches!(
        session.interrupt(None),
        crate::session::InterruptOutcome::Interrupted { .. }
    ));
    let upserts = wait_settled_upserts(&session, &mut broadcasts).await;
    assert_eq!(
        upserts.iter().map(|meta| meta.running).collect::<Vec<_>>(),
        vec![false],
        "stopped turn must publish running=false after settle: {upserts:?}"
    );
    assert!(!session.is_busy());
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn panic_cleanup_does_not_publish_stale_upsert_and_settles_idle() {
    let dir = temp_webui_dir("upsert-panic");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let (active_events, _active_rx) = crate::turn::turn_events();
    let active = crate::session::QueuedPrompt {
        admission_id: uuid::Uuid::new_v4().to_string(),
        turn_id: "panic-turn".to_string(),
        input: crate::turn::TurnInput::text("will panic"),
        kind: crate::session::PromptKind::User,
        created_at: crate::store::now(),
        cancel: CancellationToken::new(),
        events: active_events,
        from_steer: false,
    };
    assert!(matches!(
        session
            .begin_or_enqueue(active, crate::session::QueuePlacement::Back, 8)
            .unwrap(),
        crate::session::StartOutcome::Started(_)
    ));
    let (events, rx) = crate::turn::turn_events();
    let mut broadcasts = state.webui.subscribe_broadcast();
    crate::webui::spawn_turn_bridge(
        state.clone(),
        session.clone(),
        "hello".to_string(),
        Vec::new(),
        false,
        rx,
    );
    crate::daemon::finish_turn_panic(&state, &session, "panic-turn", None, &events).await;
    wait_bridge_exit(&events).await;
    let mut upserts = Vec::new();
    drain_upserts(&mut broadcasts, &session.id, &mut upserts);
    assert!(
        upserts.is_empty(),
        "panic Failed event while still busy must not publish a stale upsert: {upserts:?}"
    );
    assert!(session.is_busy());
    assert!(session.finish_turn().is_none());
    crate::webui::publish_upsert(&state, &session).await;
    let mut settled = Vec::new();
    drain_upserts(&mut broadcasts, &session.id, &mut settled);
    assert_eq!(
        settled.iter().map(|meta| meta.running).collect::<Vec<_>>(),
        vec![false],
        "panic cleanup must settle to running=false: {settled:?}"
    );
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

async fn spawn_delayed_text_replies(delays_ms: &[u64]) -> u16 {
    use crate::turn_loop::test_support::{read_request, text_stream};
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let delays = delays_ms.to_vec();
    tokio::spawn(async move {
        for (index, delay) in delays.into_iter().enumerate() {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let _ = read_request(&mut socket).await;
            if delay > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            }
            let body = text_stream(&format!("reply-{index}"));
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            if socket.write_all(response.as_bytes()).await.is_err() {
                continue;
            }
            let _ = socket.flush().await;
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let _ = socket.shutdown().await;
        }
    });
    port
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notice_turn_upsert_stays_running_until_notice_finishes() {
    let dir = temp_webui_dir("upsert-notice");
    let port = spawn_delayed_text_replies(&[0, 300]).await;
    let (state, _trigger_rx) = test_webui_state_with(&dir, |config| {
        config.api_base = format!("http://127.0.0.1:{port}/v1");
        config.review.enabled = false;
    })
    .await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    session.push_notice(crate::session::SessionNotice {
        session_id: session.id.clone(),
        origin: None,
        text: "background job finished".to_string(),
        delivery_id: None,
    });
    let mut broadcasts = state.webui.subscribe_broadcast();
    let (events, _rx) = crate::turn::turn_events();
    let outcome = crate::daemon::submit_turn(
        state.clone(),
        session.clone(),
        crate::turn::TurnInput::text("user turn"),
        CancellationToken::new(),
        events,
        crate::session::PromptKind::User,
        crate::session::QueuePlacement::Back,
        None,
    )
    .await
    .unwrap();
    assert!(outcome.started);
    let upserts = wait_settled_upserts(&session, &mut broadcasts).await;
    assert_eq!(
        upserts.iter().map(|meta| meta.running).collect::<Vec<_>>(),
        vec![true, false],
        "draining the user turn must publish true while the pending notice turn runs, then false when it settles: {upserts:?}"
    );
    assert!(!session.is_busy());
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn publish_upsert_after_delete_does_not_resurrect_conversation() {
    let dir = temp_webui_dir("upsert-deleted");
    let (state, _trigger_rx) = test_webui_state(&dir).await;
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let mut broadcasts = state.webui.subscribe_broadcast();
    state.delete_session(&session.id).await.unwrap();
    let mut removed = Vec::new();
    let mut upserts = Vec::new();
    while let Ok(item) = broadcasts.try_recv() {
        match item {
            crate::webui::hub::HubBroadcast::Removed { id } => removed.push(id),
            crate::webui::hub::HubBroadcast::Upsert { conversation }
                if conversation.id == session.id =>
            {
                upserts.push(conversation);
            }
            _ => {}
        }
    }
    assert_eq!(removed, vec![session.id.clone()]);
    assert!(
        upserts.is_empty(),
        "delete must not emit an upsert: {upserts:?}"
    );

    // Stale turn/title completion still holding this session Arc.
    crate::webui::publish_upsert(&state, &session).await;
    drain_upserts(&mut broadcasts, &session.id, &mut upserts);
    assert!(
        upserts.is_empty(),
        "late publish_upsert after delete must be skipped: {upserts:?}"
    );
    assert!(session.is_deleted());
    assert!(
        !session.is_busy(),
        "a deleted session must not count as busy"
    );
    let meta = view::conversation_meta(&state, &session).await.unwrap();
    assert!(
        !meta.running,
        "deleted fallback meta must be idle: {meta:?}"
    );

    // Missing DB row with a still-busy in-memory session (row removal without
    // the Deleted marker): publication must also be skipped.
    let orphan = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "webui")
        .await
        .unwrap();
    let (events, _rx) = crate::turn::turn_events();
    let active = crate::session::QueuedPrompt {
        admission_id: uuid::Uuid::new_v4().to_string(),
        turn_id: uuid::Uuid::new_v4().to_string(),
        input: crate::turn::TurnInput::text("busy"),
        kind: crate::session::PromptKind::User,
        created_at: crate::store::now(),
        cancel: CancellationToken::new(),
        events,
        from_steer: false,
    };
    assert!(matches!(
        orphan
            .begin_or_enqueue(active, crate::session::QueuePlacement::Back, 8)
            .unwrap(),
        crate::session::StartOutcome::Started(_)
    ));
    assert!(orphan.is_busy());
    state
        .sessions
        .store()
        .delete_session(&orphan.id)
        .await
        .unwrap();
    crate::webui::publish_upsert(&state, &orphan).await;
    let mut orphan_upserts = Vec::new();
    drain_upserts(&mut broadcasts, &orphan.id, &mut orphan_upserts);
    assert!(
        orphan_upserts.is_empty(),
        "publish_upsert must skip a session whose DB row is gone: {orphan_upserts:?}"
    );
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}
