//! Settings snapshot/update and runtime diagnostics for the WebUI.
//!
//! The settings editor is schema-driven: `FIELDS` is the single catalog of
//! every leaf in `Config` (a coverage test asserts nothing is missing) with
//! labels, grouping, types, options, env-var overrides and numeric bounds.
//! Updates carry typed JSON values addressed by dot-path; the backend applies
//! them to a serialized config, deserializes it back into `Config`, validates
//! it the same way startup does, and only then writes `config.json`.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::config::Config;
use crate::daemon::AppState;
use crate::paths::PishPaths;
use crate::usage::ModelPrice;
use crate::webui::protocol::{
    RuntimeLogsResult, RuntimeStatus, RuntimeUsageSummary, ServiceStatusInfo, SettingsField,
    SettingsFieldKind, SettingsGroup, SettingsPricingEntry, SettingsSnapshot, UpdateStatusInfo,
    UsageBreakdownInfo, UsageInfo, UsageTotalsInfo,
};

struct GroupSpec {
    id: &'static str,
    title: &'static str,
    description: &'static str,
}

const GROUPS: &[GroupSpec] = &[
    GroupSpec {
        id: "general",
        title: "工作区与预设",
        description: "默认人格预设与工作区目录。",
    },
    GroupSpec {
        id: "model",
        title: "模型配置",
        description: "API 凭据、默认模型、思考强度、上下文参数与辅助模型。",
    },
    GroupSpec {
        id: "context",
        title: "回合与缓存",
        description: "单回合限制、回合/工具超时、排队上限与内存缓存预算。",
    },
    GroupSpec {
        id: "compression",
        title: "压缩与重试",
        description: "上下文自动压缩阈值、保留消息数与空响应/截断重试。",
    },
    GroupSpec {
        id: "vision",
        title: "视觉与图片",
        description: "图片在模型上下文中的重放策略。",
    },
    GroupSpec {
        id: "telegram",
        title: "Telegram 通道",
        description: "Bot 凭据、允许的用户与 Telegram 渲染行为。",
    },
    GroupSpec {
        id: "webui",
        title: "WebUI",
        description: "WebUI 开关、监听地址、端口与登录 Token；变更需要重启 daemon。",
    },
    GroupSpec {
        id: "cron",
        title: "定时任务",
        description: "调度器补跑、重试、保留策略与默认时区；另有环境变量 PISH_CRON_TIMEOUT 控制 Agent 运行空闲超时（无配置文件对应项）。",
    },
    GroupSpec {
        id: "memory",
        title: "记忆",
        description: "记忆复盘节奏、自动召回缓存与重排门槛、embedding 与重排序端点。",
    },
    GroupSpec {
        id: "skills",
        title: "技能",
        description: "技能索引预算、自动全文加载与沉淀复盘节奏。",
    },
    GroupSpec {
        id: "review",
        title: "后台自审",
        description: "记忆复盘与技能沉淀共用的后台任务设置。",
    },
    GroupSpec {
        id: "delegation",
        title: "子代理",
        description: "delegate_task 的并发、任务数与超时限制。",
    },
    GroupSpec {
        id: "pricing",
        title: "模型计费",
        description: "按精确模型名配置每百万 token 价格（美元），用于会话与子代理成本估算；未配置的模型按 0 计费。",
    },
    GroupSpec {
        id: "update",
        title: "更新与维护",
        description: "自动更新所用的 GitHub 仓库。",
    },
];

struct FieldSpec {
    key: &'static str,
    group: &'static str,
    label: &'static str,
    description: &'static str,
    kind: SettingsFieldKind,
    options: &'static [&'static str],
    nullable: bool,
    env_vars: &'static [&'static str],
    min: Option<f64>,
    max: Option<f64>,
}

macro_rules! field {
    ($kind:ident, $key:literal, $group:literal, $label:literal, $desc:literal) => {
        FieldSpec {
            kind: SettingsFieldKind::$kind,
            key: $key,
            group: $group,
            label: $label,
            description: $desc,
            options: &[],
            nullable: false,
            env_vars: &[],
            min: None,
            max: None,
        }
    };
    ($kind:ident, $key:literal, $group:literal, $label:literal, $desc:literal, $($name:ident = $value:expr),+ $(,)?) => {{
        let mut spec = field!($kind, $key, $group, $label, $desc);
        $(spec.$name = $value;)+
        spec
    }};
}

const REASONING_OPTIONS: &[&str] = &[
    "auto", "none", "minimal", "low", "medium", "high", "xhigh", "max",
];

