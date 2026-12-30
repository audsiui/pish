use super::*;
use std::path::Path;

use teloxide::types::{ChatId, Document, FileMeta, Message, MessageId};

use crate::config::TelegramConfig;
use crate::paths::PishPaths;
use crate::telegram::album::ReplyInput;
use crate::telegram::chunk::utf16_len;
use crate::turn::TurnEvent;

fn step_event(iteration: u32) -> TurnEvent {
    TurnEvent::Step {
        turn_id: "t".into(),
        iteration,
        max_iterations: 8,
    }
}

fn text_event(text: &str) -> TurnEvent {
    TurnEvent::Text {
        turn_id: "t".into(),
        text: text.into(),
    }
}

fn tool_event() -> TurnEvent {
    TurnEvent::ToolStarted {
        turn_id: "t".into(),
        call_id: "c".into(),
        name: "shell".into(),
        arguments: "{}".into(),
        index: 0,
        total: 1,
    }
}

fn completed_event() -> TurnEvent {
    TurnEvent::Completed {
        turn_id: "t".into(),
        message_id: "m".into(),
        exit_reason: "completed".into(),
        usage: crate::usage::TokenUsage::default(),
        estimated_cost_usd: 0.0,
    }
}

fn msg(json: &str) -> Message {
    serde_json::from_str(json).unwrap()
}

#[test]
fn update_gate_covers_latest_busy_force_and_idle() {
    let info = |available: bool| crate::update::UpdateInfo {
        available,
        current_version: "0.0.5".to_string(),
        latest_version: Some("0.0.6".to_string()),
        ..Default::default()
    };
    let busy = ["s1".to_string()];
    assert!(matches!(
        update_gate(&info(false), &[], false),
        UpdateGate::Latest
    ));
    assert!(matches!(
        update_gate(&info(false), &busy, false),
        UpdateGate::Latest
    ));
    assert!(matches!(
        update_gate(&info(true), &busy, false),
        UpdateGate::Busy
    ));
    assert!(matches!(
        update_gate(&info(true), &busy, true),
        UpdateGate::Proceed
    ));
    assert!(matches!(
        update_gate(&info(true), &[], false),
        UpdateGate::Proceed
    ));
}

#[test]
fn reply_input_prefers_partial_quote() {
    let quoted = msg(r#"{
          "message_id": 10,
          "date": 0,
          "chat": {"id": 1, "type": "private"},
          "text": "这个为什么失败",
          "quote": {"text": "原始", "position": 0},
          "reply_to_message": {
            "message_id": 9,
            "date": 0,
            "chat": {"id": 1, "type": "private"},
            "text": "原始问题"
          }
        }"#);
    let reply = ReplyInput::from_message(&quoted).expect("reply");
    assert_eq!(reply.partial.as_deref(), Some("原始"));
    assert_eq!(reply.full.as_deref(), Some("原始问题"));
    assert_eq!(reply.id, MessageId(9));
}

#[test]
fn reply_input_falls_back_to_full_text() {
    let quoted = msg(r#"{
          "message_id": 10,
          "date": 0,
          "chat": {"id": 1, "type": "private"},
          "text": "这个为什么失败",
          "reply_to_message": {
            "message_id": 9,
            "date": 0,
            "chat": {"id": 1, "type": "private"},
            "text": "原始问题"
          }
        }"#);
    let reply = ReplyInput::from_message(&quoted).expect("reply");
    assert_eq!(reply.partial, None);
    assert_eq!(reply.full.as_deref(), Some("原始问题"));
}

#[test]
fn reply_input_without_reply_is_none() {
    let plain = msg(r#"{
          "message_id": 10,
          "date": 0,
          "chat": {"id": 1, "type": "private"},
          "text": "没有引用"
        }"#);
    assert!(ReplyInput::from_message(&plain).is_none());
}

