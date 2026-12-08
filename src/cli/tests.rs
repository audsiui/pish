use super::repl::CliDriver;
use super::repl::LineSink;
use super::session_view::assistant_preview;
use super::session_view::clip_text;
use super::session_view::tool_calls_summary;
use super::setup::parse_models;
use super::stream::format_queue_items;
use super::stream::parse_history_args;
use super::*;

impl LineSink for Vec<String> {
    fn line(&mut self, text: &str) {
        self.push(text.to_string());
    }
}

#[test]
fn model_list_parses_sorts_and_dedups() {
    let models =
        parse_models(r#"{"data":[{"id":"beta"},{"id":"alpha"},{"id":"alpha"},"gamma"]}"#).unwrap();
    assert_eq!(models, ["alpha", "beta", "gamma"]);
    assert!(parse_models(r#"{"data":[]}"#).is_err());
}

#[test]
fn cli_driver_ignores_other_session_events() {
    let mut driver = CliDriver::new("s1".to_string());
    let mut out: Vec<String> = Vec::new();
    driver.on_event(
        "text.delta",
        &json!({"session_id": "s2", "turn_id": "t", "text": "leak"}),
        &mut out,
    );
    assert!(out.is_empty(), "{out:?}");
}

#[test]
fn cli_driver_headers_only_subagent_notice_turns() {
    let mut driver = CliDriver::new("s1".to_string());
    let mut out: Vec<String> = Vec::new();
    driver.on_event(
        "turn.started",
        &json!({"session_id": "s1", "turn_id": "n", "notice": true}),
        &mut out,
    );
    assert_eq!(out, vec!["[后台子代理]".to_string()]);
    assert!(
        driver.active_turn.is_none(),
        "a notice turn must not become the user's turn"
    );

    driver.on_event(
        "turn.completed",
        &json!({"session_id": "s1", "turn_id": "n", "notice": true}),
        &mut out,
    );
    assert!(driver.active_turn.is_none());
}

#[test]
fn cli_driver_stale_completed_does_not_clear_new_turn() {
    let mut driver = CliDriver::new("s1".to_string());
    driver.active_turn = Some("B".to_string());
    let mut out: Vec<String> = Vec::new();
    driver.on_event(
        "turn.completed",
        &json!({"session_id": "s1", "turn_id": "A"}),
        &mut out,
    );
    assert_eq!(driver.active_turn.as_deref(), Some("B"));
}

#[test]
fn cli_driver_queued_submission_starts_and_streams() {
    let mut driver = CliDriver::new("s1".to_string());
    let mut out: Vec<String> = Vec::new();
    driver.on_submit_response(
        &json!({
            "accepted": true,
            "queued": true,
            "started": false,
            "paused": false,
            "attached": true,
            "admission_id": "a1",
            "position": 1,
            "status": "queued"
        }),
        &mut out,
    );
    assert_eq!(out, vec!["已排队（第 1 位）".to_string()]);
    driver.on_event(
        "turn.started",
        &json!({"session_id": "s1", "turn_id": "t1", "admission_id": "a1"}),
        &mut out,
    );
    driver.on_event(
        "text.delta",
        &json!({"session_id": "s1", "turn_id": "t1", "text": "hello\nworld"}),
        &mut out,
    );
    driver.on_event(
        "turn.completed",
        &json!({"session_id": "s1", "turn_id": "t1"}),
        &mut out,
    );
    assert!(out.iter().any(|line| line == "hello"), "{out:?}");
    assert!(out.iter().any(|line| line == "world"), "{out:?}");
    assert!(driver.active_turn.is_none());
    assert!(driver.submissions.is_empty());
}

#[test]
fn cli_driver_manual_compact_tracks_turn_id_and_terminal_status() {
    let mut driver = CliDriver::new("s1".to_string());
    driver.active_compaction = Some("compact-1".to_string());
    let mut out: Vec<String> = Vec::new();
    driver.on_event(
        "compaction",
        &json!({
            "session_id": "s1",
            "turn_id": "compact-1",
            "phase": "manual",
            "status": "started",
            "before_tokens": 128000
        }),
        &mut out,
    );
    assert!(driver.active_compaction.is_some());
    assert!(
        out.iter()
            .any(|line| line.contains("正在压缩上下文") && line.contains("128,000")),
        "{out:?}"
    );
    driver.on_event(
        "compaction",
        &json!({
            "session_id": "s1",
            "turn_id": "compact-1",
            "phase": "manual",
            "status": "completed",
            "before_tokens": 128000,
            "after_tokens": 34000
        }),
        &mut out,
    );
    assert!(driver.active_compaction.is_none());
    assert!(
        out.iter()
            .any(|line| line.contains("已压缩 128,000 → 34,000 tokens")),
        "{out:?}"
    );
}

#[test]
fn cli_driver_blocked_compaction_warns_once_per_turn() {
    let mut driver = CliDriver::new("s1".to_string());
    let mut out: Vec<String> = Vec::new();
    driver.on_event(
        "turn.started",
        &json!({"session_id": "s1", "turn_id": "t1"}),
        &mut out,
    );
    for status in ["cooldown", "blocked"] {
        driver.on_event(
            "compaction",
            &json!({
                "session_id": "s1",
                "turn_id": "t1",
                "phase": "pre_api",
                "status": status
            }),
            &mut out,
        );
    }
    let warnings = |out: &[String]| {
        out.iter()
            .filter(|line| line.contains("无法继续压缩"))
            .count()
    };
    assert_eq!(warnings(&out), 1, "{out:?}");

    // The suppression is per turn, not per process.
    driver.on_event(
        "turn.completed",
        &json!({"session_id": "s1", "turn_id": "t1"}),
        &mut out,
    );
    driver.on_event(
        "turn.started",
        &json!({"session_id": "s1", "turn_id": "t2"}),
        &mut out,
    );
    driver.on_event(
        "compaction",
        &json!({
            "session_id": "s1",
            "turn_id": "t2",
            "phase": "pre_api",
            "status": "blocked"
        }),
        &mut out,
    );
    assert_eq!(warnings(&out), 2, "{out:?}");

    // A manual /compact has its own event stream and no turn.started, so it
    // must still report the real outcome after an automatic warning.
    driver.on_event(
        "compaction",
        &json!({
            "session_id": "s1",
            "turn_id": "compact-1",
            "phase": "manual",
            "status": "noop"
        }),
        &mut out,
    );
    assert!(
        out.iter().any(|line| line.contains("没有可压缩的内容")),
        "{out:?}"
    );
}

#[test]
fn cli_driver_ineffective_names_the_cooldown_only_on_the_second_verdict() {
    let mut driver = CliDriver::new("s1".to_string());
    let mut out: Vec<String> = Vec::new();
    for attempt in [1, 2] {
        driver.on_event(
            "compaction",
            &json!({
                "session_id": "s1",
                "turn_id": "t1",
                "phase": "verdict",
                "status": "ineffective",
                "attempt": attempt
            }),
            &mut out,
        );
    }
    assert_eq!(out.len(), 2, "{out:?}");
    assert!(!out[0].contains("冷却"), "{out:?}");
    assert!(out[1].contains("已进入冷却"), "{out:?}");
}

#[test]
fn cli_driver_stop_uses_active_turn_and_reports_stale() {
    let mut driver = CliDriver::new("s1".to_string());
    driver.active_turn = Some("turn-a".to_string());
    let mut out: Vec<String> = Vec::new();
    driver.on_stop_response(
        &json!({
            "interrupt": {"status": "stale", "current_turn_id": "turn-b"},
            "background_killed": 0
        }),
        &mut out,
    );
    assert!(out[0].contains("该回合已结束"), "{out:?}");
    assert_eq!(driver.active_turn.as_deref(), Some("turn-b"));

    driver.on_stop_response(
        &json!({
            "interrupt": {"status": "interrupted", "turn_id": "turn-b"},
            "background_killed": 2
        }),
        &mut out,
    );
    assert!(out.iter().any(|line| line.contains("已停止 2 个后台进程")));
    assert!(driver.active_turn.is_none());
}

#[test]
fn cli_driver_queue_list_cancel_clear_format() {
    let empty = format_queue_items(&[]);
    assert_eq!(empty, vec!["队列为空。".to_string()]);
    let items = vec![
        json!({"position": 1, "kind": "notice", "text_preview": "done"}),
        json!({"position": 2, "kind": "user", "text_preview": "hello"}),
    ];
    let lines = format_queue_items(&items);
    assert_eq!(lines[0], "队列（2）:");
    assert_eq!(lines[1], "1. [notice] done");
    assert_eq!(lines[2], "2. [user] hello");
}

#[test]
fn tool_calls_summary_handles_pish_shape() {
    let calls = r#"[{"id":"1","name":"read_file","arguments":"{}"},{"id":"2","name":"read_file","arguments":"{}"},{"id":"3","name":"terminal","arguments":"{}"}]"#;
    let summary = tool_calls_summary(Some(calls)).unwrap();
    assert!(summary.contains("3 个工具调用"), "{summary}");
    assert!(summary.contains("read_file"), "{summary}");
    assert!(summary.contains("terminal"), "{summary}");
}

#[test]
fn assistant_preview_caps_lines_and_chars() {
    let content = "first\nsecond\nthird\nfourth\nfifth";
    let preview = assistant_preview(content, None);
    assert!(preview.starts_with("first\nsecond\nthird"), "{preview:?}");
    assert!(preview.ends_with("..."), "{preview:?}");
    assert!(preview.lines().count() <= 3, "{preview:?}");
}

#[test]
fn history_args_parse_limit_and_before() {
    assert_eq!(parse_history_args("").unwrap(), (100, None));
    assert_eq!(parse_history_args("20").unwrap(), (20, None));
    assert_eq!(parse_history_args("--before 42").unwrap(), (100, Some(42)));
    assert_eq!(
        parse_history_args("20 --before 42").unwrap(),
        (20, Some(42))
    );
    assert!(parse_history_args("--before").is_err());
    assert!(parse_history_args("--before 0").is_err());
    assert!(parse_history_args("abc").is_err());
}

#[test]
fn cli_driver_renders_and_clears_a_clarify_question() {
    let mut driver = CliDriver::new("s1".to_string());
    let mut out: Vec<String> = Vec::new();
    driver.on_event(
        "clarify.requested",
        &json!({
            "session_id": "s1",
            "clarify_id": "q1",
            "question": "部署到哪？",
            "choices": ["测试", "生产"],
            "multi_select": false,
            "index": 0,
            "total": 2
        }),
        &mut out,
    );
    assert!(
        out.iter()
            .any(|line| line.contains("1. 测试 (Recommended)")),
        "{out:?}"
    );
    assert!(
        out.iter().any(|line| line.contains("问题 1 / 2")),
        "{out:?}"
    );
    assert!(driver.pending_clarify.is_some());

    driver.on_event(
        "clarify.settled",
        &json!({
            "session_id": "s1",
            "clarify_id": "q1",
            "reason": "answered",
            "detail": "测试"
        }),
        &mut out,
    );
    assert!(driver.pending_clarify.is_none());
    assert!(
        out.iter().any(|line| line.contains("已回答：测试")),
        "{out:?}"
    );
}

#[test]
fn clip_text_counts_chars_not_bytes() {
    let text = "中".repeat(10);
    let clipped = clip_text(&text, 3);
    assert!(clipped.starts_with("中中中"), "{clipped}");
    assert!(clipped.ends_with("..."), "{clipped}");
}