const FIELDS: &[FieldSpec] = &[
    // ---- model ----
    field!(
        Text,
        "api_base",
        "model",
        "API Base URL",
        "OpenAI 兼容接口地址。",
        env_vars = &["PISH_API_BASE"]
    ),
    field!(
        Secret,
        "api_key",
        "model",
        "API Key",
        "留空保持不变；也可用 PISH_API_KEY 覆盖。",
        env_vars = &["PISH_API_KEY"]
    ),
    field!(
        Text,
        "model",
        "model",
        "默认模型",
        "新建会话使用的模型；列表从提供商 /models 刷新，会话内可单独切换。",
        env_vars = &["PISH_MODEL"]
    ),
    field!(
        Select,
        "reasoning_effort",
        "model",
        "默认思考强度",
        "新会话默认值；auto 表示不发送 reasoning_effort（沿用服务商默认，不等于关闭思考，关闭请选 none）。",
        nullable = true,
        options = REASONING_OPTIONS,
        env_vars = &["PISH_REASONING_EFFORT"]
    ),
    field!(
        Text,
        "preset",
        "general",
        "人格预设",
        "~/.pish/presets/<name>.json；留空则不注入人格预设。"
    ),
    field!(
        Text,
        "workspace",
        "general",
        "工作区目录",
        "相对路径按 PISH_HOME 解析；保存时会写入解析后的绝对路径。",
        env_vars = &["PISH_WORKSPACE"]
    ),
    field!(
        Text,
        "vision_model",
        "model",
        "视觉模型",
        "view_image 工具使用的模型；留空则把图片附加到主会话。",
        nullable = true,
        env_vars = &["PISH_VISION_MODEL"]
    ),
    field!(
        Int,
        "turn_inactivity_timeout_seconds",
        "context",
        "回合空闲超时（秒）",
        "超过该时间没有服务商活动则取消回合；0 表示关闭。",
        min = Some(0.0),
        env_vars = &["PISH_TURN_INACTIVITY_TIMEOUT"]
    ),
    field!(
        Int,
        "clarify_timeout_seconds",
        "context",
        "Clarify 超时（秒）",
        "clarify 工具等待用户回答的时限；有效范围 30-1800 秒。",
        min = Some(30.0),
        max = Some(1800.0),
        env_vars = &["PISH_CLARIFY_TIMEOUT_SECONDS"]
    ),
    // ---- context ----
    field!(
        Int,
        "context_window",
        "model",
        "上下文窗口（tokens）",
        "用于计算压缩阈值；必须大于 0。",
        min = Some(1.0),
        env_vars = &["PISH_CONTEXT_WINDOW"]
    ),
    field!(
        Int,
        "max_output_tokens",
        "model",
        "最大输出 tokens",
        "计算压缩阈值时为输出预留的 token 数；留空表示不预留。",
        nullable = true,
        min = Some(1.0),
        env_vars = &["PISH_MAX_OUTPUT_TOKENS"]
    ),
    field!(
        Int,
        "max_turn_iterations",
        "context",
        "单回合最大模型轮次",
        "必须大于 0；到达上限后回合结束。",
        min = Some(1.0),
        env_vars = &["PISH_MAX_TURN_ITERATIONS"]
    ),
    field!(
        Int,
        "max_queued_prompts",
        "context",
        "会话最大排队数",
        "必须大于 0；排队中的用户消息上限。",
        min = Some(1.0),
        env_vars = &["PISH_MAX_QUEUED_PROMPTS"]
    ),
    field!(
        Int,
        "max_cached_sessions",
        "context",
        "内存缓存会话数",
        "0 表示不限制；仅淘汰空闲且未被其他调用方持有的会话。",
        min = Some(0.0)
    ),
    field!(
        Int,
        "max_cached_session_bytes",
        "context",
        "内存缓存字节上限",
        "缓存历史与解码后重放图片的近似预算；0 表示不限制。",
        min = Some(0.0)
    ),
    // ---- compression ----
    field!(
        Float,
        "compression_threshold",
        "compression",
        "压缩阈值（0.05-0.95）",
        "上下文占用达到该比例时触发自动压缩。",
        min = Some(0.05),
        max = Some(0.95),
        env_vars = &["PISH_COMPRESSION_THRESHOLD"]
    ),
    field!(
        Int,
        "compression_keep_last_messages",
        "compression",
        "压缩保留最近消息数",
        "压缩时始终原样保留的最近消息数量；必须大于 0。",
        min = Some(1.0),
        env_vars = &["PISH_COMPRESSION_KEEP_LAST_MESSAGES"]
    ),
    field!(
        Int,
        "compression_timeout_seconds",
        "compression",
        "压缩超时（秒）",
        "单次自动/手动压缩的时限；0 表示不限制。",
        min = Some(0.0),
        env_vars = &["PISH_COMPRESSION_TIMEOUT_SECONDS"]
    ),
    field!(
        Text,
        "compression_model",
        "model",
        "摘要模型",
        "用于生成上下文的摘要；留空复用会话模型。",
        nullable = true,
        env_vars = &["PISH_COMPRESSION_MODEL"]
    ),
    field!(
        Int,
        "max_compression_attempts",
        "compression",
        "单次压缩最大尝试",
        "一次压缩事件允许的摘要尝试次数。",
        min = Some(0.0),
        env_vars = &["PISH_MAX_COMPRESSION_ATTEMPTS"]
    ),
    field!(
        Int,
        "empty_response_retries",
        "compression",
        "空响应重试次数",
        "模型返回空内容时的额外尝试次数。",
        min = Some(0.0),
        env_vars = &["PISH_EMPTY_RESPONSE_RETRIES"]
    ),
    field!(
        Int,
        "truncation_retries",
        "compression",
        "截断重试次数",
        "响应被 max_tokens 截断时的额外尝试次数。",
        min = Some(0.0),
        env_vars = &["PISH_TRUNCATION_RETRIES"]
    ),
    // ---- vision ----
    field!(
        Int,
        "vision.replay_recent_images",
        "vision",
        "重放最近图片数",
        "最近 N 张图片以像素重新发送给模型，更早的图片保留为文本占位符；0 表示全部只发占位符。",
        min = Some(0.0)
    ),
    // ---- telegram ----
    field!(
        Secret,
        "telegram.bot_token",
        "telegram",
        "Bot Token",
        "留空保持不变；也可用 PISH_TELEGRAM_TOKEN 覆盖。",
        env_vars = &["PISH_TELEGRAM_TOKEN"]
    ),
    field!(
        Int,
        "telegram.allowed_user_id",
        "telegram",
        "允许的 Telegram 用户 ID",
        "只服务该用户；留空表示不限制（建议配置后重启）。",
        nullable = true,
        min = Some(1.0),
        env_vars = &["PISH_TELEGRAM_USER_ID"]
    ),
    field!(
        Bool,
        "telegram.rich_messages",
        "telegram",
        "启用 Telegram 富消息",
        "表格、任务列表、折叠块与数学块按 Bot API 富消息发送。"
    ),
    field!(
        Bool,
        "telegram.allow_cjk_rich_messages",
        "telegram",
        "CJK 文本也使用富消息",
        "部分 Telegram 桌面端中文富消息会字形重叠，默认关闭。"
    ),
    field!(
        Bool,
        "telegram.reactions",
        "telegram",
        "使用 Telegram 表情回应",
        "接收 👀、完成 👍、失败 👎，打断时清除。"
    ),
    field!(
        Int,
        "telegram.album_debounce_ms",
        "telegram",
        "相册聚合等待（毫秒）",
        "0 表示每张图片单独成回合；上限 10000 毫秒。",
        min = Some(0.0),
        max = Some(10_000.0)
    ),
    // ---- webui ----
    field!(
        Bool,
        "webui.enabled",
        "webui",
        "启用 WebUI",
        "重启后生效；关闭后将无法再通过 WebUI 访问，需要用 CLI 或重新编辑配置开启。"
    ),
    field!(
        Text,
        "webui.host",
        "webui",
        "监听地址",
        "默认 127.0.0.1；非回环地址对外暴露时请确保 token 与网络环境安全。",
        env_vars = &["PISH_WEBUI_HOST"]
    ),
    field!(
        Int,
        "webui.port",
        "webui",
        "监听端口",
        "默认 8787；范围 1-65535。",
        min = Some(1.0),
        max = Some(65535.0),
        env_vars = &["PISH_WEBUI_PORT"]
    ),
    field!(
        Secret,
        "webui.token",
        "webui",
        "登录 Token",
        "留空表示使用 PISH_WEBUI_TOKEN 或生成的 $PISH_HOME/webui.token 文件；轮换 Token 会使旧登录会话失效。",
        env_vars = &["PISH_WEBUI_TOKEN"]
    ),
    // ---- cron ----
    field!(
        Bool,
        "cron.catch_up_missed",
        "cron",
        "补跑停机期间错过的任务",
        "周期任务在停机后启动时补跑一次，而不是只记为 missed。"
    ),
    field!(
        Bool,
        "cron.retry_unreachable",
        "cron",
        "重试未触达模型的任务",
        "服务商不可达或数据库忙碌导致未触达模型时重试。"
    ),
    field!(
        Bool,
        "cron.preflight",
        "cron",
        "运行前校验任务配置",
        "每次运行前校验任务配置。"
    ),
    field!(
        Bool,
        "cron.wrap_response",
        "cron",
        "包装定时任务投递内容",
        "投递内容带定时任务头尾信息。"
    ),
    field!(
        Int,
        "cron.max_parallel_jobs",
        "cron",
        "最大并行定时任务数",
        "留空或 0 表示不限制；也可用 PISH_CRON_MAX_PARALLEL 覆盖。",
        nullable = true,
        min = Some(0.0),
        env_vars = &["PISH_CRON_MAX_PARALLEL"]
    ),
    field!(
        Int,
        "cron.output_retention",
        "cron",
        "保留输出文件数",
        "每个任务保留的输出文档数；0 表示全部保留。",
        min = Some(0.0)
    ),
    field!(
        Int,
        "cron.session_retention",
        "cron",
        "保留定时任务会话数",
        "旧会话及其 shell/attachments 目录会被清理；0 表示全部保留。",
        min = Some(0.0)
    ),
    field!(
        Int,
        "cron.script_timeout_seconds",
        "cron",
        "脚本/监控执行超时（秒）",
        "0 表示不限制；也可用 PISH_CRON_SCRIPT_TIMEOUT 覆盖。",
        min = Some(0.0),
        env_vars = &["PISH_CRON_SCRIPT_TIMEOUT"]
    ),
    field!(
        Float,
        "cron.failure_repeat_alert_hours",
        "cron",
        "持续失败重复告警间隔（小时）",
        "0 表示关闭重复告警。",
        min = Some(0.0),
        max = Some(crate::config::MAX_FAILURE_REPEAT_ALERT_HOURS)
    ),
    field!(
        Int,
        "cron.failure_nudge_threshold",
        "cron",
        "连续失败提醒阈值",
        "连续失败达到该次数后追加复盘提醒；0 表示关闭。",
        min = Some(0.0)
    ),
    field!(
        Text,
        "cron.timezone",
        "cron",
        "默认时区",
        "IANA 时区名（如 Asia/Shanghai）；留空使用系统本地时区。",
        nullable = true
    ),
    // ---- memory ----
    field!(
        Int,
        "memory.nudge_interval",
        "memory",
        "记忆复盘间隔（回合）",
        "每 N 个完成的用户回合触发一次记忆复盘；0 关闭。",
        min = Some(0.0)
    ),
    field!(
        Int,
        "memory.recall_interval",
        "memory",
        "自动召回刷新间隔（回合）",
        "0 关闭自动召回（默认 0）；大于 0 时首次非寒暄用户消息自动召回，之后每 N 个用户回合刷新一次并复用缓存。",
        min = Some(0.0),
        max = Some(10_000.0)
    ),
    field!(
        Float,
        "memory.recall_min_rerank_score",
        "memory",
        "自动召回最低重排分数",
        "启用 rerank 且调用成功时，低于该分数的候选不会自动注入；0 关闭阈值。范围 0-1。",
        min = Some(0.0),
        max = Some(1.0)
    ),
    field!(
        Text,
        "memory.embedding.api_base",
        "memory",
        "Embedding API Base URL",
        "完整 POST 地址（OpenAI 兼容 /embeddings 接口，如 https://host/v1/embeddings，不会自动补路径）；需同时填写 api_key 和模型才会启用语义召回，否则只用关键词检索。"
    ),
    field!(
        Secret,
        "memory.embedding.api_key",
        "memory",
        "Embedding API Key",
        "留空表示不启用语义检索；保存后不回显。"
    ),
    field!(
        Text,
        "memory.embedding.model",
        "memory",
        "Embedding 模型",
        "记忆库向量检索使用的模型名；留空则仅用 FTS 关键词检索。"
    ),
    field!(
        Int,
        "memory.embedding.dimensions",
        "memory",
        "Embedding 向量维度",
        "请求时携带 dimensions 并校验返回向量长度；留空由模型决定，模型切换维度会自动重嵌。范围 1-16384。",
        nullable = true,
        min = Some(1.0),
        max = Some(16_384.0)
    ),
    field!(
        Text,
        "memory.rerank.api_base",
        "memory",
        "Rerank API Base URL",
        "完整 POST 地址（如 https://host/v1/reranks，不会自动补路径）；响应兼容 Cohere/Jina 风格的 results/data 数组（项含 index 与 relevance_score 或 score）；三项齐全才启用重排序。"
    ),
    field!(
        Secret,
        "memory.rerank.api_key",
        "memory",
        "Rerank API Key",
        "留空表示不启用重排序；保存后不回显。"
    ),
    field!(
        Text,
        "memory.rerank.model",
        "memory",
        "Rerank 模型",
        "重排序使用的模型名；留空则只按关键词+向量融合排序。"
    ),
    // ---- skills ----
    field!(
        Int,
        "skills.index_desc_limit",
        "skills",
        "技能索引描述上限（字符）",
        "范围 60-1024。",
        min = Some(60.0),
        max = Some(1024.0)
    ),
    field!(
        Int,
        "skills.creation_nudge_interval",
        "skills",
        "技能沉淀复盘间隔（工具迭代）",
        "每 N 次工具迭代触发一次技能复盘；0 关闭。",
        min = Some(0.0)
    ),
    field!(
        List,
        "skills.auto_load",
        "skills",
        "自动全文加载的技能",
        "启用 skills 工具集的会话会在启动时全文注入这些技能；填写技能名列表。"
    ),
    // ---- review ----
    field!(
        Bool,
        "review.enabled",
        "review",
        "启用后台自审",
        "关闭后记忆复盘与技能沉淀都不再自动进行。"
    ),
    field!(
        Int,
        "review.max_seconds",
        "review",
        "后台自审时限（秒）",
        "单次后台自审的总时限；0 表示不限制。",
        min = Some(0.0)
    ),
    // ---- delegation ----
    field!(
        Bool,
        "delegation.enabled",
        "delegation",
        "启用子代理",
        "关闭后 delegate_task 会直接报错。",
        env_vars = &["PISH_DELEGATION_ENABLED"]
    ),
    field!(
        Int,
        "delegation.max_concurrent_children",
        "delegation",
        "最大并发子代理数",
        "同时运行的子代理数量上限；范围 1-32。",
        min = Some(1.0),
        max = Some(32.0),
        env_vars = &["PISH_DELEGATION_MAX_CHILDREN"]
    ),
    field!(
        Int,
        "delegation.max_tasks",
        "delegation",
        "单次最大子任务数",
        "一次 delegate_task 最多派发的任务数；范围 1-32。",
        min = Some(1.0),
        max = Some(32.0),
        env_vars = &["PISH_DELEGATION_MAX_TASKS"]
    ),
    field!(
        Int,
        "delegation.max_iterations",
        "delegation",
        "子代理最大模型轮次",
        "每个子代理回合的模型往返上限；必须大于 0。",
        min = Some(1.0),
        env_vars = &["PISH_DELEGATION_MAX_ITERATIONS"]
    ),
    field!(
        Int,
        "delegation.max_summary_chars",
        "delegation",
        "回传摘要字符上限",
        "回传父对话的 summary 字符上限（会按父上下文预算收紧）；最小 2000。",
        min = Some(2000.0),
        env_vars = &["PISH_DELEGATION_MAX_SUMMARY_CHARS"]
    ),
    field!(
        Int,
        "delegation.child_timeout_seconds",
        "delegation",
        "子代理空闲超时（秒）",
        "0 表示沿用全局 turn_inactivity_timeout_seconds。",
        min = Some(0.0),
        env_vars = &["PISH_DELEGATION_CHILD_TIMEOUT"]
    ),
    // ---- pricing ----
    field!(
        Pricing,
        "pricing",
        "pricing",
        "模型计费",
        "当前模型每百万 token 的美元单价（输入、输出、缓存读取）；未配置按 0 计费。"
    ),
    // ---- update ----
    field!(
        Text,
        "update_repo",
        "update",
        "更新仓库",
        "GitHub 的 owner/name；留空表示禁用自动更新。",
        nullable = true,
        env_vars = &["PISH_UPDATE_REPO"]
    ),
];