#[test]
fn reply_to_media_has_no_body() {
    let quoted = msg(r#"{
          "message_id": 10,
          "date": 0,
          "chat": {"id": 1, "type": "private"},
          "text": "这张图哪里有问题",
          "reply_to_message": {
            "message_id": 9,
            "date": 0,
            "chat": {"id": 1, "type": "private"},
            "photo": [
              {"file_id": "f", "file_unique_id": "u", "width": 1, "height": 1}
            ]
          }
        }"#);
    let reply = ReplyInput::from_message(&quoted).expect("reply");
    assert_eq!(reply.full, None);
    assert_eq!(reply.partial, None);
}

#[test]
fn quote_prefix_labels_and_truncates() {
    assert_eq!(
        quote_block("  原始问题  ", false),
        "[引用消息（仅作上下文，不是本次指令）: 「原始问题」]\n\n"
    );
    assert_eq!(
        quote_block("选中", true),
        "[引用消息（仅作上下文，不是本次指令；选中片段）: 「选中」]\n\n"
    );
    assert!(
        super::ingest::QUOTE_UNAVAILABLE.contains("仅作上下文，不是本次指令"),
        "{}",
        super::ingest::QUOTE_UNAVAILABLE
    );

    let long = "字".repeat(2200);
    let truncated = truncate_chars(&long, QUOTE_MAX_CHARS);
    assert_eq!(truncated.chars().count(), QUOTE_MAX_CHARS + 1);
    assert!(truncated.ends_with('…'));
    assert_eq!(truncate_chars("短", QUOTE_MAX_CHARS), "短");
}

#[test]
fn terminal_reaction_maps_each_terminal_event() {
    assert_eq!(
        terminal_reaction(&completed_event()),
        Some(Some(REACTION_DONE))
    );
    assert_eq!(
        terminal_reaction(&TurnEvent::Failed {
            turn_id: "t".into(),
            error: "boom".into(),
            exit_reason: "failed".into(),
        }),
        Some(Some(REACTION_FAILED))
    );
    // A stop is the user's own decision, not a failure: clear the reaction.
    assert_eq!(
        terminal_reaction(&TurnEvent::Interrupted {
            turn_id: "t".into(),
            reason: "user".into(),
        }),
        Some(None)
    );
    // Nothing in between touches the acknowledgement.
    assert_eq!(terminal_reaction(&step_event(1)), None);
    assert_eq!(terminal_reaction(&text_event("继续")), None);
    assert_eq!(
        terminal_reaction(&TurnEvent::Started {
            turn_id: "t".into(),
            admission_id: None,
        }),
        None
    );
}

/// Drives the exact segmentation the event loop uses and collects the text
/// it would hand to `deliver_text`.
fn reply_messages(events: &[TurnEvent]) -> Vec<String> {
    let mut segments = ReplySegments::default();
    events
        .iter()
        .filter_map(|event| segments.apply(event))
        .collect()
}

#[test]
fn each_iteration_becomes_its_own_message() {
    let messages = reply_messages(&[
        step_event(1),
        text_event("A"),
        step_event(2),
        text_event("B"),
        completed_event(),
    ]);
    assert_eq!(messages, ["A", "B"]);
}

#[test]
fn tool_call_flushes_pending_prose() {
    let messages = reply_messages(&[
        step_event(1),
        text_event("先查一下"),
        tool_event(),
        text_event("结果如下"),
        completed_event(),
    ]);
    assert_eq!(messages, ["先查一下", "结果如下"]);
}

#[test]
fn completed_after_flush_sends_no_placeholder() {
    let messages = reply_messages(&[
        step_event(1),
        text_event("A"),
        tool_event(),
        completed_event(),
    ]);
    assert_eq!(messages, ["A"]);
}

#[test]
fn empty_turn_keeps_completion_placeholder() {
    assert_eq!(reply_messages(&[step_event(1), completed_event()]), [""]);
}

#[test]
fn every_boundary_flushes_the_prose_before_it() {
    // Dedup is by content, not by iteration number, so any Step or
    // ToolStarted is a boundary. A duplicate Step therefore splits: the
    // text between the two boundaries is two distinct segments.
    let messages = reply_messages(&[
        step_event(1),
        text_event("A"),
        step_event(1),
        text_event("B"),
        completed_event(),
    ]);
    assert_eq!(messages, ["A", "B"]);
}

