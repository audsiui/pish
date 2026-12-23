use anyhow::Result;
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::compress;
use crate::daemon::{AdapterHealth, AppState};
use crate::reasoning::ReasoningLevel;
use crate::session::{Session, SessionInfo};
use crate::store::UsageTotals;
use crate::update::UpdateInfo;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct ContextReport {
    pub used: u64,
    pub window: u64,
    pub threshold: f64,
    pub keep_last: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SessionReport {
    pub session: SessionInfo,
    pub messages: usize,
    pub compressions: u64,
    pub context: ContextReport,
    pub busy: bool,
    pub queued: usize,
    pub model_priced: bool,
    #[serde(default)]
    pub review_running: bool,
    #[serde(default)]
    pub review_last_summary: Option<String>,
    /// Tokens and cost spent by this session's background subagents.
    #[serde(default)]
    pub subagent_usage: UsageTotals,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RuntimeReport {
    pub version: String,
    pub home: PathBuf,
    pub workspace: PathBuf,
    pub model: String,
    pub reasoning_effort: Option<String>,
    pub telegram: bool,
    pub telegram_allowed_user: Option<u64>,
    pub telegram_health: AdapterHealth,
    pub pid: u32,
    pub sessions: i64,
    pub usage: UsageTotals,
    #[serde(default)]
    pub pricing_configured: bool,
    #[serde(default)]
    pub current_model_priced: bool,
    /// Models whose recorded historical usage includes tokens booked while no
    /// price was configured, sorted by name. Their cost stays $0; adding a
    /// price later only affects future usage.
    #[serde(default)]
    pub unpriced_models: Vec<String>,
    /// Models with recorded usage that have no price entry in the current
    /// configuration, sorted by name. Future usage on them is billed at $0.
    #[serde(default)]
    pub currently_unpriced_models: Vec<String>,
    /// Ledger breakdowns reused by `runtime.status` so one request does not
    /// aggregate the usage table twice. Omitted from the CLI IPC JSON shape.
    #[serde(skip)]
    pub usage_by_source: Vec<(String, UsageTotals)>,
    #[serde(skip)]
    pub usage_by_model: Vec<(String, UsageTotals)>,
    pub update: UpdateInfo,
}

impl RuntimeReport {
    pub(crate) async fn collect(state: &AppState) -> Result<Self> {
        let store = state.sessions.store();
        let crate::store::UsageLedgerSummary {
            totals,
            by_kind,
            by_model,
            unpriced_models,
        } = store.usage_summary().await?;
        let mut currently_unpriced_models: Vec<String> = by_model
            .iter()
            .filter(|(model, _)| !state.config.pricing.contains_key(model))
            .map(|(model, _)| model.clone())
            .collect();
        currently_unpriced_models.sort();
        Ok(Self {
            version: env!("CARGO_PKG_VERSION").to_string(),
            home: state.paths.home.clone(),
            workspace: state.config.workspace.clone(),
            model: state.config.model.clone(),
            reasoning_effort: state
                .config
                .reasoning_effort
                .map(|level| level.as_str().to_string()),
            telegram: state.config.telegram.enabled(),
            telegram_allowed_user: state.config.telegram.allowed_user_id,
            telegram_health: state.telegram_health(),
            pid: std::process::id(),
            sessions: store.session_count().await?,
            usage: totals,
            pricing_configured: !state.config.pricing.is_empty(),
            current_model_priced: state.config.pricing.contains_key(&state.config.model),
            unpriced_models,
            currently_unpriced_models,
            usage_by_source: by_kind,
            usage_by_model: by_model,
            update: state.update.lock().expect("lock poisoned").clone(),
        })
    }
}

pub(crate) async fn session_report(state: &AppState, session: &Session) -> Result<SessionReport> {
    let info = session.info();
    let used = (compress::estimate_tokens_rough(&session.system_prompt())
        .saturating_add(session.estimated_tokens())) as u64;
    Ok(SessionReport {
        messages: session.messages_len(),
        compressions: state
            .sessions
            .store()
            .count_compression_summaries(&session.id)
            .await?,
        context: ContextReport {
            used,
            window: state.config.context_window,
            threshold: state.config.compression_threshold,
            keep_last: state.config.compression_keep_last_messages,
        },
        busy: session.is_busy(),
        queued: session.queued_len(),
        model_priced: state.config.pricing.contains_key(&info.model),
        review_running: session.review_running(),
        review_last_summary: session.last_review_summary(),
        subagent_usage: state.sessions.store().subagent_usage(&session.id).await?,
        session: info,
    })
}

struct Rows {
    title: String,
    rows: Vec<(String, String)>,
}

impl Rows {
    fn markdown(&self) -> String {
        let mut out = format!("**{}**\n\n", self.title);
        let body = self
            .rows
            .iter()
            .map(|(label, value)| format!("- **{label}**：{value}"))
            .collect::<Vec<_>>()
            .join("\n");
        out.push_str(&body);
        out
    }
}

pub(crate) fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn percent(part: u64, whole: u64) -> String {
    if whole == 0 {
        return "—".to_string();
    }
    format!("{:.1}%", part as f64 * 100.0 / whole as f64)
}

fn money(cost: f64) -> String {
    format!("${cost:.6}")
}

fn stamp(raw: &str) -> String {
    match DateTime::parse_from_rfc3339(raw) {
        Ok(value) => value
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
        Err(_) => raw.to_string(),
    }
}

fn reasoning_text(session: Option<&str>, global: Option<&str>) -> String {
    let session_level = session.and_then(|raw| ReasoningLevel::parse(raw).ok());
    if let Some(level) = session_level.filter(|level| !level.is_auto()) {
        return format!("{}（会话）", level.as_str());
    }
    match global.and_then(|raw| ReasoningLevel::parse(raw).ok()) {
        Some(level) => format!("{}（全局）", level.as_str()),
        None => "auto（提供商默认）".to_string(),
    }
}

fn telegram_text(runtime: &RuntimeReport) -> String {
    if !runtime.telegram {
        return "未启用".to_string();
    }
    let state = match runtime.telegram_health.state.as_str() {
        "disabled" => "未运行",
        "starting" => "启动中",
        "running" => "正常",
        "error" => "异常",
        other => other,
    };
    let mut text = format!("已启用 · {state}");
    if let Some(user) = runtime.telegram_allowed_user {
        text.push_str(&format!(" · 白名单 {user}"));
    }
    if let Some(error) = runtime.telegram_health.error.as_deref() {
        text.push_str(&format!(" · {error}"));
    }
    text
}

fn update_text(update: &UpdateInfo) -> String {
    if let Some(error) = update.error.as_deref() {
        return format!("检查失败：{error}");
    }
    if update.available {
        return match update.latest_version.as_deref() {
            Some(version) => format!("v{version} 可用"),
            None => "有可用更新".to_string(),
        };
    }
    if update.checked_at.is_some() {
        "已是最新".to_string()
    } else {
        "未检查".to_string()
    }
}

fn usage_rows(report: &SessionReport) -> Rows {
    let info = &report.session;
    let sub = &report.subagent_usage;
    // Subagents are an implementation detail of this conversation, so their
    // spend belongs on the same bill. The "子代理" row below is a breakdown of
    // that part, not an extra line: these totals already include it.
    let prompt = info.prompt_tokens + sub.prompt_tokens.max(0) as u64;
    let cached = (info.cached_tokens + sub.cached_tokens.max(0) as u64).min(prompt);
    let completion = info.completion_tokens + sub.completion_tokens.max(0) as u64;
    let reasoning = info.reasoning_tokens + sub.reasoning_tokens.max(0) as u64;
    let total = info.total_tokens + sub.total_tokens.max(0) as u64;
    let cost = info.estimated_cost_usd + sub.estimated_cost_usd;
    let mut rows = vec![
        (
            "输入".to_string(),
            format!(
                "{} · 缓存命中 {}（{}）· 未命中计费 {}",
                thousands(prompt),
                thousands(cached),
                percent(cached, prompt),
                thousands(prompt - cached)
            ),
        ),
        (
            "输出".to_string(),
            if reasoning > 0 {
                format!(
                    "{} · 其中思考 {}",
                    thousands(completion),
                    thousands(reasoning)
                )
            } else {
                thousands(completion)
            },
        ),
        ("合计".to_string(), thousands(total)),
        ("估算费用".to_string(), money(cost)),
    ];
    if sub.total_tokens > 0 || sub.estimated_cost_usd > 0.0 {
        rows.push((
            "子代理".to_string(),
            format!(
                "{} tokens · {}（已计入合计）",
                thousands(sub.total_tokens.max(0) as u64),
                money(sub.estimated_cost_usd)
            ),
        ));
    }
    if !report.model_priced {
        rows.push((
            "注意".to_string(),
            "当前模型未配置价格，之后新产生的用量按 $0 计（历史估算按记账时价格保留）".to_string(),
        ));
    }
    rows.push((
        "上下文".to_string(),
        format!(
            "~{} / {}（{}）",
            thousands(report.context.used),
            thousands(report.context.window),
            percent(report.context.used, report.context.window)
        ),
    ));
    rows.push((
        "消息".to_string(),
        format!("{} · 压缩 {} 次", report.messages, report.compressions),
    ));
    if report.review_running {
        rows.push(("自审".to_string(), "运行中（token 已计入合计）".to_string()));
    }
    if let Some(summary) = report.review_last_summary.as_deref() {
        rows.push(("最近自审".to_string(), summary.to_string()));
    }
    Rows {
        title: format!("会话用量 · {}", info.model),
        rows,
    }
}

/// Explain billing coverage using historical facts (`unpriced_models` from the
/// ledger) separately from current pricing (which only affects new usage). The
/// caller supplies the session report so its current model can be mentioned
/// without repeating the global default model.
fn pricing_warning(runtime: &RuntimeReport, session: Option<&SessionReport>) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let historical = &runtime.unpriced_models;
    let current_used = &runtime.currently_unpriced_models;
    if !runtime.pricing_configured {
        parts.push(
            "当前未配置任何模型价格，之后新产生的用量按 $0 计；历史估算费用按记账时价格保留"
                .to_string(),
        );
        if !historical.is_empty() {
            parts.push(format!(
                "以下模型的历史用量在记账时未配置价格，已按 $0 记录（实际花费更高）：{}",
                historical.join("、")
            ));
        }
        return Some(parts.join("；"));
    }
    if !historical.is_empty() {
        parts.push(format!(
            "以下模型的部分历史用量在记账时未配置价格，已按 $0 记录（实际花费更高；补充价格只影响之后新产生的用量）：{}",
            historical.join("、")
        ));
    }
    if !current_used.is_empty() {
        parts.push(format!(
            "以下模型当前未配置价格，之后新产生的用量按 $0 计：{}",
            current_used.join("、")
        ));
    }
    let mut extra_current: Vec<String> = Vec::new();
    if !runtime.current_model_priced && !current_used.iter().any(|m| m == &runtime.model) {
        extra_current.push(runtime.model.clone());
    }
    if let Some(report) = session {
        let model = &report.session.model;
        if !report.model_priced
            && !current_used.iter().any(|m| m == model)
            && !extra_current.iter().any(|m| m == model)
        {
            extra_current.push(model.clone());
        }
    }
    if !extra_current.is_empty() {
        parts.push(format!(
            "当前模型 {} 未配置价格，之后新产生的用量按 $0 计",
            extra_current.join("、")
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("；"))
    }
}

fn global_cost_text(runtime: &RuntimeReport) -> String {
    money(runtime.usage.estimated_cost_usd)
}

fn status_rows(runtime: &RuntimeReport, session: Option<&SessionReport>) -> Rows {
    let title = format!("pish {} · daemon {}", runtime.version, runtime.pid);
    let Some(report) = session else {
        let mut rows = vec![
            ("会话".to_string(), "无".to_string()),
            (
                "模型".to_string(),
                format!(
                    "{} · 推理 {}",
                    runtime.model,
                    reasoning_text(None, runtime.reasoning_effort.as_deref())
                ),
            ),
            (
                "工作区".to_string(),
                runtime.workspace.display().to_string(),
            ),
            (
                "用量".to_string(),
                format!(
                    "输入 {} · 输出 {} · 合计 {} · 缓存命中 {} · 思考 {}",
                    thousands(runtime.usage.prompt_tokens.max(0) as u64),
                    thousands(runtime.usage.completion_tokens.max(0) as u64),
                    thousands(runtime.usage.total_tokens.max(0) as u64),
                    thousands(runtime.usage.cached_tokens.max(0) as u64),
                    thousands(runtime.usage.reasoning_tokens.max(0) as u64),
                ),
            ),
            ("估算费用".to_string(), global_cost_text(runtime)),
        ];
        if let Some(warning) = pricing_warning(runtime, None) {
            rows.push(("计费提示".to_string(), warning));
        }
        rows.push(("Telegram".to_string(), telegram_text(runtime)));
        rows.push(("更新".to_string(), update_text(&runtime.update)));
        return Rows { title, rows };
    };
    let info = &report.session;
    let sub = &report.subagent_usage;
    // Same bill as `/usage`: child sessions are this conversation's work.
    let prompt_tokens = info.prompt_tokens + sub.prompt_tokens.max(0) as u64;
    let completion_tokens = info.completion_tokens + sub.completion_tokens.max(0) as u64;
    let total_tokens = info.total_tokens + sub.total_tokens.max(0) as u64;
    let session_cost = info.estimated_cost_usd + sub.estimated_cost_usd;
    let mut rows = vec![
        (
            "会话".to_string(),
            format!(
                "{} · {}",
                info.id,
                if info.title.is_empty() {
                    "未命名"
                } else {
                    info.title.as_str()
                }
            ),
        ),
        (
            "模型".to_string(),
            format!(
                "{} · 推理 {}",
                info.model,
                reasoning_text(
                    info.reasoning_effort.as_deref(),
                    runtime.reasoning_effort.as_deref()
                )
            ),
        ),
        (
            "上下文".to_string(),
            format!(
                "{} · 压缩阈值 {:.0}% · 保留最近 {} 条",
                thousands(report.context.window),
                report.context.threshold * 100.0,
                report.context.keep_last
            ),
        ),
        (
            "当前占用".to_string(),
            format!(
                "~{} / {}（{}）",
                thousands(report.context.used),
                thousands(report.context.window),
                percent(report.context.used, report.context.window)
            ),
        ),
        (
            "用量".to_string(),
            format!(
                "输入 {} · 输出 {} · 合计 {}",
                thousands(prompt_tokens),
                thousands(completion_tokens),
                thousands(total_tokens)
            ),
        ),
        (
            "消息".to_string(),
            format!("{} · 压缩 {} 次", report.messages, report.compressions),
        ),
    ];
    if info.compression_failures > 0 {
        rows.push((
            "压缩失败".to_string(),
            format!("{} 次", info.compression_failures),
        ));
    }
    if let Some(until) = info.compression_cooldown_until.as_deref() {
        rows.push(("压缩冷却".to_string(), format!("至 {}", stamp(until))));
    }
    let mut state = if report.busy { "忙碌" } else { "空闲" }.to_string();
    state.push_str(&format!(" · 队列 {}", report.queued));
    if report.review_running {
        state.push_str(" · 自审中");
    }
    if info.queue_paused {
        state.push_str(" · 队列已暂停");
    }
    rows.push(("状态".to_string(), state));
    if info.queue_paused {
        rows.push((
            "恢复".to_string(),
            "发送 /retry 重试上一轮，或发送 /discard 丢弃未知回合继续；已有排队消息或待生效插话时，先用 /queue clear（并取消插话）清空再 /retry".to_string(),
        ));
    }
    if let Some(summary) = report.review_last_summary.as_deref() {
        rows.push(("最近自审".to_string(), summary.to_string()));
    }
    let cost = format!(
        "{}（全局 {}）",
        money(session_cost),
        global_cost_text(runtime)
    );
    rows.push(("费用".to_string(), cost));
    if let Some(warning) = pricing_warning(runtime, Some(report)) {
        rows.push(("计费提示".to_string(), warning));
    }
    rows.push((
        "工作区".to_string(),
        runtime.workspace.display().to_string(),
    ));
    rows.push((
        "创建".to_string(),
        format!(
            "{} · 更新 {}",
            stamp(&info.created_at),
            stamp(&info.updated_at)
        ),
    ));
    if let Some(when) = info.interrupted_at.as_deref() {
        rows.push(("上次中断".to_string(), stamp(when)));
    }
    if let Some(error) = info.last_error.as_deref() {
        let prefix = info
            .last_exit_reason
            .as_deref()
            .map(|reason| format!("{reason}: "))
            .unwrap_or_default();
        rows.push(("上次错误".to_string(), format!("{prefix}{error}")));
    }
    rows.push(("Telegram".to_string(), telegram_text(runtime)));
    rows.push(("更新".to_string(), update_text(&runtime.update)));
    Rows { title, rows }
}

pub(crate) fn usage_markdown(report: &SessionReport) -> String {
    usage_rows(report).markdown()
}

pub(crate) fn status_markdown(runtime: &RuntimeReport, session: Option<&SessionReport>) -> String {
    status_rows(runtime, session).markdown()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_session_info() -> SessionInfo {
        SessionInfo {
            id: "ab12cd34".to_string(),
            title: "我的会话".to_string(),
            model: "deepseek-v4.1-flash".to_string(),
            created_at: "2026-12-04T02:00:00+00:00".to_string(),
            updated_at: "2026-12-04T03:30:00+00:00".to_string(),
            prompt_tokens: 15_801,
            completion_tokens: 1_234,
            total_tokens: 17_035,
            cached_tokens: 3_456,
            reasoning_tokens: 345,
            estimated_cost_usd: 0.012345,
            interrupted_at: None,
            last_exit_reason: None,
            last_error: None,
            queue_paused: false,
            compression_failures: 0,
            compression_cooldown_until: None,
            compression_ineffective: 0,
            compression_verdict_pending: false,
            compression_last_error: None,
            active_turn: None,
            reasoning_effort: Some("high".to_string()),
            kind: "user".to_string(),
            channel: "telegram".to_string(),
            last_seq: 0,
        }
    }

    fn sample_session_report() -> SessionReport {
        SessionReport {
            session: sample_session_info(),
            messages: 42,
            compressions: 3,
            context: ContextReport {
                used: 45_678,
                window: 128_000,
                threshold: 0.5,
                keep_last: 20,
            },
            busy: false,
            queued: 0,
            model_priced: true,
            review_running: false,
            review_last_summary: None,
            subagent_usage: UsageTotals::default(),
        }
    }

    fn sample_runtime_report() -> RuntimeReport {
        let mut health = AdapterHealth::disabled();
        health.state = "running".to_string();
        RuntimeReport {
            version: "0.0.1".to_string(),
            home: PathBuf::from("/home/pish"),
            workspace: PathBuf::from("/ws"),
            model: "deepseek-v4.1-flash".to_string(),
            reasoning_effort: Some("medium".to_string()),
            telegram: true,
            telegram_allowed_user: Some(12345),
            telegram_health: health,
            pid: 4242,
            sessions: 7,
            usage: UsageTotals {
                prompt_tokens: 100_000,
                completion_tokens: 20_000,
                total_tokens: 120_000,
                cached_tokens: 30_000,
                reasoning_tokens: 5_000,
                estimated_cost_usd: 1.234567,
            },
            pricing_configured: true,
            current_model_priced: true,
            unpriced_models: Vec::new(),
            currently_unpriced_models: Vec::new(),
            usage_by_source: Vec::new(),
            usage_by_model: Vec::new(),
            update: UpdateInfo::default(),
        }
    }

    #[test]
    fn usage_markdown_reports_tokens_and_context() {
        let report = sample_session_report();
        let text = usage_markdown(&report);
        assert!(
            text.contains("- **输入**：15,801 · 缓存命中 3,456（21.9%）· 未命中计费 12,345"),
            "{text}"
        );
        assert!(text.contains("- **输出**：1,234 · 其中思考 345"), "{text}");
        assert!(text.contains("- **合计**：17,035"), "{text}");
        assert!(text.contains("- **估算费用**：$0.012345"), "{text}");
        assert!(
            text.contains("- **上下文**：~45,678 / 128,000（35.7%）"),
            "{text}"
        );
        assert!(text.contains("- **消息**：42 · 压缩 3 次"), "{text}");
        assert!(!text.contains("prompt:"), "{text}");
    }

    #[test]
    fn usage_markdown_converts_to_markdown_v2() {
        let report = sample_session_report();
        let markdown = usage_markdown(&report);
        assert!(
            markdown.contains("**会话用量 · deepseek-v4.1-flash**"),
            "{markdown}"
        );
        assert!(
            markdown.contains("- **输入**：15,801 · 缓存命中 3,456（21.9%）· 未命中计费 12,345"),
            "{markdown}"
        );
        let v2 = crate::telegram::markdown::to_markdown_v2(&markdown);
        assert!(v2.contains("*输入*"), "{v2}");
        assert!(!v2.contains("**"), "{v2}");
    }

    #[test]
    fn usage_markdown_warns_when_model_is_unpriced() {
        let mut report = sample_session_report();
        report.model_priced = false;
        let text = usage_markdown(&report);
        assert!(
            text.contains(
                "- **注意**：当前模型未配置价格，之后新产生的用量按 $0 计（历史估算按记账时价格保留）"
            ),
            "{text}"
        );
    }

    #[test]
    fn status_markdown_warns_when_pricing_is_missing_or_partial() {
        let report = sample_session_report();
        let mut runtime = sample_runtime_report();
        runtime.pricing_configured = false;
        runtime.current_model_priced = false;
        runtime.unpriced_models = vec!["alpha-model".to_string(), "beta-model".to_string()];

        let text = status_markdown(&runtime, Some(&report));
        assert!(
            text.contains("- **费用**：$0.012345（全局 $1.234567）"),
            "{text}"
        );
        assert!(
            text.contains(
                "- **计费提示**：当前未配置任何模型价格，之后新产生的用量按 $0 计；历史估算费用按记账时价格保留；以下模型的历史用量在记账时未配置价格，已按 $0 记录（实际花费更高）：alpha-model、beta-model"
            ),
            "{text}"
        );
        assert!(
            !text.contains("当前模型 deepseek-v4.1-flash 未配置价格"),
            "global missing pricing must not repeat the current model: {text}"
        );

        let runtime_only = status_markdown(&runtime, None);
        assert!(
            runtime_only.contains("- **估算费用**：$1.234567"),
            "{runtime_only}"
        );
        assert!(runtime_only.contains("以下模型的历史用量在记账时未配置价格"));

        runtime.pricing_configured = true;
        runtime.unpriced_models = vec!["beta-model".to_string()];
        let partial = status_markdown(&runtime, Some(&report));
        assert!(
            partial.contains("以下模型的部分历史用量在记账时未配置价格，已按 $0 记录（实际花费更高；补充价格只影响之后新产生的用量）：beta-model"),
            "{partial}"
        );
    }

    #[test]
    fn status_keeps_stored_cost_and_separates_history_from_current_pricing() {
        let report = sample_session_report();
        let mut runtime = sample_runtime_report();

        // Usage booked while a price was missing stays flagged after a later
        // price is added; stored cost is not hidden.
        runtime.unpriced_models = vec!["historical-model".to_string()];
        runtime.currently_unpriced_models = Vec::new();
        runtime.pricing_configured = true;
        runtime.current_model_priced = true;
        let text = status_markdown(&runtime, Some(&report));
        assert!(
            text.contains("- **费用**：$0.012345（全局 $1.234567）"),
            "{text}"
        );
        assert!(
            text.contains("以下模型的部分历史用量在记账时未配置价格"),
            "{text}"
        );
        assert!(text.contains("historical-model"), "{text}");
        assert!(!text.contains("之后新产生的用量按 $0 计"), "{text}");

        // Pricing removed after priced usage: historical cost stays, warning
        // only promises future usage will be $0.
        runtime.unpriced_models = Vec::new();
        runtime.currently_unpriced_models = vec!["deepseek-v4.1-flash".to_string()];
        runtime.pricing_configured = true;
        runtime.current_model_priced = false;
        let text = status_markdown(&runtime, Some(&report));
        assert!(
            text.contains("- **费用**：$0.012345（全局 $1.234567）"),
            "{text}"
        );
        assert!(
            text.contains("以下模型当前未配置价格，之后新产生的用量按 $0 计：deepseek-v4.1-flash"),
            "{text}"
        );
        assert!(!text.contains("历史用量在记账时未配置价格"), "{text}");
        assert!(!text.contains("不可信"), "{text}");

        // No pricing at all but no historical unpriced usage: stored cost is
        // still shown and only future usage is described as $0.
        runtime.unpriced_models = Vec::new();
        runtime.currently_unpriced_models = Vec::new();
        runtime.pricing_configured = false;
        runtime.current_model_priced = false;
        let text = status_markdown(&runtime, None);
        assert!(text.contains("- **估算费用**：$1.234567"), "{text}");
        assert!(
            text.contains(
                "当前未配置任何模型价格，之后新产生的用量按 $0 计；历史估算费用按记账时价格保留"
            ),
            "{text}"
        );
        assert!(!text.contains("未配置价格，估算按 0 计"), "{text}");
    }

    #[test]
    fn status_mentions_unpriced_current_models_without_duplicates() {
        let mut report = sample_session_report();
        report.session.model = "session-model".to_string();
        report.model_priced = false;
        let mut runtime = sample_runtime_report();
        runtime.pricing_configured = true;
        runtime.current_model_priced = false;
        runtime.currently_unpriced_models = Vec::new();

        let text = status_markdown(&runtime, Some(&report));
        assert!(
            text.contains(
                "当前模型 deepseek-v4.1-flash、session-model 未配置价格，之后新产生的用量按 $0 计"
            ),
            "{text}"
        );

        // The session model already used and listed is not repeated.
        runtime.currently_unpriced_models = vec!["session-model".to_string()];
        let text = status_markdown(&runtime, Some(&report));
        assert!(text.contains("以下模型当前未配置价格"), "{text}");
        assert!(
            text.contains("当前模型 deepseek-v4.1-flash 未配置价格"),
            "{text}"
        );
        assert!(!text.contains("、session-model 未配置价格"), "{text}");
    }

    #[test]
    fn status_markdown_without_session_shows_global_usage() {
        let runtime = sample_runtime_report();
        let text = status_markdown(&runtime, None);
        assert!(
            text.contains(
                "- **用量**：输入 100,000 · 输出 20,000 · 合计 120,000 · 缓存命中 30,000 · 思考 5,000"
            ),
            "{text}"
        );
        assert!(text.contains("- **估算费用**：$1.234567"), "{text}");
        assert!(!text.contains("计费提示"), "{text}");
    }

    #[test]
    fn status_markdown_reports_session_and_runtime() {
        let report = sample_session_report();
        let runtime = sample_runtime_report();
        let text = status_markdown(&runtime, Some(&report));
        assert!(text.contains("- **会话**：ab12cd34 · 我的会话"), "{text}");
        assert!(
            text.contains("- **模型**：deepseek-v4.1-flash · 推理 high（会话）"),
            "{text}"
        );
        assert!(
            text.contains("- **上下文**：128,000 · 压缩阈值 50% · 保留最近 20 条"),
            "{text}"
        );
        assert!(
            text.contains("- **当前占用**：~45,678 / 128,000（35.7%）"),
            "{text}"
        );
        assert!(
            text.contains("- **用量**：输入 15,801 · 输出 1,234 · 合计 17,035"),
            "{text}"
        );
        assert!(text.contains("- **状态**：空闲 · 队列 0"), "{text}");
        assert!(
            text.contains("- **费用**：$0.012345（全局 $1.234567）"),
            "{text}"
        );
        assert!(text.contains("- **工作区**：/ws"), "{text}");
        assert!(text.contains("- **创建**："), "{text}");
        assert!(
            text.contains("- **Telegram**：已启用 · 正常 · 白名单 12345"),
            "{text}"
        );
        assert!(text.contains("- **更新**：未检查"), "{text}");
    }

    #[test]
    fn status_markdown_shows_recovery_guidance_when_paused() {
        let mut report = sample_session_report();
        report.session.queue_paused = true;
        let runtime = sample_runtime_report();
        let text = status_markdown(&runtime, Some(&report));
        assert!(
            text.contains("- **状态**：空闲 · 队列 0 · 队列已暂停"),
            "{text}"
        );
        assert!(text.contains("/retry"), "{text}");
        assert!(text.contains("/discard"), "{text}");
        assert!(text.contains("/queue clear"), "{text}");
    }

    #[test]
    fn status_markdown_without_session_shows_runtime_only() {
        let runtime = sample_runtime_report();
        let text = status_markdown(&runtime, None);
        assert!(text.contains("- **会话**：无"), "{text}");
        assert!(
            text.contains("- **模型**：deepseek-v4.1-flash · 推理 medium（全局）"),
            "{text}"
        );
        assert!(!text.contains("当前占用"), "{text}");
    }

    #[test]
    fn status_and_usage_markdown_show_review_state() {
        let mut report = sample_session_report();
        report.review_running = true;
        report.review_last_summary = Some("[自审] 记忆 +1 条".to_string());
        let runtime = sample_runtime_report();

        let status = status_markdown(&runtime, Some(&report));
        assert!(status.contains("空闲 · 队列 0 · 自审中"), "{status}");
        assert!(
            status.contains("- **最近自审**：[自审] 记忆 +1 条"),
            "{status}"
        );

        let usage = usage_markdown(&report);
        assert!(
            usage.contains("- **自审**：运行中（token 已计入合计）"),
            "{usage}"
        );
        assert!(
            usage.contains("- **最近自审**：[自审] 记忆 +1 条"),
            "{usage}"
        );
    }

    #[test]
    fn usage_and_status_markdown_include_subagent_spend() {
        let mut report = sample_session_report();
        report.subagent_usage = UsageTotals {
            prompt_tokens: 2_000,
            completion_tokens: 500,
            total_tokens: 2_500,
            cached_tokens: 1_000,
            reasoning_tokens: 100,
            estimated_cost_usd: 0.5,
        };

        let usage = usage_markdown(&report);
        assert!(usage.contains("- **合计**：19,535"), "{usage}");
        assert!(usage.contains("- **估算费用**：$0.512345"), "{usage}");
        assert!(
            usage.contains("- **子代理**：2,500 tokens · $0.500000（已计入合计）"),
            "{usage}"
        );

        let runtime = sample_runtime_report();
        let status = status_markdown(&runtime, Some(&report));
        assert!(
            status.contains("- **用量**：输入 17,801 · 输出 1,734 · 合计 19,535"),
            "{status}"
        );
        assert!(
            status.contains("- **费用**：$0.512345（全局 $1.234567）"),
            "{status}"
        );
    }

    #[test]
    fn reports_round_trip_through_json() {
        let session = sample_session_report();
        let value = serde_json::to_value(&session).unwrap();
        let decoded: SessionReport = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), value);

        let runtime = sample_runtime_report();
        let value = serde_json::to_value(&runtime).unwrap();
        let decoded: RuntimeReport = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), value);
    }

    #[test]
    fn helpers_format_numbers_and_dates() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(percent(3_456, 15_801), "21.9%");
        assert_eq!(percent(0, 0), "—");
        assert_eq!(stamp("not-a-date"), "not-a-date");
    }
}