#[cfg(test)]
pub(crate) fn editable_keys() -> Vec<&'static str> {
    FIELDS.iter().map(|spec| spec.key).collect()
}

fn env_is_set(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|value| !value.trim().is_empty())
}

fn json_pointer(key: &str) -> String {
    let mut pointer = String::new();
    for segment in key.split('.') {
        pointer.push('/');
        pointer.push_str(segment);
    }
    pointer
}

fn display_from_value(kind: SettingsFieldKind, key: &str, value: Option<&Value>) -> String {
    match kind {
        SettingsFieldKind::Bool => value
            .and_then(Value::as_bool)
            .map(|flag| flag.to_string())
            .unwrap_or_default(),
        SettingsFieldKind::Int => value
            .and_then(Value::as_u64)
            .map(|number| number.to_string())
            .unwrap_or_default(),
        SettingsFieldKind::Float => value
            .and_then(Value::as_f64)
            .map(|number| number.to_string())
            .unwrap_or_default(),
        SettingsFieldKind::List => value
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default(),
        SettingsFieldKind::Select if key == "reasoning_effort" => {
            match value.and_then(Value::as_str) {
                None | Some("auto") => "auto".to_string(),
                Some(other) => other.to_string(),
            }
        }
        SettingsFieldKind::Text
        | SettingsFieldKind::Textarea
        | SettingsFieldKind::Secret
        | SettingsFieldKind::Select => value
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        SettingsFieldKind::Pricing => String::new(),
    }
}