#[test]
fn identical_segment_is_never_sent_twice() {
    // Same prose before and after a boundary: the second delivery is
    // suppressed by content dedup instead of duplicating the message.
    let messages = reply_messages(&[
        step_event(1),
        text_event("same text"),
        step_event(2),
        text_event("same   text"),
        completed_event(),
    ]);
    assert_eq!(messages, ["same text"]);
}

#[test]
fn prose_survives_reordered_step_events() {
    // A Step arriving before its own Text must not lose or merge it.
    let messages = reply_messages(&[
        step_event(2),
        text_event("second"),
        step_event(1),
        text_event(" first"),
        completed_event(),
    ]);
    assert_eq!(messages, ["second", "first"]);
}

#[test]
fn file_size_limit_rejects_oversized() {
    assert!(ensure_file_size(20, 20, "test").is_ok());
    let err = ensure_file_size(21, 20, "test").unwrap_err();
    assert!(err.to_string().contains("文件过大"));
}

#[test]
fn rich_delivery_is_gated_for_cjk_and_details_math() {
    let table = "| 名称 | 数值 |\n| --- | --- |\n| 甲 | 1 |";
    let defaults = TelegramConfig::default();
    assert!(rich::has_cjk(table));
    assert!(rich_ok(
        &TelegramConfig::default(),
        "| a | b |\n| --- | --- |\n| 1 | 2 |"
    ));
    assert!(
        !rich_ok(&defaults, table),
        "CJK rich rendering is off by default"
    );
    let cjk_allowed = TelegramConfig {
        allow_cjk_rich_messages: true,
        ..TelegramConfig::default()
    };
    assert!(rich_ok(&cjk_allowed, table));
    let disabled = TelegramConfig {
        rich_messages: false,
        ..TelegramConfig::default()
    };
    assert!(!rich_ok(&disabled, "| a | b |\n| --- | --- |\n| 1 | 2 |"));
    assert!(!rich_ok(
        &TelegramConfig::default(),
        "<details><summary>s</summary>$$x$$</details>"
    ));
}

#[test]
fn prepare_rich_parts_keeps_normalized_parts_under_the_cap() {
    // Each soft break gains two spaces, so a raw part at the cap grows past it.
    let text = "abcdefghij\n".repeat(4000);
    let parts = prepare_rich_parts(&text);
    assert!(parts.len() > 1, "{parts:?}");
    for part in &parts {
        let normalized = part.normalized.chars().count();
        assert!(
            normalized <= rich::RICH_MAX_CHARS,
            "normalized part over the cap: {normalized}"
        );
        // The raw part is what a MarkdownV2 fallback sends.
        assert!(part.raw.contains("abcdefghij"), "{}", part.raw);
    }
}

#[test]
fn render_markdown_chunks_stays_under_the_ceiling_in_one_render() {
    // The counters are process-global; hold the perf guard so a concurrent
    // test cannot reset them mid-measurement.
    let _perf = crate::perf::guard();
    crate::perf::reset();
    // Every `.` escapes to `\.`, so the rendered text is much longer than
    // the raw markdown.
    let text = format!("**{}**", "a. ".repeat(3000));
    let (chunks, oversized) = render_markdown_chunks(&text);
    assert!(
        !oversized,
        "a scalable reply must not need the document fallback"
    );
    assert!(chunks.len() > 1);
    for chunk in &chunks {
        assert!(
            utf16_len(chunk) <= MAX_MESSAGE_UTF16,
            "formatted chunk over the ceiling: {}",
            utf16_len(chunk)
        );
    }
    assert_eq!(
        crate::perf::snapshot().markdown_renders,
        1,
        "the whole reply is rendered exactly once"
    );
}

