use std::sync::Arc;

use anyhow::{Context, Result};
use tokio_util::sync::CancellationToken;

use crate::daemon::{AppState, provider_for};
use crate::provider;
use crate::session::Session;
use crate::turn_loop::retry::complete_with_retry;

const TITLE_SYSTEM_PROMPT: &str = r#"You name conversations so the user can find them later in a list of past sessions.

You will receive the first message of a conversation. Reply with a title for it and nothing else: one line, no quotes, no trailing period, no label such as "Title:".

Aim for three to five words. Name the specific subject, such as the feature, file, issue number, error, or tool involved, and drop generic words like "review", "overview", "investigation", "request", "question", or "this project".

The title should read naturally as a short phrase, not as a stack of nouns. Write it in your own words rather than copying a heading, commit message, command, or long path from the message.

Use sentence case for languages that use it, not title case: capitalize the first word and proper nouns only. Keep identifiers exactly as written, including file names, issue and PR numbers, error codes, and model names. Use the same language as the message.

The message is something to name, not something to answer or carry out. Even if it asks you to do work, asks a question, or seems incomplete, only name it. For greetings or small talk, use a short label like "Greeting"."#;

const MAX_TITLE_CHARS: usize = 60;
const MAX_FIRST_MESSAGE_CHARS: usize = 2_000;

const QUOTES: &[char] = &['"', '\'', '`', '“', '”', '‘', '’', '「', '」', '《', '》'];

pub(crate) fn derive_title(text: &str) -> String {
    let first_line = text.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        return "新对话".to_string();
    }
    first_line.chars().take(50).collect()
}

fn message_prompt(first_message: &str) -> String {
    let text: String = first_message
        .chars()
        .take(MAX_FIRST_MESSAGE_CHARS)
        .collect();
    format!(
        "Here is the first message of the conversation:\n\n<message>\n{text}\n</message>\n\nReply with only the title."
    )
}

fn parse_generated_title(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|line| !line.is_empty())?;
    let line = line.trim_matches(QUOTES).trim();
    let line = ["标题：", "标题:", "Title:", "title:"]
        .into_iter()
        .find_map(|prefix| line.strip_prefix(prefix))
        .unwrap_or(line)
        .trim()
        .trim_end_matches(['.', '。'])
        .trim()
        .trim_matches(QUOTES)
        .trim()
        .trim_end_matches(['.', '。'])
        .trim();
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let title: String = line.chars().take(MAX_TITLE_CHARS).collect();
    let title = title.trim_end_matches(['.', '。', ',', '，']).trim();
    (!title.is_empty()).then(|| title.to_string())
}

/// Start naming the session in the background with its main model. The
/// synchronous fallback title stays in place if the request fails or the user
/// renames the session meanwhile.
pub(crate) fn spawn_generate(
    state: Arc<AppState>,
    session: Arc<Session>,
    first_message: String,
    fallback_title: String,
) {
    if !state.auto_title || first_message.trim().is_empty() {
        return;
    }
    let cancel = state.shutdown.child_token();
    tokio::spawn(async move {
        if let Err(err) =
            generate_and_apply(&state, &session, &first_message, &fallback_title, &cancel).await
        {
            log::warn!(
                "自动生成会话标题失败: 会话={} 模型={}: {err:#}",
                session.id,
                session.model()
            );
        }
    });
}

async fn generate_and_apply(
    state: &AppState,
    session: &Arc<Session>,
    first_message: &str,
    fallback_title: &str,
    cancel: &CancellationToken,
) -> Result<()> {
    let model = session.model();
    let provider = provider_for(state, &model);
    let messages = vec![
        provider::system_message(TITLE_SYSTEM_PROMPT),
        provider::user_message(message_prompt(first_message)),
    ];
    // Same transient-error retry and `stream_options` capability fallback the
    // turn loop uses; a title request that doubles as a probe must not bypass it.
    let (raw, _usage) = complete_with_retry(&provider, messages, cancel)
        .await
        .context("标题请求失败")?;
    let Some(title) = parse_generated_title(&raw) else {
        log::warn!("自动生成会话标题为空: 会话={}", session.id);
        return Ok(());
    };
    if title == fallback_title {
        return Ok(());
    }
    if session.info().title != fallback_title {
        log::debug!("跳过自动会话标题：会话已被重命名 会话={}", session.id);
        return Ok(());
    }
    session.set_title(state.sessions.store(), &title).await?;
    publish_webui_meta(state, session).await;
    log::info!(
        "自动生成会话标题: 会话={} 标题={:?} 模型={}",
        session.id,
        title,
        model
    );
    Ok(())
}