fn pricing_entries(
    pricing: &std::collections::HashMap<String, ModelPrice>,
) -> Vec<SettingsPricingEntry> {
    let mut entries = pricing
        .iter()
        .map(|(model, price)| SettingsPricingEntry {
            model: model.clone(),
            input_per_million: price.input_per_million.to_string(),
            output_per_million: price.output_per_million.to_string(),
            cached_input_per_million: price.cached_input_per_million.to_string(),
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left.model.cmp(&right.model));
    entries
}

fn build_fields(
    raw: &Config,
    raw_root: &Value,
    default_root: &Value,
) -> Result<Vec<SettingsField>> {
    let mut fields = Vec::with_capacity(FIELDS.len());
    for spec in FIELDS {
        let is_secret = matches!(spec.kind, SettingsFieldKind::Secret);
        let raw_json = raw_root.pointer(&json_pointer(spec.key));
        let default_json = default_root.pointer(&json_pointer(spec.key));
        let configured = match spec.kind {
            SettingsFieldKind::Secret => raw_json
                .and_then(Value::as_str)
                .is_some_and(|value| !value.trim().is_empty()),
            SettingsFieldKind::Pricing => !raw.pricing.is_empty(),
            _ => true,
        };
        let entries = if spec.kind == SettingsFieldKind::Pricing {
            pricing_entries(&raw.pricing)
        } else {
            Vec::new()
        };
        let value = if is_secret {
            String::new()
        } else {
            display_from_value(spec.kind, spec.key, raw_json)
        };
        let default_value = if is_secret || spec.kind == SettingsFieldKind::Pricing {
            None
        } else {
            Some(display_from_value(spec.kind, spec.key, default_json))
        };
        fields.push(SettingsField {
            key: spec.key.to_string(),
            group: spec.group.to_string(),
            label: spec.label.to_string(),
            description: spec.description.to_string(),
            kind: spec.kind,
            value,
            default_value,
            options: spec
                .options
                .iter()
                .map(|option| (*option).to_string())
                .collect(),
            nullable: spec.nullable,
            secret: is_secret,
            configured,
            env_vars: spec
                .env_vars
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            env_overridden: spec.env_vars.iter().any(|name| env_is_set(name)),
            entries,
            min: spec.min,
            max: spec.max,
            restart_required: true,
        });
    }
    Ok(fields)
}

/// Whether the config on disk differs from the running daemon snapshot.
pub(crate) fn restart_required(paths: &PishPaths, running: &Config) -> bool {
    match Config::load(paths) {
        Ok(disk) => {
            let disk = serde_json::to_value(&disk).ok();
            let running = serde_json::to_value(running).ok();
            disk != running
        }
        Err(_) => true,
    }
}

/// Collect dotted paths of keys in the on-disk config that are absent from
/// the current `Config` schema. Unknown keys are reported at their topmost
/// unknown segment; map-valued schema nodes (the default object is empty,
/// such as `pricing`) are opaque so user-defined entries are never flagged.
fn collect_unused_keys(value: &Value, schema: &Value, prefix: &str, out: &mut Vec<String>) {
    let (Value::Object(map), Value::Object(schema_map)) = (value, schema) else {
        return;
    };
    for (key, child) in map {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match schema_map.get(key) {
            None => out.push(path),
            Some(schema_child) => {
                if let Value::Object(schema_fields) = schema_child
                    && !schema_fields.is_empty()
                    && child.is_object()
                {
                    collect_unused_keys(child, schema_child, &path, out);
                }
            }
        }
    }
}

fn prune_unused_keys(root: &mut Value, schema: &Value) {
    let (Value::Object(map), Value::Object(schema_map)) = (root, schema) else {
        return;
    };
    map.retain(|key, child| {
        let Some(schema_child) = schema_map.get(key) else {
            return false;
        };
        if let (Value::Object(_), Value::Object(schema_fields)) = (&*child, schema_child)
            && !schema_fields.is_empty()
        {
            prune_unused_keys(child, schema_child);
        }
        true
    });
}

pub(crate) fn snapshot(paths: &PishPaths, running: &Config) -> Result<SettingsSnapshot> {
    let raw = Config::load_raw(paths)?;
    let raw_root = serde_json::to_value(&raw)?;
    let disk_text = std::fs::read_to_string(&paths.config)
        .with_context(|| format!("未找到配置文件 {}", paths.config.display()))?;
    let disk_root: Value = serde_json::from_str(&disk_text)
        .with_context(|| format!("解析配置文件失败: {}", paths.config.display()))?;
    let default_root = serde_json::to_value(Config::default())?;
    let mut unused_keys = Vec::new();
    collect_unused_keys(&disk_root, &default_root, "", &mut unused_keys);
    unused_keys.sort();
    Ok(SettingsSnapshot {
        groups: GROUPS
            .iter()
            .map(|group| SettingsGroup {
                id: group.id.to_string(),
                title: group.title.to_string(),
                description: group.description.to_string(),
            })
            .collect(),
        fields: build_fields(&raw, &raw_root, &default_root)?,
        config_path: paths.config.display().to_string(),
        restart_required: restart_required(paths, running),
        unused_keys,
    })
}

pub(crate) enum SettingsError {
    Invalid(String),
    Internal(anyhow::Error),
}

static SETTINGS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn format_bound(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

fn check_numeric(spec: &FieldSpec, number: f64) -> Result<(), String> {
    if !number.is_finite() {
        return Err(format!("{} 必须是有限数字", spec.key));
    }
    if let Some(min) = spec.min
        && number < min
    {
        return Err(match spec.max {
            Some(max) => format!(
                "{} 取值范围为 {} 到 {}，收到 {number}",
                spec.key,
                format_bound(min),
                format_bound(max)
            ),
            None => format!("{} 不能小于 {}，收到 {number}", spec.key, format_bound(min)),
        });
    }
    if let Some(max) = spec.max
        && number > max
    {
        return Err(format!(
            "{} 不能大于 {}，收到 {number}",
            spec.key,
            format_bound(max)
        ));
    }
    Ok(())
}

fn normalize_pricing(value: Value) -> Result<Value, String> {
    let Value::Object(map) = value else {
        return Err(
            "pricing 必须是 {模型名: {input_per_million, output_per_million, cached_input_per_million}} 对象"
                .to_string(),
        );
    };
    let mut normalized = serde_json::Map::new();
    for (model, entry) in map {
        let model = model.trim();
        if model.is_empty() {
            return Err("pricing 的模型名不能为空".to_string());
        }
        if normalized.contains_key(model) {
            return Err(format!("pricing 中模型名重复: {model}"));
        }
        let Value::Object(fields) = entry else {
            return Err(format!("pricing.{model} 必须是价格对象"));
        };
        let mut priced = serde_json::Map::new();
        for field in [
            "input_per_million",
            "output_per_million",
            "cached_input_per_million",
        ] {
            let raw = fields
                .get(field)
                .cloned()
                .unwrap_or_else(|| Value::from(0.0));
            let Some(number) = raw.as_f64() else {
                return Err(format!("pricing.{model}.{field} 必须是数字"));
            };
            if !number.is_finite() || number < 0.0 {
                return Err(format!("pricing.{model}.{field} 必须是非负数字"));
            }
            priced.insert(field.to_string(), Value::from(number));
        }
        normalized.insert(model.to_string(), Value::Object(priced));
    }
    Ok(Value::Object(normalized))
}

fn normalize_change_value(spec: &FieldSpec, value: Value) -> Result<Value, String> {
    if spec.key == "cron.timezone" {
        return match value {
            Value::Null => Ok(Value::Null),
            Value::String(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    Ok(Value::Null)
                } else {
                    trimmed.parse::<chrono_tz::Tz>().map_err(|_| {
                        format!(
                            "cron.timezone 必须是 IANA 时区名（例如 Asia/Shanghai），收到 {text}"
                        )
                    })?;
                    Ok(Value::String(trimmed.to_string()))
                }
            }
            other => Err(format!("cron.timezone 需要字符串，收到 {other}")),
        };
    }
    if value.is_null() {
        return if spec.nullable {
            Ok(Value::Null)
        } else {
            Err(format!("{} 不能为空", spec.key))
        };
    }
    match spec.kind {
        SettingsFieldKind::Text | SettingsFieldKind::Textarea | SettingsFieldKind::Secret => {
            match value {
                Value::String(text) => Ok(Value::String(text)),
                other => Err(format!("{} 需要字符串，收到 {other}", spec.key)),
            }
        }
        SettingsFieldKind::Select => {
            let Value::String(text) = value else {
                return Err(format!("{} 需要字符串选项", spec.key));
            };
            if spec.key == "reasoning_effort" && text == "auto" {
                return Ok(Value::Null);
            }
            if !spec.options.is_empty() && !spec.options.contains(&text.as_str()) {
                return Err(format!(
                    "{} 只能取 {}，收到 {text}",
                    spec.key,
                    spec.options.join("/")
                ));
            }
            Ok(Value::String(text))
        }
        SettingsFieldKind::Bool => match value {
            Value::Bool(flag) => Ok(Value::Bool(flag)),
            other => Err(format!("{} 需要布尔值，收到 {other}", spec.key)),
        },
        SettingsFieldKind::Int => {
            let Some(number) = value.as_u64() else {
                return Err(format!("{} 需要非负整数，收到 {value}", spec.key));
            };
            check_numeric(spec, number as f64)?;
            Ok(value)
        }
        SettingsFieldKind::Float => {
            let Some(number) = value.as_f64() else {
                return Err(format!("{} 需要数字，收到 {value}", spec.key));
            };
            check_numeric(spec, number)?;
            Ok(value)
        }
        SettingsFieldKind::List => {
            let Value::Array(items) = value else {
                return Err(format!("{} 需要字符串列表", spec.key));
            };
            let mut list = Vec::new();
            for item in items {
                let Value::String(text) = item else {
                    return Err(format!("{} 的列表项必须是字符串", spec.key));
                };
                let trimmed = text.trim();
                if !trimmed.is_empty() && !list.iter().any(|existing| existing == trimmed) {
                    list.push(trimmed.to_string());
                }
            }
            Ok(Value::Array(list.into_iter().map(Value::String).collect()))
        }
        SettingsFieldKind::Pricing => normalize_pricing(value),
    }
}

pub(crate) fn update(
    paths: &PishPaths,
    running: &Config,
    changes: &BTreeMap<String, Value>,
) -> std::result::Result<SettingsSnapshot, SettingsError> {
    if changes.is_empty() {
        return snapshot(paths, running).map_err(SettingsError::Internal);
    }
    let _guard = SETTINGS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let raw_text = std::fs::read_to_string(&paths.config)
        .map_err(|err| SettingsError::Invalid(format!("读取配置文件失败: {err:#}")))?;
    let mut root: Value = serde_json::from_str(&raw_text).map_err(|err| {
        SettingsError::Invalid(format!(
            "解析配置文件失败: {}: {err}",
            paths.config.display()
        ))
    })?;
    if !root.is_object() {
        return Err(SettingsError::Invalid(format!(
            "配置文件必须是 JSON 对象: {}",
            paths.config.display()
        )));
    }
    for (key, value) in changes {
        let spec = FIELDS
            .iter()
            .find(|spec| spec.key == key)
            .ok_or_else(|| SettingsError::Invalid(format!("未知或不支持修改的配置项: {key}")))?;
        let normalized =
            normalize_change_value(spec, value.clone()).map_err(SettingsError::Invalid)?;
        let pointer = json_pointer(key);
        set_pointer(&mut root, &pointer, normalized)
            .map_err(|()| SettingsError::Invalid(format!("配置路径不存在或不是对象: {key}")))?;
        // Deserialize right after each change so type errors name the field.
        serde_json::from_value::<Config>(root.clone())
            .map_err(|err| SettingsError::Invalid(format!("{key}: {err}")))?;
    }
    let candidate: Config = serde_json::from_value(root.clone())
        .map_err(|err| SettingsError::Invalid(format!("{err}")))?;
    let candidate = candidate
        .validate_for_start(paths)
        .map_err(|err| SettingsError::Invalid(format!("{err:#}")))?;
    let canonical =
        serde_json::to_value(&candidate).map_err(|err| SettingsError::Internal(err.into()))?;
    overlay_known(&mut root, canonical);
    let rendered =
        serde_json::to_string_pretty(&root).map_err(|err| SettingsError::Internal(err.into()))?;
    crate::paths::write_private(&paths.config, rendered.as_bytes())
        .with_context(|| format!("写入配置文件失败: {}", paths.config.display()))
        .map_err(SettingsError::Internal)?;
    log::info!(
        "设置已更新: 配置项={}",
        changes.keys().cloned().collect::<Vec<_>>().join(",")
    );
    snapshot(paths, running).map_err(SettingsError::Internal)
}

/// Remove every key the current `Config` schema does not know from
/// config.json. The remaining document is validated before writing, so a
/// broken config is reported instead of being rewritten.
pub(crate) fn prune(
    paths: &PishPaths,
    running: &Config,
) -> std::result::Result<SettingsSnapshot, SettingsError> {
    let _guard = SETTINGS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let raw_text = std::fs::read_to_string(&paths.config)
        .map_err(|err| SettingsError::Invalid(format!("读取配置文件失败: {err:#}")))?;
    let mut root: Value = serde_json::from_str(&raw_text).map_err(|err| {
        SettingsError::Invalid(format!(
            "解析配置文件失败: {}: {err}",
            paths.config.display()
        ))
    })?;
    if !root.is_object() {
        return Err(SettingsError::Invalid(format!(
            "配置文件必须是 JSON 对象: {}",
            paths.config.display()
        )));
    }
    let default_root = serde_json::to_value(Config::default())
        .map_err(|err| SettingsError::Internal(err.into()))?;
    let mut unused_keys = Vec::new();
    collect_unused_keys(&root, &default_root, "", &mut unused_keys);
    if unused_keys.is_empty() {
        return snapshot(paths, running).map_err(SettingsError::Internal);
    }
    prune_unused_keys(&mut root, &default_root);
    let candidate: Config = serde_json::from_value(root.clone())
        .map_err(|err| SettingsError::Invalid(format!("{err}")))?;
    candidate
        .validate_for_start(paths)
        .map_err(|err| SettingsError::Invalid(format!("{err:#}")))?;
    let rendered =
        serde_json::to_string_pretty(&root).map_err(|err| SettingsError::Internal(err.into()))?;
    crate::paths::write_private(&paths.config, rendered.as_bytes())
        .with_context(|| format!("写入配置文件失败: {}", paths.config.display()))
        .map_err(SettingsError::Internal)?;
    log::info!("已清理无用设置项: 数量={}", unused_keys.len());
    snapshot(paths, running).map_err(SettingsError::Internal)
}

/// Write `value` at a JSON pointer, creating missing intermediate objects so
/// config keys added in a new release are editable before `config complete`
/// has materialized them on disk.
fn set_pointer(root: &mut Value, pointer: &str, value: Value) -> Result<(), ()> {
    let parts: Vec<&str> = pointer.trim_start_matches('/').split('/').collect();
    let Some((last, parents)) = parts.split_last() else {
        return Err(());
    };
    let mut current = root;
    for part in parents {
        let Value::Object(map) = current else {
            return Err(());
        };
        current = map
            .entry((*part).to_string())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
    }
    let Value::Object(map) = current else {
        return Err(());
    };
    map.insert((*last).to_string(), value);
    Ok(())
}

/// Copy every known key from `source` into `target`, preserving unknown keys
/// in nested objects so a WebUI settings save does not discard user data.
fn overlay_known(target: &mut Value, source: Value) {
    match (target, source) {
        (Value::Object(target), Value::Object(source)) => {
            for (key, value) in source {
                match target.get_mut(&key) {
                    Some(existing) => overlay_known(existing, value),
                    None => {
                        target.insert(key, value);
                    }
                }
            }
        }
        (target, source) => *target = source,
    }
}

const LOG_MIN_LINES: u32 = 10;
const LOG_MAX_LINES: u32 = 1_000;

pub(crate) fn logs(paths: &PishPaths, limit: Option<u32>) -> Result<RuntimeLogsResult> {
    let limit = limit.unwrap_or(200).clamp(LOG_MIN_LINES, LOG_MAX_LINES) as usize;
    let Some(path) = crate::cli::logs::latest_log(paths)? else {
        return Ok(RuntimeLogsResult {
            file: None,
            content: String::new(),
            truncated: false,
            updated_at: None,
        });
    };
    let (text, truncated) = crate::cli::logs::read_log_tail(&path, limit)
        .with_context(|| format!("读取日志文件失败: {}", path.display()))?;
    let updated_at = std::fs::metadata(&path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .map(|time| chrono::DateTime::<chrono::Local>::from(time).to_rfc3339());
    Ok(RuntimeLogsResult {
        file: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        content: text,
        truncated,
        updated_at,
    })
}

pub(crate) fn update_status_info(info: &crate::update::UpdateInfo) -> UpdateStatusInfo {
    UpdateStatusInfo {
        available: info.available,
        current_version: info.current_version.clone(),
        latest_version: info.latest_version.clone(),
        release_url: info.release_url.clone(),
        checked_at: info.checked_at.clone(),
        error: info.error.clone(),
    }
}

fn usage_totals_info(totals: &crate::store::UsageTotals) -> UsageTotalsInfo {
    UsageTotalsInfo {
        prompt_tokens: totals.prompt_tokens.max(0) as u64,
        completion_tokens: totals.completion_tokens.max(0) as u64,
        total_tokens: totals.total_tokens.max(0) as u64,
        cached_tokens: totals.cached_tokens.max(0) as u64,
        reasoning_tokens: totals.reasoning_tokens.max(0) as u64,
        estimated_cost_usd: totals.estimated_cost_usd,
    }
}

fn usage_breakdown(groups: Vec<(String, crate::store::UsageTotals)>) -> Vec<UsageBreakdownInfo> {
    groups
        .into_iter()
        .map(|(name, usage)| UsageBreakdownInfo {
            name,
            usage: usage_totals_info(&usage),
        })
        .collect()
}

pub(crate) async fn runtime_status(state: &AppState) -> Result<RuntimeStatus> {
    let report = crate::report::RuntimeReport::collect(state).await?;
    let by_source = usage_breakdown(report.usage_by_source.clone());
    let by_model = usage_breakdown(report.usage_by_model.clone());
    let service = crate::service::status(&state.paths);
    let log_file = crate::cli::logs::latest_log(&state.paths)
        .ok()
        .flatten()
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
    let usage_summary = RuntimeUsageSummary {
        totals: usage_totals_info(&report.usage),
        by_source,
        by_model,
        pricing_configured: report.pricing_configured,
        current_model_priced: report.current_model_priced,
        unpriced_models: report.unpriced_models.clone(),
        currently_unpriced_models: report.currently_unpriced_models.clone(),
    };
    Ok(RuntimeStatus {
        version: report.version,
        pid: report.pid,
        home: report.home.display().to_string(),
        workspace: report.workspace.display().to_string(),
        config_path: state.paths.config.display().to_string(),
        model: report.model,
        reasoning_effort: report.reasoning_effort,
        telegram_enabled: report.telegram,
        telegram_allowed_user: report.telegram_allowed_user,
        telegram_state: report.telegram_health.state,
        telegram_error: report.telegram_health.error,
        sessions: report.sessions,
        usage: UsageInfo {
            prompt_tokens: report.usage.prompt_tokens.max(0) as u64,
            completion_tokens: report.usage.completion_tokens.max(0) as u64,
            total_tokens: report.usage.total_tokens.max(0) as u64,
            cached_tokens: report.usage.cached_tokens.max(0) as u64,
            cost_usd: report.usage.estimated_cost_usd,
        },
        usage_summary,
        update: update_status_info(&report.update),
        service: ServiceStatusInfo {
            installed: service.installed,
            name: service.name,
            path: service.path.display().to_string(),
        },
        log_file,
        restart_required: restart_required(&state.paths, &state.config),
    })
}