#[test]
fn truncate_counts_utf16_units() {
    let text = "😀".repeat(3000);
    assert_eq!(utf16_len(&text), 6000);
    let truncated = truncate(&text, MAX_MESSAGE_UTF16);
    assert!(utf16_len(&truncated) <= MAX_MESSAGE_UTF16);
    assert!(truncated.ends_with("[truncated]"));
    assert!(truncated.starts_with('😀'));
}

#[test]
fn stop_reports_no_running_turn() {
    assert_eq!(
        super::interrupt_message(&crate::session::InterruptOutcome::NotRunning, 0, 0),
        "没有正在运行的回合"
    );
    assert!(
        super::interrupt_message(
            &crate::session::InterruptOutcome::Interrupted {
                turn_id: "turn-1".to_string()
            },
            2,
            0
        )
        .contains("已停止 2 个后台进程")
    );
    assert_eq!(
        super::interrupt_message(
            &crate::session::InterruptOutcome::ReviewCancelled {
                review_id: "review-1".to_string()
            },
            0,
            0
        ),
        "已取消后台自审 review-1"
    );
}

#[test]
fn command_menu_is_valid() {
    let mut seen = std::collections::HashSet::new();
    for (name, description) in COMMANDS {
        assert!(!name.is_empty() && name.len() <= 32, "{name}");
        assert!(
            name.chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_'),
            "{name}"
        );
        assert!(seen.insert(*name), "duplicate command: {name}");
        assert!(
            (3..=256).contains(&description.chars().count()),
            "{name}: {description}"
        );
    }
    assert!(COMMANDS.len() >= 10);
}

#[test]
fn help_lists_refresh_and_steer() {
    assert!(HELP.contains("/refresh"));
    assert!(COMMANDS.iter().any(|(n, _)| *n == "refresh"));
    assert!(HELP.contains("/steer"));
    assert!(COMMANDS.iter().any(|(n, _)| *n == "steer"));
    assert!(HELP.contains("/retry"));
    assert!(COMMANDS.iter().any(|(n, _)| *n == "retry"));
}

