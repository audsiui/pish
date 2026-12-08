//! Bot API 10.1 rich messages: native tables, task lists, `<details>` and math.
//!
//! MarkdownV2 has no table syntax, so pish rewrites tables into bullet groups.
//! Rich messages keep the markdown as-is instead, which is what the reader wants
//! for a wide table. Only constructs MarkdownV2 degrades are sent this way:
//! ordinary replies stay on MarkdownV2 for consistent font weight and spacing.
//!
//! Ported from hermes-agent's `plugins/platforms/telegram/adapter.py`
//! (`_needs_rich_rendering`, `_rich_message_payload`, `_try_send_rich`) and
//! `rich_parts.py`.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use regex::Regex;
use serde_json::Value;
use teloxide::types::MessageId;

use crate::config::TelegramConfig;
use crate::telegram::send_errors::{SendError, SendErrorKind};

/// Bot API 10.1 rich cap; a longer reply is split into parts.
pub(crate) const RICH_MAX_CHARS: usize = 32_768;

/// Set once Telegram answers 404/unknown method: every later reply stays on
/// MarkdownV2 instead of repeating a doomed round trip per send.
static RICH_DISABLED: AtomicBool = AtomicBool::new(false);

pub(crate) fn disabled() -> bool {
    RICH_DISABLED.load(Ordering::Relaxed)
}

static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_default()
});

static TASK_LIST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*[-*]\s+\[[ xX]\]\s+").unwrap());

static DETAILS_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^<details\b|^</details>|^<summary\b|^</summary>").unwrap());

static DETAILS_BLOCK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<details\b[^>]*>.*?</details>").unwrap());

/// Telegram Desktop 6.9.1 crashes rendering math inside `<details>`; the Bot API
/// accepts the payload, so rich delivery has to skip it up front.
static DETAILS_MATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?is)\$\$.*?\$\$|\\\[.*?\\\]|\\\(.*?\\\)|\\(?:sum|frac|alpha|beta|gamma|delta|theta|lambda|mu|pi|sigma|int|prod|sqrt|lim|infty|begin\{(?:equation|align|matrix|cases)\})",
    )
    .unwrap()
});

static DETAILS_OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<details\b").unwrap());
static DETAILS_CLOSE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</details\s*>").unwrap());
static SUMMARY_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</summary\s*>").unwrap());

/// True for the constructs MarkdownV2 degrades: pipe tables, task lists,
/// `<details>` and block math.
pub(crate) fn needs_rich_rendering(content: &str) -> bool {
    if content.is_empty() {
        return false;
    }
    if content
        .split('\n')
        .any(crate::telegram::table::is_separator)
    {
        return true;
    }
    if TASK_LIST.is_match(content) || DETAILS_TAG.is_match(content) {
        return true;
    }
    content.contains("$$")
}

/// Hiragana/Katakana, CJK Ext A, CJK Unified, Hangul, CJK Compatibility.
pub(crate) fn has_cjk(content: &str) -> bool {
    content.chars().any(|ch| {
        matches!(
            ch as u32,
            0x3040..=0x30ff
                | 0x3400..=0x4dbf
                | 0x4e00..=0x9fff
                | 0xac00..=0xd7af
                | 0xf900..=0xfaff
                | 0x2_0000..=0x3_23af
        )
    })
}

pub(crate) fn has_details_math_crash_shape(content: &str) -> bool {
    DETAILS_BLOCK
        .find_iter(content)
        .any(|block| DETAILS_MATH.is_match(block.as_str()))
}

/// The markdown a rich message carries: math and currency normalized for the
/// rich parser, then lone newlines turned into hard breaks.
pub(crate) fn normalize_rich(content: &str) -> String {
    let latex = crate::telegram::latex::normalize_latex_rich(content);
    let currency = crate::telegram::latex::escape_rich_currency_dollars(&latex);
    normalize_rich_linebreaks(&currency)
}