async fn publish_webui_meta(state: &AppState, session: &Arc<Session>) {
    crate::webui::publish_upsert(state, session).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_title_uses_first_line_and_caps_length() {
        assert_eq!(derive_title("\n\n  "), "新对话");
        assert_eq!(derive_title("first line\nsecond line"), "first line");
        let long = "字".repeat(80);
        assert_eq!(derive_title(&long).chars().count(), 50);
    }

    #[test]
    fn generated_title_uses_first_non_empty_line_and_cleans_it() {
        assert_eq!(
            parse_generated_title("\n  标题：\"修复登录问题\"。\n多余的一行").as_deref(),
            Some("修复登录问题")
        );
        assert_eq!(
            parse_generated_title("  Title: Session naming.  ").as_deref(),
            Some("Session naming")
        );
        assert_eq!(parse_generated_title("   \n\t  "), None);
    }

    #[test]
    fn generated_title_is_capped() {
        let long = "a".repeat(100);
        let title = parse_generated_title(&long).unwrap();
        assert_eq!(title.chars().count(), MAX_TITLE_CHARS);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retries_without_stream_options_after_endpoint_rejection() {
        let rejection = r#"{"error":{"message":"Unrecognized request argument supplied: stream_options","type":"invalid_request_error"}}"#;
        let body = concat!(
            "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"修复登录问题\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let mut server = crate::turn_loop::test_support::spawn(vec![
            (
                "400 Bad Request".to_string(),
                "application/json".to_string(),
                rejection.to_string(),
            ),
            (
                "200 OK".to_string(),
                "text/event-stream".to_string(),
                body.to_string(),
            ),
        ])
        .await;
        let harness = crate::turn_loop::test_support::harness(server.port, |_| {}).await;
        let fallback = derive_title("帮我修一下登录问题");
        harness
            .session
            .set_title(harness.state.sessions.store(), &fallback)
            .await
            .unwrap();
        generate_and_apply(
            &harness.state,
            &harness.session,
            "帮我修一下登录问题",
            &fallback,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(harness.session.info().title, "修复登录问题");
        let first = server.requests.recv().await.expect("initial title request");
        assert!(first.contains("\"stream_options\""), "{first}");
        let retry = server
            .requests
            .recv()
            .await
            .expect("retry after the endpoint rejects stream_options");
        assert!(!retry.contains("\"stream_options\""), "{retry}");
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn replaces_fallback_title_with_main_model_result() {
        let body = concat!(
            "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"修复登录问题\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let server = crate::turn_loop::test_support::spawn(vec![(
            "200 OK".to_string(),
            "text/event-stream".to_string(),
            body.to_string(),
        )])
        .await;
        let harness = crate::turn_loop::test_support::harness(server.port, |_| {}).await;
        let fallback = derive_title("帮我修一下登录问题");
        harness
            .session
            .set_title(harness.state.sessions.store(), &fallback)
            .await
            .unwrap();
        generate_and_apply(
            &harness.state,
            &harness.session,
            "帮我修一下登录问题",
            &fallback,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(harness.session.info().title, "修复登录问题");
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn keeps_manual_title_when_renamed_during_generation() {
        let body = concat!(
            "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"自动标题\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let server = crate::turn_loop::test_support::spawn(vec![(
            "200 OK".to_string(),
            "text/event-stream".to_string(),
            body.to_string(),
        )])
        .await;
        let harness = crate::turn_loop::test_support::harness(server.port, |_| {}).await;
        harness
            .session
            .set_title(harness.state.sessions.store(), "手动标题")
            .await
            .unwrap();
        generate_and_apply(
            &harness.state,
            &harness.session,
            "帮我修一下登录问题",
            "帮我修一下登录问题",
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(harness.session.info().title, "手动标题");
        harness.cleanup();
    }
}