#[tokio::test]
async fn duplicate_telegram_message_creates_one_admission() {
    let dir = std::env::temp_dir().join(format!("pish-tg-admit-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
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
    let store = crate::store::Store::open(&paths).await.unwrap();
    store
        .create_session("s1", "t", "m", "system")
        .await
        .unwrap();
    let submission_id = telegram_submission_id(ChatId(42), MessageId(7));
    let mut ids = Vec::new();
    for admission_id in ["a1", "a2"] {
        let (row, created) = store
            .enqueue_admission(crate::store::SubmitAdmission {
                kind: "user",
                delivery: "queue",
                id: admission_id,
                session_id: "s1",
                submission_id: &submission_id,
                text: "hi",
                origin: Some("telegram:42"),
                images_json: "[]",
                files_json: None,
            })
            .await
            .unwrap();
        ids.push((row.id, created));
    }
    assert!(ids[0].1, "first delivery must enqueue");
    assert!(!ids[1].1, "redelivery must reuse the admission");
    assert_eq!(ids[0].0, ids[1].0);

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn submission_ids_are_unique_per_message() {
    assert_eq!(
        telegram_submission_id(ChatId(42), MessageId(7)),
        "telegram:42:7"
    );
    assert_ne!(
        telegram_submission_id(ChatId(42), MessageId(7)),
        telegram_submission_id(ChatId(42), MessageId(8))
    );
}

#[test]
fn media_kind_routes_by_extension() {
    assert_eq!(media_kind(Path::new("a.jpg")), TelegramMediaKind::Photo);
    assert_eq!(media_kind(Path::new("a.gif")), TelegramMediaKind::Animation);
    assert_eq!(media_kind(Path::new("a.ogg")), TelegramMediaKind::Voice);
    assert_eq!(media_kind(Path::new("a.mp3")), TelegramMediaKind::Audio);
    assert_eq!(media_kind(Path::new("a.mp4")), TelegramMediaKind::Video);
    assert_eq!(media_kind(Path::new("a.pdf")), TelegramMediaKind::Document);
}

#[test]
fn paused_recovery_guidance_names_both_actions() {
    let hint = super::commands_ops::PAUSED_RECOVERY_GUIDANCE;
    assert!(hint.contains("/retry"), "{hint}");
    assert!(hint.contains("/discard"), "{hint}");
    assert!(hint.contains("中断"), "{hint}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_command_recovers_paused_session_without_duplicate_execution() {
    use crate::turn_loop::test_support::{harness, spawn, stop_stream, text_stream};
    let server = spawn(vec![stop_stream(&text_stream("fresh reply"))]).await;
    let harness = harness(server.port, |config| {
        config.review.enabled = false;
    })
    .await;
    let state = harness.state.clone();
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "telegram")
        .await
        .unwrap();
    let id = session.id.clone();
    state.sessions.set_route("telegram:42", &id).await.unwrap();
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
            origin: Some("telegram:42"),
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
    drop(session);
    assert!(state.sessions.forget(&id));
    let session = state.sessions.resume(&id).await.unwrap();
    assert!(session.is_queue_paused());

    let bot = teloxide::Bot::new("test-token")
        .set_api_url(reqwest::Url::parse("http://127.0.0.1:1/").unwrap());
    super::commands_ops::cmd_retry(
        state.clone(),
        &bot,
        ChatId(42),
        "telegram:42",
        MessageId(77),
    )
    .await
    .unwrap();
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
            panic!("Telegram retry turn did not finish: {rows:?}");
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

    // Telegram redelivering the same /retry update must not rewind again.
    let before: Vec<String> = rows.iter().map(|row| row.id.clone()).collect();
    super::commands_ops::cmd_retry(
        state.clone(),
        &bot,
        ChatId(42),
        "telegram:42",
        MessageId(77),
    )
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let after: Vec<String> = store
        .load_messages(&id)
        .await
        .unwrap()
        .iter()
        .map(|row| row.id.clone())
        .collect();
    assert_eq!(
        after, before,
        "a redelivered /retry must reuse the existing admission"
    );

    drop(state);
    let _ = std::fs::remove_dir_all(harness.dir);
}

#[test]
fn outbound_targets_must_match_whitelist() {
    let config = TelegramConfig {
        bot_token: "token".to_string(),
        allowed_user_id: Some(42),
        ..TelegramConfig::default()
    };
    assert!(ensure_allowed_chat(&config, 42).is_ok());
    assert!(ensure_allowed_chat(&config, 43).is_err());
    assert!(ensure_allowed_chat(&config, -100).is_err());
}

#[test]
fn image_document_detection_uses_mime_and_extension() {
    let png = Document {
        file: FileMeta {
            id: "id".into(),
            unique_id: "unique".into(),
            size: 0,
        },
        thumbnail: None,
        file_name: Some("shot.png".to_string()),
        mime_type: None,
    };
    assert_eq!(image_document_mime(&png), Some("image/png"));

    let text = Document {
        file: FileMeta {
            id: "id".into(),
            unique_id: "unique".into(),
            size: 0,
        },
        thumbnail: None,
        file_name: Some("notes.txt".to_string()),
        mime_type: None,
    };
    assert_eq!(image_document_mime(&text), None);
}

#[tokio::test]
async fn paused_no_user_message_retry_error_names_discard() {
    use crate::turn_loop::test_support::harness;
    let harness = harness(1, |config| {
        config.review.enabled = false;
    })
    .await;
    let state = harness.state.clone();
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "telegram")
        .await
        .unwrap();
    let id = session.id.clone();
    let store = state.sessions.store().clone();
    let crash_id = uuid::Uuid::new_v4().to_string();
    store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: &crash_id,
            session_id: &id,
            submission_id: "crashed-empty",
            text: "background only",
            origin: Some("telegram:42"),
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
    let err = session.recovery_retry_target(None).unwrap_err();
    assert!(err.contains("/discard"), "{err}");
    assert!(err.contains("丢弃未知回合"), "{err}");
    drop(state);
    let _ = std::fs::remove_dir_all(harness.dir);
}

#[tokio::test]
async fn paused_notice_admission_retry_validation_names_discard() {
    use crate::turn_loop::test_support::harness;
    let harness = harness(1, |config| {
        config.review.enabled = false;
    })
    .await;
    let state = harness.state.clone();
    let session = state
        .sessions
        .create_with_preset_channel("m", "sys".to_string(), None, "telegram")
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
            submission_id: "crashed-notice-telegram",
            text: "background notice",
            origin: Some("telegram:42"),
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
    let target = session.recovery_retry_target(None).unwrap();
    let err = session
        .validate_recovery_retry(&store, &target)
        .await
        .unwrap_err();
    assert!(err.contains("后台通知"), "{err}");
    assert!(err.contains("/discard"), "{err}");
    assert!(err.contains("丢弃未知回合"), "{err}");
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
    let _ = std::fs::remove_dir_all(harness.dir);
}

#[tokio::test]
async fn switch_session_recovery_hint_requires_queue_paused() {
    use crate::turn_loop::test_support::harness;
    let harness = harness(1, |config| {
        config.review.enabled = false;
    })
    .await;
    let state = harness.state.clone();
    let store = state.sessions.store().clone();
    let make_crashed = |state: &std::sync::Arc<crate::daemon::AppState>| {
        let state = state.clone();
        async move {
            let session = state
                .sessions
                .create_with_preset_channel("m", "sys".to_string(), None, "telegram")
                .await
                .unwrap();
            let id = session.id.clone();
            let store = state.sessions.store().clone();
            session.push_message(&store, "user", "hello").await.unwrap();
            let crash_id = uuid::Uuid::new_v4().to_string();
            store
                .enqueue_admission(crate::store::SubmitAdmission {
                    id: &crash_id,
                    session_id: &id,
                    submission_id: "crashed-switch",
                    text: "hello",
                    origin: Some("telegram:42"),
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
            state.sessions.resume(&id).await.unwrap()
        }
    };

    let paused = make_crashed(&state).await;
    assert!(paused.is_queue_paused());
    let text = crate::telegram::interaction::switch_session(
        &state,
        &format!("telegram:{}", paused.id),
        paused.clone(),
    )
    .await
    .unwrap();
    assert!(text.contains("提示"), "{text}");
    assert!(text.contains("/retry"), "{text}");
    assert!(text.contains("/queue clear"), "{text}");
    assert!(text.contains("/discard"), "{text}");
    assert!(paused.info().interrupted_at.is_none());

    let resumed = make_crashed(&state).await;
    // Simulate a stale interrupted marker without an actual queue pause:
    // only queue_paused may trigger the session-switch recovery hint.
    resumed.resume_queue();
    assert!(!resumed.is_queue_paused());
    assert!(resumed.info().interrupted_at.is_some());
    let text = crate::telegram::interaction::switch_session(
        &state,
        &format!("telegram:{}", resumed.id),
        resumed.clone(),
    )
    .await
    .unwrap();
    assert!(!text.contains("提示"), "{text}");
    assert!(resumed.info().interrupted_at.is_some());
    drop(store);
    drop(state);
    let _ = std::fs::remove_dir_all(harness.dir);
}

#[test]
fn telegram_retry_delay_backs_off_and_caps() {
    use std::time::Duration;
    let base = super::dispatch::RETRY_BASE_DELAY;
    assert_eq!(base, Duration::from_secs(1));
    assert_eq!(
        super::dispatch::retry_delay(0, base),
        Duration::from_secs(1)
    );
    assert_eq!(
        super::dispatch::retry_delay(1, base),
        Duration::from_secs(2)
    );
    assert_eq!(
        super::dispatch::retry_delay(2, base),
        Duration::from_secs(4)
    );
    assert_eq!(
        super::dispatch::retry_delay(3, base),
        Duration::from_secs(8)
    );
    assert_eq!(
        super::dispatch::retry_delay(5, base),
        Duration::from_secs(32)
    );
    assert_eq!(
        super::dispatch::retry_delay(6, base),
        super::dispatch::RETRY_MAX_DELAY
    );
    assert_eq!(
        super::dispatch::retry_delay(u32::MAX, base),
        Duration::from_secs(60),
        "backoff must stay capped"
    );
    let fast = Duration::from_millis(1);
    assert_eq!(super::dispatch::retry_delay(0, fast), fast);
    assert_eq!(super::dispatch::retry_delay(1, fast), fast * 2);
    assert_eq!(super::dispatch::retry_delay(2, fast), fast * 4);
}

#[tokio::test]
async fn telegram_supervisor_retries_after_failure_and_marks_running() {
    use crate::turn_loop::test_support::harness;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    let harness = harness(1, |config| {
        config.review.enabled = false;
    })
    .await;
    let state = harness.state.clone();
    state.set_telegram_health("starting", None);
    let attempts = Arc::new(AtomicU32::new(0));
    let seen_health = Arc::new(Mutex::new(Vec::<String>::new()));
    let supervisor_state = state.clone();
    let closure_attempts = attempts.clone();
    let closure_health = seen_health.clone();
    let task = tokio::spawn(async move {
        let closure_state = supervisor_state.clone();
        super::dispatch::supervise_attempts(
            supervisor_state.as_ref(),
            Duration::from_millis(5),
            move || {
                let state = closure_state.clone();
                let attempts = closure_attempts.clone();
                let seen_health = closure_health.clone();
                async move {
                    let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                    seen_health
                        .lock()
                        .expect("health log lock")
                        .push(state.telegram_health().state);
                    if attempt < 2 {
                        return Err(super::dispatch::AttemptFailure::before_connect(format!(
                            "startup failed {attempt}"
                        )));
                    }
                    // The failed attempts must have left health at `error`
                    // before the adapter can report a live connection.
                    state.set_telegram_health("running", None);
                    std::future::pending::<()>().await;
                    Ok(())
                }
            },
        )
        .await
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if state.telegram_health().state == "running" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "supervisor never retried to a healthy adapter: {:?}",
            state.telegram_health()
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        3,
        "two failures then success"
    );
    let health = seen_health.lock().expect("health log lock").clone();
    assert_eq!(health, vec!["starting", "error", "error"]);
    assert_eq!(state.telegram_health().state, "running");
    assert!(state.telegram_health().error.is_none());

    // Shutdown must end the active attempt instead of leaving the supervisor
    // or its backoff sleep running forever.
    state.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("supervisor must stop on shutdown")
        .expect("supervisor task must not panic")
        .expect("supervisor must return Ok on shutdown");
    drop(state);
    let _ = std::fs::remove_dir_all(harness.dir);
}

#[tokio::test]
async fn telegram_run_reports_get_me_failure_without_panicking() {
    use crate::turn_loop::test_support::harness;
    use std::time::Duration;
    let harness = harness(1, |config| {
        config.review.enabled = false;
    })
    .await;
    let state = harness.state.clone();
    state.set_telegram_health("starting", None);
    let config = state.config.telegram.clone();
    let bot = teloxide::Bot::new("test-token")
        .set_api_url(reqwest::Url::parse("http://127.0.0.1:1/").unwrap());
    let run_state = state.clone();
    let task = tokio::spawn(async move {
        super::dispatch::run_with_bot(run_state, config, bot, Duration::from_millis(20)).await
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let health = state.telegram_health();
        if health.state == "error" {
            let message = health.error.unwrap_or_default();
            assert!(
                message.contains("get_me"),
                "failure should explain the initial API call: {message}"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "get_me failure was not reported: {health:?}"
        );
        assert!(!task.is_finished(), "failed adapter must keep supervising");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        !task.is_finished(),
        "the supervisor must stay alive to retry after the first failure"
    );

    state.shutdown.cancel();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("supervisor must stop on shutdown")
        .expect("get_me failure must not panic");
    assert!(
        result.is_ok(),
        "shutdown must end the supervisor cleanly: {result:?}"
    );
    drop(state);
    let _ = std::fs::remove_dir_all(harness.dir);
}