/// Convert a lone `\n` (a Markdown soft break) to a hard break; blank lines,
/// fenced code and pipe tables are left untouched.
fn normalize_rich_linebreaks(text: &str) -> String {
    if !text.contains('\n') {
        return text.to_string();
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let fenced = fence_lines(&lines);
    let table = table_lines(&lines);
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for (index, line) in lines.iter().enumerate() {
        out.push_str(line);
        if index + 1 == lines.len() {
            break;
        }
        let hard = !fenced[index]
            && !fenced[index + 1]
            && !table[index]
            && !table[index + 1]
            && !line.trim().is_empty()
            && !lines[index + 1].trim().is_empty();
        if hard {
            out.push_str("  \n");
        } else {
            out.push('\n');
        }
    }
    out
}

/// Lines that belong to a fenced code block (including the fence lines).
fn fence_lines(lines: &[&str]) -> Vec<bool> {
    let mut fenced = vec![false; lines.len()];
    let mut inside = false;
    for (index, line) in lines.iter().enumerate() {
        let opens = fence_opener(line).is_some();
        fenced[index] = inside || opens;
        if opens {
            inside = !inside;
        }
    }
    fenced
}

/// Lines that belong to a pipe table block.
fn table_lines(lines: &[&str]) -> Vec<bool> {
    let mut table = vec![false; lines.len()];
    let mut index = 0usize;
    while index < lines.len() {
        let starts = lines[index].contains('|')
            && lines
                .get(index + 1)
                .is_some_and(|next| crate::telegram::table::is_separator(next));
        if !starts {
            index += 1;
            continue;
        }
        let mut end = index;
        while end < lines.len()
            && (end < index + 2 || crate::telegram::table::is_row(lines[end]))
            && !lines[end].trim().is_empty()
        {
            table[end] = true;
            end += 1;
        }
        index = end.max(index + 1);
    }
    table
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Fence,
    Details,
    Table,
    Paragraph,
}

struct Fence {
    mark: char,
    width: usize,
}

fn fence_opener(line: &str) -> Option<Fence> {
    let trimmed = line.trim_start();
    let mark = trimmed.chars().next()?;
    if mark != '`' && mark != '~' {
        return None;
    }
    let width = trimmed.chars().take_while(|&ch| ch == mark).count();
    if width < 3 {
        return None;
    }
    // A backtick info string holds no backtick.
    if mark == '`' && trimmed[width..].contains('`') {
        return None;
    }
    Some(Fence { mark, width })
}

fn closes_fence(line: &str, fence: &Fence) -> bool {
    let trimmed = line.trim_start();
    let width = trimmed.chars().take_while(|&ch| ch == fence.mark).count();
    width >= fence.width && trimmed[width..].trim().is_empty()
}

fn starts_details(line: &str) -> bool {
    line.trim_start()
        .to_ascii_lowercase()
        .starts_with("<details")
}

fn starts_table(lines: &[&str], index: usize) -> bool {
    let line = lines[index];
    line.trim_start().starts_with('|')
        || (line.contains('|')
            && lines
                .get(index + 1)
                .is_some_and(|next| crate::telegram::table::is_separator(next)))
}

fn chars(text: &str) -> usize {
    text.chars().count()
}

/// *content* as consecutive parts of at most *limit* chars, split on block
/// boundaries; a `<details>` element, a fenced block and a table stay atomic.
pub(crate) fn split_rich_markdown(content: &str, limit: usize) -> Vec<String> {
    if limit == 0 || chars(content) <= limit {
        return vec![content.to_string()];
    }
    let lines: Vec<&str> = content.split('\n').collect();
    let pieces: Vec<String> = split_blocks(&lines)
        .into_iter()
        .flat_map(|(kind, block)| fit_block(kind, &block, limit))
        .collect();
    let mut parts: Vec<String> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut current_len = 0usize;
    for piece in pieces {
        let mut added = chars(&piece) + if current.is_empty() { 0 } else { 2 };
        if !current.is_empty() && current_len + added > limit {
            parts.push(current.join("\n\n"));
            current.clear();
            current_len = 0;
            added = chars(&piece);
        }
        current.push(piece);
        current_len += added;
    }
    if !current.is_empty() {
        parts.push(current.join("\n\n"));
    }
    parts
}

fn split_blocks(lines: &[&str]) -> Vec<(BlockKind, Vec<String>)> {
    let mut blocks: Vec<(BlockKind, Vec<String>)> = Vec::new();
    let mut index = 0usize;
    while index < lines.len() {
        let line = lines[index];
        if line.trim().is_empty() {
            index += 1;
            continue;
        }
        if let Some(fence) = fence_opener(line) {
            let mut block = vec![line.to_string()];
            index += 1;
            while index < lines.len() {
                block.push(lines[index].to_string());
                let closed = closes_fence(lines[index], &fence);
                index += 1;
                if closed {
                    break;
                }
            }
            blocks.push((BlockKind::Fence, block));
            continue;
        }
        if starts_details(line) {
            // Nested `<details>` stay in one block: depth, not the first close tag.
            let mut depth = 0i64;
            let mut block = Vec::new();
            while index < lines.len() {
                let current = lines[index];
                block.push(current.to_string());
                depth +=
                    count(&DETAILS_OPEN, current) as i64 - count(&DETAILS_CLOSE, current) as i64;
                index += 1;
                if depth <= 0 {
                    break;
                }
            }
            blocks.push((BlockKind::Details, block));
            continue;
        }
        if starts_table(lines, index) {
            let piped = lines[index].trim_start().starts_with('|');
            let mut block = Vec::new();
            while index < lines.len()
                && !lines[index].trim().is_empty()
                && (lines[index].trim_start().starts_with('|')
                    || (!piped && lines[index].contains('|')))
            {
                block.push(lines[index].to_string());
                index += 1;
            }
            blocks.push((BlockKind::Table, block));
            continue;
        }
        let mut block = vec![line.to_string()];
        index += 1;
        while index < lines.len()
            && !lines[index].trim().is_empty()
            && fence_opener(lines[index]).is_none()
            && !starts_details(lines[index])
            && !starts_table(lines, index)
        {
            block.push(lines[index].to_string());
            index += 1;
        }
        blocks.push((BlockKind::Paragraph, block));
    }
    blocks
}

fn count(pattern: &Regex, text: &str) -> usize {
    pattern.find_iter(text).count()
}

fn fit_block(kind: BlockKind, block: &[String], limit: usize) -> Vec<String> {
    let text = block.join("\n");
    if chars(&text) <= limit {
        return vec![text];
    }
    match kind {
        BlockKind::Fence => fit_fence(block, limit),
        BlockKind::Table => fit_table(block, limit),
        BlockKind::Details => fit_details(block, limit).unwrap_or_else(|| {
            greedy(block, limit)
                .into_iter()
                .map(|group| group.join("\n"))
                .collect()
        }),
        BlockKind::Paragraph => greedy(block, limit)
            .into_iter()
            .map(|group| group.join("\n"))
            .collect(),
    }
}

/// Group lines into runs joined by `\n` within *budget*; an over-wide line is cut.
fn greedy(lines: &[String], budget: usize) -> Vec<Vec<String>> {
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut current_len = 0usize;
    let budget = budget.max(1);
    for line in lines {
        let width = chars(line);
        if width > budget {
            if !current.is_empty() {
                groups.push(std::mem::take(&mut current));
                current_len = 0;
            }
            let cut: Vec<char> = line.chars().collect();
            for piece in cut.chunks(budget) {
                groups.push(vec![piece.iter().collect()]);
            }
            log::warn!(
                "telegram rich part: a {width}-char line exceeds the {budget}-char cap; cut mid-line"
            );
            continue;
        }
        let separator = usize::from(!current.is_empty());
        if !current.is_empty() && current_len + separator + width > budget {
            groups.push(std::mem::take(&mut current));
            current_len = 0;
        }
        let separator = usize::from(!current.is_empty());
        current.push(line.clone());
        current_len += separator + width;
    }
    if !current.is_empty() {
        groups.push(current);
    }
    groups
}

fn fit_fence(block: &[String], limit: usize) -> Vec<String> {
    let Some(fence) = fence_opener(&block[0]) else {
        return greedy(block, limit)
            .into_iter()
            .map(|group| group.join("\n"))
            .collect();
    };
    let marker = fence.mark.to_string().repeat(fence.width);
    let opener = block[0].trim_end();
    let has_closer = block.len() > 1 && closes_fence(&block[block.len() - 1], &fence);
    let body: &[String] = if has_closer {
        &block[1..block.len() - 1]
    } else {
        &block[1..]
    };
    let closer = if has_closer {
        format!("\n{marker}")
    } else {
        String::new()
    };
    let budget = limit.saturating_sub(chars(opener) + chars(&closer) + 2);
    if budget < 1 {
        return vec![block.join("\n").chars().take(limit).collect()];
    }
    greedy(body, budget)
        .into_iter()
        .map(|group| format!("{opener}\n{}{closer}", group.join("\n")))
        .collect()
}

fn fit_table(block: &[String], limit: usize) -> Vec<String> {
    let header_len = if block.len() > 2 { 2 } else { 1 };
    let header = &block[..header_len];
    let header_chars = chars(&header.join("\n")) + 1;
    let budget = limit.saturating_sub(header_chars);
    let rows = &block[header_len..];
    if budget < 1 || rows.is_empty() {
        return greedy(block, limit)
            .into_iter()
            .map(|group| group.join("\n"))
            .collect();
    }
    greedy(rows, budget)
        .into_iter()
        .map(|group| {
            let mut part = header.to_vec();
            part.extend(group);
            part.join("\n")
        })
        .collect()
}

/// Split a `<details>` element so every part closes it and the next reopens it
/// with its `<summary>`; the body keeps its own block rules.
fn fit_details(block: &[String], limit: usize) -> Option<Vec<String>> {
    let text = block.join("\n");
    let head_end = SUMMARY_END.find(&text)?;
    let tail = text.trim_end();
    let close = "</details>".len();
    if tail.len() < close || !tail[tail.len() - close..].eq_ignore_ascii_case("</details>") {
        return None;
    }
    let head = &text[..head_end.end()];
    let body = text[head_end.end()..tail.len() - close].trim_matches('\n');
    if DETAILS_OPEN.is_match(&head[1..]) {
        return None; // a nested element inside the head: no safe reopen point
    }
    let budget = limit.checked_sub(chars(head) + chars("\n\n\n\n</details>"))?;
    if budget < 64 || body.trim().is_empty() {
        return None;
    }
    Some(
        split_rich_markdown(body, budget)
            .into_iter()
            .map(|part| format!("{head}\n\n{part}\n\n</details>"))
            .collect(),
    )
}

/// Send one rich message; `Ok(None)` when Telegram accepted it without an id.
pub(crate) async fn send_rich_message(
    config: &TelegramConfig,
    chat_id: i64,
    markdown: &str,
    reply_to: Option<MessageId>,
) -> Result<Option<i32>, SendError> {
    send_rich_message_to(
        "https://api.telegram.org",
        config.bot_token.trim(),
        chat_id,
        markdown,
        reply_to,
    )
    .await
}

async fn send_rich_message_to(
    base_url: &str,
    token: &str,
    chat_id: i64,
    markdown: &str,
    reply_to: Option<MessageId>,
) -> Result<Option<i32>, SendError> {
    let url = format!(
        "{}/bot{token}/sendRichMessage",
        base_url.trim_end_matches('/')
    );
    // This endpoint answers only `reply_parameters`; `reply_to_message_id` is
    // silently ignored.
    let mut body = serde_json::json!({
        "chat_id": chat_id,
        "rich_message": {"markdown": markdown},
    });
    if let Some(message_id) = reply_to {
        body["reply_parameters"] = serde_json::json!({"message_id": message_id.0});
    }
    let payload = serde_json::to_vec(&body)
        .map_err(|err| SendError::new(SendErrorKind::Local, format!("rich message body: {err}")))?;
    let response = CLIENT
        .post(&url)
        .header("Content-Type", "application/json")
        .body(payload)
        .send()
        .await
        .map_err(|err| {
            let kind = if err.is_connect() {
                SendErrorKind::Unsent
            } else {
                SendErrorKind::Lost
            };
            SendError::new(kind, err.to_string())
        })?;
    let status = response.status();
    let text = response.text().await.map_err(|err| {
        SendError::new(
            if err.is_connect() {
                SendErrorKind::Unsent
            } else {
                SendErrorKind::Lost
            },
            err.to_string(),
        )
    })?;
    let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
        return Err(SendError::new(
            SendErrorKind::Lost,
            format!("sendRichMessage answered HTTP {status} with an unreadable body"),
        ));
    };
    if parsed.get("ok").and_then(Value::as_bool) == Some(true) {
        let id = parsed.pointer("/result/message_id").and_then(Value::as_i64);
        let Some(id) = id else {
            log::warn!("telegram sendRichMessage returned no message_id; delivery unknown");
            return Ok(None);
        };
        return match i32::try_from(id) {
            Ok(id) => {
                log::info!(
                    "telegram rich send ok chat_id={chat_id} chars={}",
                    markdown.chars().count()
                );
                Ok(Some(id))
            }
            Err(_) => {
                log::warn!("telegram sendRichMessage returned an out-of-range message_id {id}");
                Ok(None)
            }
        };
    }
    let description = parsed
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or(text.as_str())
        .to_string();
    let retry_after = parsed
        .pointer("/parameters/retry_after")
        .and_then(Value::as_u64);
    let kind = if retry_after.is_some() || status.as_u16() == 429 {
        SendErrorKind::Flood
    } else if status.as_u16() == 404
        || description.to_ascii_lowercase().contains("not found")
        || description.to_ascii_lowercase().contains("unknown method")
    {
        SendErrorKind::Unsupported
    } else if status.as_u16() == 400 || description.to_ascii_lowercase().contains("can't parse") {
        SendErrorKind::Refused
    } else if status.as_u16() >= 500 {
        SendErrorKind::ServerError
    } else if status.as_u16() >= 400 {
        SendErrorKind::Refused
    } else {
        SendErrorKind::Lost
    };
    if kind == SendErrorKind::Unsupported && !RICH_DISABLED.swap(true, Ordering::Relaxed) {
        log::warn!("telegram sendRichMessage unsupported; falling back to MarkdownV2");
    }
    Err(SendError {
        kind,
        message: format!("sendRichMessage: {description}"),
        retry_after,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn rich_eligibility_covers_the_four_degraded_constructs() {
        assert!(needs_rich_rendering("| a | b |\n| --- | --- |\n| 1 | 2 |"));
        assert!(needs_rich_rendering("- [ ] todo\n- [x] done"));
        assert!(needs_rich_rendering(
            "<details><summary>s</summary>x</details>"
        ));
        assert!(needs_rich_rendering("$$x^2$$"));
        assert!(!needs_rich_rendering("just a paragraph with **bold** text"));
    }

    #[test]
    fn cjk_and_details_math_are_gated() {
        assert!(has_cjk("中文表格"));
        assert!(has_cjk("한국어"));
        assert!(!has_cjk("plain ascii"));
        assert!(has_details_math_crash_shape(
            "<details><summary>s</summary>$$x$$</details>"
        ));
        assert!(has_details_math_crash_shape(
            "<details>\n<summary>s</summary>\n\\alpha\n</details>"
        ));
        assert!(!has_details_math_crash_shape(
            "<details><summary>s</summary>plain</details>"
        ));
    }

    #[test]
    fn rich_normalization_hard_wraps_soft_breaks() {
        let out = normalize_rich("line one\nline two\n\npara\n```\ncode\nmore\n```");
        assert!(out.contains("line one  \nline two"), "{out}");
        assert!(out.contains("\n\npara"), "{out}");
        assert!(out.contains("```\ncode\nmore\n```"), "{out}");
        // A pipe table keeps its rows untouched.
        let table = "| a | b |\n| --- | --- |\n| 1 | 2 |";
        assert_eq!(normalize_rich(table), table);
    }

    #[test]
    fn short_content_is_one_part() {
        assert_eq!(split_rich_markdown("hello", 100), vec!["hello"]);
    }

    #[test]
    fn tables_repeat_their_header_across_parts() {
        let rows = "| a | b |\n| --- | --- |\n".to_string() + &"| 1 | 2 |\n".repeat(200);
        let parts = split_rich_markdown(&rows, 300);
        assert!(parts.len() > 1);
        for part in &parts {
            assert!(part.starts_with("| a | b |\n| --- | --- |"), "{part}");
            assert!(chars(part) <= 300, "{part}");
        }
    }

    #[test]
    fn fences_close_and_reopen_across_parts() {
        let code = "```rust\n".to_string() + &"let x = 1;\n".repeat(100) + "```";
        let parts = split_rich_markdown(&code, 200);
        assert!(parts.len() > 1);
        for part in &parts {
            assert!(part.starts_with("```rust"), "{part}");
            assert!(part.ends_with("```"), "{part}");
            assert!(chars(part) <= 200, "{part}");
        }
    }

    #[test]
    fn an_over_wide_line_is_hard_cut() {
        let long = "x".repeat(500);
        let parts = split_rich_markdown(&long, 120);
        assert_eq!(parts.len(), 5);
        for part in &parts {
            assert!(chars(part) <= 120);
        }
    }

    #[test]
    fn details_split_keeps_every_part_closed() {
        let body = "row\n".repeat(80);
        let details = format!("<details>\n<summary>s</summary>\n\n{body}\n</details>");
        let parts = split_rich_markdown(&details, 120);
        assert!(parts.len() > 1);
        for part in &parts {
            assert!(
                part.starts_with("<details>\n<summary>s</summary>"),
                "{part}"
            );
            assert!(part.ends_with("</details>"), "{part}");
            assert!(chars(part) <= 120, "{part}");
        }
    }

    /// One HTTP exchange: answer with *status* and *body*, hand back the request body.
    async fn serve(
        status: &'static str,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let read = stream.read(&mut chunk).await.unwrap();
                if read == 0 {
                    break;
                }
                buffer.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&buffer).to_string();
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let length = text[..head_end]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if buffer.len() >= head_end + 4 + length {
                        let body = text[head_end + 4..head_end + 4 + length].to_string();
                        stream.write_all(response.as_bytes()).await.unwrap();
                        stream.flush().await.unwrap();
                        return body;
                    }
                }
            }
            String::new()
        });
        (base, handle)
    }

    const OK_BODY: &str = r#"{"ok":true,"result":{"message_id":7}}"#;
    const MISSING_BODY: &str = r#"{"ok":false,"description":"Not Found"}"#;

    #[tokio::test]
    async fn rich_send_posts_the_normalized_markdown() {
        let (base, handle) = serve("200 OK", OK_BODY).await;
        let id = send_rich_message_to(&base, "token", 42, "| a | b |", Some(MessageId(99)))
            .await
            .unwrap();
        assert_eq!(id, Some(7));
        let body = handle.await.unwrap();
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["chat_id"], 42);
        assert_eq!(parsed["rich_message"]["markdown"], "| a | b |");
        assert_eq!(parsed["reply_parameters"]["message_id"], 99);
    }

    #[tokio::test]
    async fn a_missing_endpoint_latches_rich_off() {
        let (base, handle) = serve("404 Not Found", MISSING_BODY).await;
        let error = send_rich_message_to(&base, "token", 42, "x", None)
            .await
            .unwrap_err();
        assert_eq!(error.kind, SendErrorKind::Unsupported);
        assert!(disabled());
        let body = handle.await.unwrap();
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert!(
            parsed.get("reply_parameters").is_none(),
            "an unanchored send must not carry the key: {body}"
        );
        RICH_DISABLED.store(false, Ordering::Relaxed);
    }
}
