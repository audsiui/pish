use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::paths::PishPaths;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramConfig {
    #[serde(default)]
    pub bot_token: String,
    #[serde(default)]
    pub allowed_user_id: Option<u64>,
    /// Send pipe tables, task lists, `<details>` and block math as Bot API 10.1
    /// rich messages instead of rewriting them to MarkdownV2 bullets.
    #[serde(default = "default_true")]
    pub rich_messages: bool,
    /// Allow rich messages for CJK text. Telegram Mac/Desktop renders CJK rich
    /// messages with overlapping glyphs, so Chinese content stays on MarkdownV2.
    #[serde(default)]
    pub allow_cjk_rich_messages: bool,
    /// Use Telegram reactions as an acknowledgement: 👀 on receipt, 👍 when the
    /// turn completes, 👎 when it fails, cleared on interrupt.
    #[serde(default = "default_true")]
    pub reactions: bool,
    /// Album debounce in milliseconds; 0 disables aggregation and makes every
    /// picture its own turn.
    #[serde(default = "default_album_debounce_ms")]
    pub album_debounce_ms: u64,
}

impl Default for TelegramConfig {
    fn default() -> Self {
        Self {
            bot_token: String::new(),
            allowed_user_id: None,
            rich_messages: true,
            allow_cjk_rich_messages: false,
            reactions: true,
            album_debounce_ms: default_album_debounce_ms(),
        }
    }
}

impl TelegramConfig {
    pub fn enabled(&self) -> bool {
        // A token alone is enough to start long-poll so a first-time user can
        // send /id and discover their Telegram user id.
        !self.bot_token.trim().is_empty()
    }
}

/// Scheduler settings for the in-daemon cron engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronConfig {
    /// Run a period job once after downtime instead of only booking it as missed.
    #[serde(default = "default_true")]
    pub catch_up_missed: bool,
    /// Retry a run that never reached the model (unreachable provider / busy DB).
    #[serde(default = "default_true")]
    pub retry_unreachable: bool,
    /// Validate a job's configuration before every run.
    #[serde(default = "default_true")]
    pub preflight: bool,
    /// Wrap delivered output with a cron header/footer.
    #[serde(default = "default_true")]
    pub wrap_response: bool,
    /// Concurrent cron runs; None means unlimited.
    #[serde(default)]
    pub max_parallel_jobs: Option<usize>,
    /// Output documents kept per job; 0 keeps everything.
    #[serde(default = "default_output_retention")]
    pub output_retention: usize,
    /// Cron agent sessions kept after their run; older rows and their
    /// `shell/`+`attachments/` directories are deleted. 0 keeps every one.
    #[serde(default = "default_cron_session_retention")]
    pub session_retention: usize,
    /// Hard limit for a single script/monitor execution, in seconds.
    #[serde(default = "default_script_timeout")]
    pub script_timeout_seconds: u64,
    /// Re-alert a persistent failure after this many hours (0 disables).
    #[serde(default = "default_failure_repeat_alert_hours")]
    pub failure_repeat_alert_hours: f64,
    /// Append a "review this job" nudge after this many consecutive failures (0 disables).
    #[serde(default = "default_failure_nudge_threshold")]
    pub failure_nudge_threshold: u32,
    /// Default IANA timezone for schedules; None uses the system local zone.
    #[serde(default)]
    pub timezone: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Telegram delivers a media group's items within a few hundred milliseconds;
/// 800ms collects the group without making a single picture feel slow.
fn default_album_debounce_ms() -> u64 {
    800
}

/// Upper bound on the album debounce, applied by the loader, `config set` and
/// the intake alike. A longer wait only delays a picture that was never part of
/// an album, and `config get` must agree with what the intake will do.
pub(crate) const ALBUM_DEBOUNCE_MAX_MS: u64 = 10_000;

fn parse_bool_value(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn default_output_retention() -> usize {
    50
}

fn default_cron_session_retention() -> usize {
    20
}

fn default_script_timeout() -> u64 {
    3600
}

fn default_failure_repeat_alert_hours() -> f64 {
    6.0
}

fn default_failure_nudge_threshold() -> u32 {
    3
}

impl Default for CronConfig {
    fn default() -> Self {
        Self {
            catch_up_missed: true,
            retry_unreachable: true,
            preflight: true,
            wrap_response: true,
            max_parallel_jobs: None,
            output_retention: default_output_retention(),
            session_retention: default_cron_session_retention(),
            script_timeout_seconds: default_script_timeout(),
            failure_repeat_alert_hours: default_failure_repeat_alert_hours(),
            failure_nudge_threshold: default_failure_nudge_threshold(),
            timezone: None,
        }
    }
}

impl CronConfig {
    /// `PISH_CRON_MAX_PARALLEL` wins over the config file; 0 means unlimited.
    pub fn max_parallel(&self) -> Option<usize> {
        let from_env = std::env::var("PISH_CRON_MAX_PARALLEL")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok());
        let value = from_env.or(self.max_parallel_jobs)?;
        (value > 0).then_some(value)
    }

    /// `PISH_CRON_SCRIPT_TIMEOUT` wins over the config file; 0 means no limit.
    pub fn script_timeout_seconds(&self) -> u64 {
        std::env::var("PISH_CRON_SCRIPT_TIMEOUT")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(self.script_timeout_seconds)
    }

    /// Agent inactivity budget. `PISH_CRON_TIMEOUT` (seconds) wins; 0 means unlimited.
    pub fn agent_inactivity_timeout(&self) -> Option<std::time::Duration> {
        let seconds = std::env::var("PISH_CRON_TIMEOUT")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(600);
        (seconds > 0).then(|| std::time::Duration::from_secs(seconds))
    }
}

/// Memory review cadence.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemorySettings {
    /// 每 N 个完成的用户回合触发一次 memory review；0 关闭。
    #[serde(default = "default_memory_nudge_interval")]
    pub nudge_interval: u32,
    /// 记忆引用索引的描述字符上限，20..=200。
    #[serde(default = "default_ref_index_desc_limit")]
    pub ref_index_desc_limit: usize,
    /// 记忆引用索引的总字符预算，400..=10000。
    #[serde(default = "default_ref_index_max_chars")]
    pub ref_index_max_chars: usize,
}

fn default_memory_nudge_interval() -> u32 {
    10
}

fn default_ref_index_desc_limit() -> usize {
    crate::tools::memory_refs::DEFAULT_REF_DESC_LIMIT
}

fn default_ref_index_max_chars() -> usize {
    2_000
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            nudge_interval: default_memory_nudge_interval(),
            ref_index_desc_limit: default_ref_index_desc_limit(),
            ref_index_max_chars: default_ref_index_max_chars(),
        }
    }
}

/// Skill index and skill review settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillsSettings {
    /// 技能索引描述字符上限，60..=1024。
    #[serde(default = "default_skill_desc_limit")]
    pub index_desc_limit: usize,
    /// 启用 skills 工具集的会话全文注入的技能名。
    #[serde(default)]
    pub auto_load: Vec<String>,
    /// 每 N 次工具迭代触发一次 skill review；0 关闭。
    #[serde(default = "default_skill_nudge_interval")]
    pub creation_nudge_interval: u32,
}

fn default_skill_desc_limit() -> usize {
    60
}

fn default_skill_nudge_interval() -> u32 {
    10
}

impl Default for SkillsSettings {
    fn default() -> Self {
        Self {
            index_desc_limit: default_skill_desc_limit(),
            auto_load: Vec::new(),
            creation_nudge_interval: default_skill_nudge_interval(),
        }
    }
}

/// Background self-review settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewSettings {
    /// 关闭后台 self-review（记忆复盘与技能沉淀都不再自动进行）。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 单次后台自审的总时限（秒）；0 表示不限制。
    #[serde(default = "default_review_max_seconds")]
    pub max_seconds: u64,
}

fn default_review_max_seconds() -> u64 {
    600
}

impl Default for ReviewSettings {
    fn default() -> Self {
        Self {
            enabled: default_true(),
            max_seconds: default_review_max_seconds(),
        }
    }
}

/// Background subagent delegation settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DelegationSettings {
    /// 关闭后台子代理（`delegate_task` 会直接报错）。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 同时在跑的子代理数量上限，daemon 启动时建成信号量。
    #[serde(default = "default_delegation_max_children")]
    pub max_concurrent_children: usize,
    /// 一次 `delegate_task` 最多派发的任务数。
    #[serde(default = "default_delegation_max_tasks")]
    pub max_tasks: usize,
    /// 每个子代理回合的模型往返上限。
    #[serde(default = "default_delegation_max_iterations")]
    pub max_iterations: u32,
    /// 回传给父对话的 summary 字符上限（也会按父上下文预算收紧）。
    #[serde(default = "default_delegation_max_summary_chars")]
    pub max_summary_chars: usize,
    /// 子代理回合的空闲超时（秒）；0 沿用全局 `turn_inactivity_timeout_seconds`。
    #[serde(default)]
    pub child_timeout_seconds: u64,
}

fn default_delegation_max_children() -> usize {
    4
}

fn default_delegation_max_tasks() -> usize {
    8
}

fn default_delegation_max_iterations() -> u32 {
    250
}

fn default_delegation_max_summary_chars() -> usize {
    24_000
}

impl Default for DelegationSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_concurrent_children: default_delegation_max_children(),
            max_tasks: default_delegation_max_tasks(),
            max_iterations: default_delegation_max_iterations(),
            max_summary_chars: default_delegation_max_summary_chars(),
            child_timeout_seconds: 0,
        }
    }
}

/// Vision replay settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisionSettings {
    /// How many of the newest images are re-sent to the model as pixels. Every
    /// older image stays in the transcript as a text marker. `0` disables
    /// replay, so every attachment becomes a marker.
    #[serde(default = "default_replay_recent_images")]
    pub replay_recent_images: usize,
}

impl Default for VisionSettings {
    fn default() -> Self {
        Self {
            replay_recent_images: default_replay_recent_images(),
        }
    }
}

fn default_replay_recent_images() -> usize {
    3
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebuiConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_webui_host")]
    pub host: String,
    #[serde(default = "default_webui_port")]
    pub port: u16,
    /// Optional token override. Empty means use `PISH_WEBUI_TOKEN` or the
    /// generated `$PISH_HOME/webui.token` file.
    #[serde(default)]
    pub token: String,
}

impl Default for WebuiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: default_webui_host(),
            port: default_webui_port(),
            token: String::new(),
        }
    }
}

impl WebuiConfig {
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn bind_host(&self) -> &str {
        let host = self.host.trim();
        if host.is_empty() { "127.0.0.1" } else { host }
    }

    pub fn is_loopback_bind(&self) -> bool {
        matches!(self.bind_host(), "127.0.0.1" | "localhost" | "::1")
    }
}

fn default_webui_host() -> String {
    "127.0.0.1".to_string()
}

fn default_webui_port() -> u16 {
    8787
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub api_base: String,
    pub api_key: String,
    pub model: String,
    #[serde(default = "default_context_window")]
    pub context_window: u64,
    #[serde(default = "default_workspace")]
    pub workspace: PathBuf,
    /// Conversation preset under `~/.pish/presets/<name>.json`. It supplies
    /// the persona.
    #[serde(default = "default_preset")]
    pub preset: String,
    #[serde(default)]
    pub telegram: TelegramConfig,
    #[serde(default)]
    pub webui: WebuiConfig,
    #[serde(default = "default_update_repo")]
    pub update_repo: Option<String>,
    #[serde(default)]
    pub cron: CronConfig,
    /// Hard cap on model round-trips per turn.
    #[serde(default = "default_max_turn_iterations")]
    pub max_turn_iterations: u32,
    /// Extra attempts when the model returns an empty response.
    #[serde(default = "default_empty_response_retries")]
    pub empty_response_retries: u32,
    /// Extra attempts when a response is truncated by `max_tokens`.
    #[serde(default = "default_truncation_retries")]
    pub truncation_retries: u32,
    /// Summary attempts allowed per compression episode.
    #[serde(default = "default_max_compression_attempts")]
    pub max_compression_attempts: u32,
    /// Tokens reserved for model output when computing the compression threshold.
    /// `None` reserves nothing.
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
    /// Hard cap on user prompts waiting in one session queue.
    #[serde(default = "default_max_queued_prompts")]
    pub max_queued_prompts: usize,
    /// Sessions kept in memory; 0 disables the count limit. Only idle sessions
    /// no other caller holds are ever evicted.
    #[serde(default = "default_max_cached_sessions")]
    pub max_cached_sessions: usize,
    /// Approximate in-memory budget for cached session histories and decoded
    /// replay images; 0 disables the byte limit.
    #[serde(default = "default_max_cached_session_bytes")]
    pub max_cached_session_bytes: usize,
    /// Abort an automatic or manual compaction after this many seconds; 0 disables the timeout.
    #[serde(default = "default_compression_timeout_seconds")]
    pub compression_timeout_seconds: u64,
    /// Fraction of the context window that triggers compression.
    #[serde(default = "default_compression_threshold")]
    pub compression_threshold: f64,
    /// Recent messages always kept verbatim when compressing.
    #[serde(default = "default_compression_keep_last_messages")]
    pub compression_keep_last_messages: usize,
    /// Model used for summaries; `None` reuses the session model.
    #[serde(default)]
    pub compression_model: Option<String>,
    /// Default thinking budget for model requests; sessions may override it.
    /// `None` omits `reasoning_effort` from the request, which means the
    /// provider's own default (it never means "no thinking"; that is `none`).
    #[serde(default)]
    pub reasoning_effort: Option<crate::reasoning::ReasoningLevel>,
    /// Model used by the `view_image` tool; `None` attaches images to the main
    /// conversation instead of describing them out-of-band.
    #[serde(default)]
    pub vision_model: Option<String>,
    /// Image replay settings for the request builder.
    #[serde(default)]
    pub vision: VisionSettings,
    /// Per-million-token prices keyed by exact model name.
    #[serde(default)]
    pub pricing: std::collections::HashMap<String, crate::usage::ModelPrice>,
    /// Cancel a turn that sees no provider activity for this many seconds; 0 disables.
    #[serde(default = "default_turn_inactivity_timeout_seconds")]
    pub turn_inactivity_timeout_seconds: u64,
    /// How long the `clarify` tool waits for an answer before returning
    /// `timed_out` (clamped to 30–1800). The turn's inactivity watchdog is
    /// kept alive while the question is pending.
    #[serde(default = "default_clarify_timeout_seconds")]
    pub clarify_timeout_seconds: u64,
    #[serde(default)]
    pub memory: MemorySettings,
    #[serde(default)]
    pub skills: SkillsSettings,
    #[serde(default)]
    pub review: ReviewSettings,
    /// Background subagent delegation (`delegate_task`).
    #[serde(default)]
    pub delegation: DelegationSettings,
}

pub(crate) const DEFAULT_CONTEXT_WINDOW: u64 = 128_000;

fn default_context_window() -> u64 {
    DEFAULT_CONTEXT_WINDOW
}

fn default_max_turn_iterations() -> u32 {
    500
}

fn default_empty_response_retries() -> u32 {
    2
}

fn default_truncation_retries() -> u32 {
    2
}

fn default_max_compression_attempts() -> u32 {
    3
}

fn default_max_queued_prompts() -> usize {
    32
}

fn default_max_cached_sessions() -> usize {
    32
}

fn default_max_cached_session_bytes() -> usize {
    256 * 1024 * 1024
}

fn default_compression_timeout_seconds() -> u64 {
    600
}

fn default_compression_threshold() -> f64 {
    0.50
}

fn default_compression_keep_last_messages() -> usize {
    20
}

fn default_turn_inactivity_timeout_seconds() -> u64 {
    1800
}

fn default_clarify_timeout_seconds() -> u64 {
    300
}

fn default_update_repo() -> Option<String> {
    Some("audsiui/pish".to_string())
}

fn default_workspace() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("pish-workspace")
}

fn default_preset() -> String {
    crate::preset::DEFAULT_NAME.to_string()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_base: String::new(),
            api_key: String::new(),
            model: String::new(),
            context_window: default_context_window(),
            workspace: default_workspace(),
            preset: default_preset(),
            telegram: TelegramConfig::default(),
            webui: WebuiConfig::default(),
            update_repo: default_update_repo(),
            cron: CronConfig::default(),
            max_turn_iterations: default_max_turn_iterations(),
            empty_response_retries: default_empty_response_retries(),
            truncation_retries: default_truncation_retries(),
            max_compression_attempts: default_max_compression_attempts(),
            max_output_tokens: None,
            max_queued_prompts: default_max_queued_prompts(),
            max_cached_sessions: default_max_cached_sessions(),
            max_cached_session_bytes: default_max_cached_session_bytes(),
            compression_timeout_seconds: default_compression_timeout_seconds(),
            compression_threshold: default_compression_threshold(),
            compression_keep_last_messages: default_compression_keep_last_messages(),
            compression_model: None,
            reasoning_effort: None,
            vision_model: None,
            vision: VisionSettings::default(),
            pricing: std::collections::HashMap::new(),
            turn_inactivity_timeout_seconds: default_turn_inactivity_timeout_seconds(),
            clarify_timeout_seconds: default_clarify_timeout_seconds(),
            memory: MemorySettings::default(),
            skills: SkillsSettings::default(),
            review: ReviewSettings::default(),
            delegation: DelegationSettings::default(),
        }
    }
}

impl Config {
    pub fn load_raw(paths: &PishPaths) -> Result<Self> {
        let raw = std::fs::read_to_string(&paths.config).with_context(|| {
            format!(
                "未找到配置文件 {}。请先运行 `pish setup`。",
                paths.config.display()
            )
        })?;
        serde_json::from_str(&raw)
            .with_context(|| format!("解析配置文件失败: {}", paths.config.display()))
    }

    pub fn load(paths: &PishPaths) -> Result<Self> {
        let mut config = Self::load_raw(paths)?;
        config.apply_env();
        config.workspace = Self::resolve_workspace(paths, &config.workspace);
        if config.max_output_tokens == Some(0) {
            config.max_output_tokens = None;
        }

        if config.api_base.trim().is_empty() {
            bail!("config.api_base 不能为空");
        }
        if config.api_key.trim().is_empty() {
            bail!("config.api_key 不能为空；也可以用 PISH_API_KEY 覆盖");
        }
        if config.model.trim().is_empty() {
            bail!("config.model 不能为空");
        }
        if config.context_window == 0 {
            config.context_window = default_context_window();
        }
        if config.max_turn_iterations == 0 {
            bail!("config.max_turn_iterations 必须大于 0");
        }
        if !(0.05..=0.95).contains(&config.compression_threshold) {
            bail!("config.compression_threshold 必须在 0.05 到 0.95 之间");
        }
        if config.compression_keep_last_messages == 0 {
            bail!("config.compression_keep_last_messages 必须大于 0");
        }
        if config.max_queued_prompts == 0 {
            bail!("config.max_queued_prompts 必须大于 0");
        }
        config.skills.index_desc_limit = config.skills.index_desc_limit.clamp(60, 1024);
        config.memory.ref_index_desc_limit = config.memory.ref_index_desc_limit.clamp(20, 200);
        config.memory.ref_index_max_chars = config.memory.ref_index_max_chars.clamp(400, 10_000);
        config.delegation.max_concurrent_children =
            config.delegation.max_concurrent_children.clamp(1, 32);
        config.delegation.max_tasks = config.delegation.max_tasks.clamp(1, 32);
        if config.delegation.max_iterations == 0 {
            config.delegation.max_iterations = default_delegation_max_iterations();
        }
        if config.delegation.max_summary_chars < 2_000 {
            config.delegation.max_summary_chars = 2_000;
        }
        config.telegram.album_debounce_ms =
            config.telegram.album_debounce_ms.min(ALBUM_DEBOUNCE_MAX_MS);
        if let Some(repo) = config.update_repo.as_deref() {
            validate_repo(repo)?;
        }
        if !config.telegram.bot_token.trim().is_empty() && config.telegram.allowed_user_id.is_none()
        {
            log::warn!(
                "Telegram token 已配置但缺少 allowed_user_id；启动后私聊 bot 发送 /id 获取并填入配置"
            );
        }

        Ok(config)
    }

    /// Relative workspaces resolve against PISH_HOME, not the ambient CWD: the
    /// daemon may be started by a service manager with a different working dir.
    pub(crate) fn resolve_workspace(paths: &PishPaths, workspace: &Path) -> PathBuf {
        let workspace = expand_tilde(workspace);
        if workspace.is_absolute() {
            workspace
        } else {
            paths.home.join(workspace)
        }
    }

    pub fn set_with_paths(&mut self, paths: &PishPaths, key: &str, value: &str) -> Result<()> {
        if key == "workspace" {
            self.workspace = Self::resolve_workspace(paths, Path::new(value));
            Ok(())
        } else {
            self.set(key, value)
        }
    }

    pub fn save(&self, paths: &PishPaths) -> Result<()> {
        let raw = serde_json::to_string_pretty(self)?;
        crate::paths::write_private(&paths.config, raw.as_bytes())
            .with_context(|| format!("写入配置文件失败: {}", paths.config.display()))?;
        Ok(())
    }

    fn apply_env(&mut self) {
        if let Ok(value) = std::env::var("PISH_API_BASE")
            && !value.trim().is_empty()
        {
            self.api_base = value;
        }
        if let Ok(value) = std::env::var("PISH_API_KEY")
            && !value.trim().is_empty()
        {
            self.api_key = value;
        }
        if let Ok(value) = std::env::var("PISH_MODEL")
            && !value.trim().is_empty()
        {
            self.model = value;
        }
        if let Ok(value) = std::env::var("PISH_WORKSPACE")
            && !value.trim().is_empty()
        {
            self.workspace = PathBuf::from(value);
        }
        if let Ok(value) = std::env::var("PISH_CONTEXT_WINDOW")
            && let Ok(n) = value.trim().parse::<u64>()
            && n > 0
        {
            self.context_window = n;
        }
        if let Ok(value) = std::env::var("PISH_TELEGRAM_TOKEN")
            && !value.trim().is_empty()
        {
            self.telegram.bot_token = value;
        }
        if let Ok(value) = std::env::var("PISH_TELEGRAM_USER_ID")
            && let Ok(id) = value.trim().parse::<u64>()
        {
            self.telegram.allowed_user_id = Some(id);
        }
        if let Ok(value) = std::env::var("PISH_WEBUI_TOKEN")
            && !value.trim().is_empty()
        {
            self.webui.token = value.trim().to_string();
        }
        if let Ok(value) = std::env::var("PISH_WEBUI_HOST")
            && !value.trim().is_empty()
        {
            self.webui.host = value.trim().to_string();
        }
        if let Ok(value) = std::env::var("PISH_WEBUI_PORT")
            && let Ok(port) = value.trim().parse::<u16>()
            && port > 0
        {
            self.webui.port = port;
        }
        if let Ok(value) = std::env::var("PISH_UPDATE_REPO")
            && !value.trim().is_empty()
        {
            self.update_repo = Some(value.trim().to_string());
        }
        if let Ok(value) = std::env::var("PISH_MAX_TURN_ITERATIONS")
            && let Ok(n) = value.trim().parse::<u32>()
        {
            self.max_turn_iterations = n;
        }
        if let Ok(value) = std::env::var("PISH_EMPTY_RESPONSE_RETRIES")
            && let Ok(n) = value.trim().parse::<u32>()
        {
            self.empty_response_retries = n;
        }
        if let Ok(value) = std::env::var("PISH_TRUNCATION_RETRIES")
            && let Ok(n) = value.trim().parse::<u32>()
        {
            self.truncation_retries = n;
        }
        if let Ok(value) = std::env::var("PISH_MAX_COMPRESSION_ATTEMPTS")
            && let Ok(n) = value.trim().parse::<u32>()
        {
            self.max_compression_attempts = n;
        }
        if let Ok(value) = std::env::var("PISH_COMPRESSION_THRESHOLD")
            && let Ok(n) = value.trim().parse::<f64>()
        {
            self.compression_threshold = n;
        }
        if let Ok(value) = std::env::var("PISH_COMPRESSION_KEEP_LAST_MESSAGES")
            && let Ok(n) = value.trim().parse::<usize>()
        {
            self.compression_keep_last_messages = n;
        }
        if let Ok(value) = std::env::var("PISH_MAX_OUTPUT_TOKENS")
            && let Ok(n) = value.trim().parse::<u32>()
        {
            self.max_output_tokens = (n > 0).then_some(n);
        }
        if let Ok(value) = std::env::var("PISH_MAX_QUEUED_PROMPTS")
            && let Ok(n) = value.trim().parse::<usize>()
        {
            self.max_queued_prompts = n;
        }
        if let Ok(value) = std::env::var("PISH_COMPRESSION_TIMEOUT_SECONDS")
            && let Ok(n) = value.trim().parse::<u64>()
        {
            self.compression_timeout_seconds = n;
        }
        if let Ok(value) = std::env::var("PISH_COMPRESSION_MODEL")
            && !value.trim().is_empty()
        {
            self.compression_model = Some(value.trim().to_string());
        }
        if let Ok(value) = std::env::var("PISH_VISION_MODEL")
            && !value.trim().is_empty()
        {
            self.vision_model = Some(value.trim().to_string());
        }
        if let Ok(value) = std::env::var("PISH_REASONING_EFFORT")
            && !value.trim().is_empty()
        {
            match crate::reasoning::ReasoningLevel::parse(&value) {
                Ok(level) if level.is_auto() => self.reasoning_effort = None,
                Ok(level) => self.reasoning_effort = Some(level),
                Err(err) => log::warn!("忽略 PISH_REASONING_EFFORT: {err}"),
            }
        }
        if let Ok(value) = std::env::var("PISH_TURN_INACTIVITY_TIMEOUT")
            && let Ok(n) = value.trim().parse::<u64>()
        {
            self.turn_inactivity_timeout_seconds = n;
        }
        if let Ok(value) = std::env::var("PISH_CLARIFY_TIMEOUT_SECONDS")
            && let Ok(n) = value.trim().parse::<u64>()
        {
            self.clarify_timeout_seconds = n;
        }
        if let Ok(value) = std::env::var("PISH_DELEGATION_ENABLED")
            && let Some(enabled) = parse_bool_value(&value)
        {
            self.delegation.enabled = enabled;
        }
        if let Ok(value) = std::env::var("PISH_DELEGATION_MAX_CHILDREN")
            && let Ok(n) = value.trim().parse::<usize>()
        {
            self.delegation.max_concurrent_children = n;
        }
        if let Ok(value) = std::env::var("PISH_DELEGATION_MAX_TASKS")
            && let Ok(n) = value.trim().parse::<usize>()
        {
            self.delegation.max_tasks = n;
        }
        if let Ok(value) = std::env::var("PISH_DELEGATION_MAX_ITERATIONS")
            && let Ok(n) = value.trim().parse::<u32>()
        {
            self.delegation.max_iterations = n;
        }
        if let Ok(value) = std::env::var("PISH_DELEGATION_MAX_SUMMARY_CHARS")
            && let Ok(n) = value.trim().parse::<usize>()
        {
            self.delegation.max_summary_chars = n;
        }
        if let Ok(value) = std::env::var("PISH_DELEGATION_CHILD_TIMEOUT")
            && let Ok(n) = value.trim().parse::<u64>()
        {
            self.delegation.child_timeout_seconds = n;
        }
    }

    pub fn get(&self, key: &str) -> Option<String> {
        match key {
            "api_base" => Some(self.api_base.clone()),
            "api_key" => Some(self.api_key.clone()),
            "model" => Some(self.model.clone()),
            "context_window" => Some(self.context_window.to_string()),
            "workspace" => Some(self.workspace.display().to_string()),
            "preset" => Some(self.preset.clone()),
            "telegram.bot_token" => Some(self.telegram.bot_token.clone()),
            "telegram.allowed_user_id" => Some(
                self.telegram
                    .allowed_user_id
                    .map(|id| id.to_string())
                    .unwrap_or_default(),
            ),
            "telegram.rich_messages" => Some(self.telegram.rich_messages.to_string()),
            "telegram.allow_cjk_rich_messages" => {
                Some(self.telegram.allow_cjk_rich_messages.to_string())
            }
            "telegram.reactions" => Some(self.telegram.reactions.to_string()),
            "telegram.album_debounce_ms" => Some(self.telegram.album_debounce_ms.to_string()),
            "webui.enabled" => Some(self.webui.enabled.to_string()),
            "webui.host" => Some(self.webui.host.clone()),
            "webui.port" => Some(self.webui.port.to_string()),
            "webui.token" => Some(self.webui.token.clone()),
            "update_repo" => Some(self.update_repo.clone().unwrap_or_default()),
            "max_turn_iterations" => Some(self.max_turn_iterations.to_string()),
            "empty_response_retries" => Some(self.empty_response_retries.to_string()),
            "truncation_retries" => Some(self.truncation_retries.to_string()),
            "max_compression_attempts" => Some(self.max_compression_attempts.to_string()),
            "max_output_tokens" => Some(
                self.max_output_tokens
                    .map(|tokens| tokens.to_string())
                    .unwrap_or_default(),
            ),
            "max_queued_prompts" => Some(self.max_queued_prompts.to_string()),
            "max_cached_sessions" => Some(self.max_cached_sessions.to_string()),
            "max_cached_session_bytes" => Some(self.max_cached_session_bytes.to_string()),
            "cron.session_retention" => Some(self.cron.session_retention.to_string()),
            "compression_timeout_seconds" => Some(self.compression_timeout_seconds.to_string()),
            "compression_threshold" => Some(self.compression_threshold.to_string()),
            "compression_keep_last_messages" => {
                Some(self.compression_keep_last_messages.to_string())
            }
            "compression_model" => Some(self.compression_model.clone().unwrap_or_default()),
            "vision_model" => Some(self.vision_model.clone().unwrap_or_default()),
            "vision.replay_recent_images" => Some(self.vision.replay_recent_images.to_string()),
            "reasoning_effort" => Some(
                self.reasoning_effort
                    .map(|level| level.as_str().to_string())
                    .unwrap_or_default(),
            ),
            "turn_inactivity_timeout_seconds" => {
                Some(self.turn_inactivity_timeout_seconds.to_string())
            }
            "clarify_timeout_seconds" => Some(self.clarify_timeout_seconds.to_string()),
            "delegation.enabled" => Some(self.delegation.enabled.to_string()),
            "delegation.max_concurrent_children" => {
                Some(self.delegation.max_concurrent_children.to_string())
            }
            "delegation.max_tasks" => Some(self.delegation.max_tasks.to_string()),
            "delegation.max_iterations" => Some(self.delegation.max_iterations.to_string()),
            "delegation.max_summary_chars" => Some(self.delegation.max_summary_chars.to_string()),
            "delegation.child_timeout_seconds" => {
                Some(self.delegation.child_timeout_seconds.to_string())
            }
            _ => None,
        }
    }

    pub fn set(&mut self, key: &str, value: &str) -> Result<()> {
        match key {
            "api_base" => self.api_base = value.to_string(),
            "api_key" => self.api_key = value.to_string(),
            "model" => self.model = value.to_string(),
            "context_window" => {
                self.context_window = value
                    .trim()
                    .parse::<u64>()
                    .with_context(|| format!("context_window 必须是整数: {value}"))?;
                if self.context_window == 0 {
                    bail!("context_window 必须大于 0");
                }
            }
            "workspace" => {
                let paths = PishPaths::resolve()?;
                self.workspace = Self::resolve_workspace(&paths, Path::new(value));
            }
            "preset" => {
                let name = value.trim();
                if name.is_empty() {
                    self.preset.clear();
                } else {
                    crate::preset::validate_name(name)?;
                    self.preset = name.to_string();
                }
            }
            "telegram.bot_token" => self.telegram.bot_token = value.trim().to_string(),
            "telegram.allowed_user_id" => {
                if value.trim().is_empty() {
                    self.telegram.allowed_user_id = None;
                } else {
                    self.telegram.allowed_user_id = Some(
                        value
                            .trim()
                            .parse::<u64>()
                            .with_context(|| format!("allowed_user_id 必须是整数: {value}"))?,
                    );
                }
            }
            "telegram.rich_messages" => {
                self.telegram.rich_messages = parse_bool_value(value)
                    .with_context(|| format!("telegram.rich_messages 必须是布尔值: {value}"))?;
            }
            "telegram.allow_cjk_rich_messages" => {
                self.telegram.allow_cjk_rich_messages =
                    parse_bool_value(value).with_context(|| {
                        format!("telegram.allow_cjk_rich_messages 必须是布尔值: {value}")
                    })?;
            }
            "telegram.reactions" => {
                self.telegram.reactions = parse_bool_value(value)
                    .with_context(|| format!("telegram.reactions 必须是布尔值: {value}"))?;
            }
            "telegram.album_debounce_ms" => {
                self.telegram.album_debounce_ms = value
                    .trim()
                    .parse::<u64>()
                    .with_context(|| format!("telegram.album_debounce_ms 必须是整数: {value}"))?
                    .min(ALBUM_DEBOUNCE_MAX_MS);
            }
            "webui.enabled" => {
                self.webui.enabled = parse_bool_value(value)
                    .with_context(|| format!("webui.enabled 必须是布尔值: {value}"))?;
            }
            "webui.host" => {
                let host = value.trim();
                if host.is_empty() {
                    bail!("webui.host 不能为空");
                }
                self.webui.host = host.to_string();
            }
            "webui.port" => {
                let port = value
                    .trim()
                    .parse::<u16>()
                    .with_context(|| format!("webui.port 必须是整数: {value}"))?;
                if port == 0 {
                    bail!("webui.port 必须大于 0");
                }
                self.webui.port = port;
            }
            "webui.token" => {
                self.webui.token = value.trim().to_string();
            }
            "update_repo" => {
                if value.trim().is_empty() {
                    self.update_repo = None;
                } else {
                    validate_repo(value)?;
                    self.update_repo = Some(value.trim().to_string());
                }
            }
            "max_turn_iterations" => {
                let parsed = value
                    .trim()
                    .parse::<u32>()
                    .with_context(|| format!("max_turn_iterations 必须是整数: {value}"))?;
                if parsed == 0 {
                    bail!("max_turn_iterations 必须大于 0");
                }
                self.max_turn_iterations = parsed;
            }
            "empty_response_retries" => {
                self.empty_response_retries = value
                    .trim()
                    .parse::<u32>()
                    .with_context(|| format!("empty_response_retries 必须是整数: {value}"))?;
            }
            "truncation_retries" => {
                self.truncation_retries = value
                    .trim()
                    .parse::<u32>()
                    .with_context(|| format!("truncation_retries 必须是整数: {value}"))?;
            }
            "max_compression_attempts" => {
                self.max_compression_attempts = value
                    .trim()
                    .parse::<u32>()
                    .with_context(|| format!("max_compression_attempts 必须是整数: {value}"))?;
            }
            "max_output_tokens" => {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    self.max_output_tokens = None;
                } else {
                    let parsed = trimmed
                        .parse::<u32>()
                        .with_context(|| format!("max_output_tokens 必须是整数: {value}"))?;
                    self.max_output_tokens = (parsed > 0).then_some(parsed);
                }
            }
            "max_queued_prompts" => {
                let parsed = value
                    .trim()
                    .parse::<usize>()
                    .with_context(|| format!("max_queued_prompts 必须是整数: {value}"))?;
                if parsed == 0 {
                    bail!("max_queued_prompts 必须大于 0");
                }
                self.max_queued_prompts = parsed;
            }
            "max_cached_sessions" => {
                self.max_cached_sessions = value
                    .trim()
                    .parse::<usize>()
                    .with_context(|| format!("max_cached_sessions 必须是整数: {value}"))?;
            }
            "max_cached_session_bytes" => {
                self.max_cached_session_bytes = value
                    .trim()
                    .parse::<usize>()
                    .with_context(|| format!("max_cached_session_bytes 必须是整数: {value}"))?;
            }
            "cron.session_retention" => {
                self.cron.session_retention = value
                    .trim()
                    .parse::<usize>()
                    .with_context(|| format!("cron.session_retention 必须是整数: {value}"))?;
            }
            "compression_timeout_seconds" => {
                self.compression_timeout_seconds = value
                    .trim()
                    .parse::<u64>()
                    .with_context(|| format!("compression_timeout_seconds 必须是整数: {value}"))?;
            }
            "compression_threshold" => {
                let parsed = value
                    .trim()
                    .parse::<f64>()
                    .with_context(|| format!("compression_threshold 必须是小数: {value}"))?;
                if !(0.05..=0.95).contains(&parsed) {
                    bail!("compression_threshold 必须在 0.05 到 0.95 之间");
                }
                self.compression_threshold = parsed;
            }
            "compression_keep_last_messages" => {
                let parsed = value.trim().parse::<usize>().with_context(|| {
                    format!("compression_keep_last_messages 必须是整数: {value}")
                })?;
                if parsed == 0 {
                    bail!("compression_keep_last_messages 必须大于 0");
                }
                self.compression_keep_last_messages = parsed;
            }
            "compression_model" => {
                if value.trim().is_empty() {
                    self.compression_model = None;
                } else {
                    self.compression_model = Some(value.trim().to_string());
                }
            }
            "vision_model" => {
                if value.trim().is_empty() {
                    self.vision_model = None;
                } else {
                    self.vision_model = Some(value.trim().to_string());
                }
            }
            "vision.replay_recent_images" => {
                self.vision.replay_recent_images = value
                    .trim()
                    .parse::<usize>()
                    .with_context(|| format!("vision.replay_recent_images 必须是整数: {value}"))?;
            }
            "reasoning_effort" => {
                let trimmed = value.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                    self.reasoning_effort = None;
                } else {
                    self.reasoning_effort = Some(
                        crate::reasoning::ReasoningLevel::parse(trimmed)
                            .map_err(|err| anyhow::anyhow!(err))?,
                    );
                }
            }
            "turn_inactivity_timeout_seconds" => {
                self.turn_inactivity_timeout_seconds =
                    value.trim().parse::<u64>().with_context(|| {
                        format!("turn_inactivity_timeout_seconds 必须是整数: {value}")
                    })?;
            }
            "clarify_timeout_seconds" => {
                self.clarify_timeout_seconds = value
                    .trim()
                    .parse::<u64>()
                    .with_context(|| format!("clarify_timeout_seconds 必须是整数: {value}"))?
                    .clamp(30, 1800);
            }
            "delegation.enabled" => {
                self.delegation.enabled = parse_bool_value(value)
                    .with_context(|| format!("delegation.enabled 必须是布尔值: {value}"))?;
            }
            "delegation.max_concurrent_children" => {
                let parsed = value.trim().parse::<usize>().ok();
                match parsed {
                    Some(n) if (1..=32).contains(&n) => {
                        self.delegation.max_concurrent_children = n;
                    }
                    _ => bail!("delegation.max_concurrent_children 必须是 1-32 的整数"),
                }
            }
            "delegation.max_tasks" => {
                let parsed = value.trim().parse::<usize>().ok();
                match parsed {
                    Some(n) if (1..=32).contains(&n) => self.delegation.max_tasks = n,
                    _ => bail!("delegation.max_tasks 必须是 1-32 的整数"),
                }
            }
            "delegation.max_iterations" => {
                let parsed = value
                    .trim()
                    .parse::<u32>()
                    .with_context(|| format!("delegation.max_iterations 必须是整数: {value}"))?;
                if parsed == 0 {
                    bail!("delegation.max_iterations 必须大于 0");
                }
                self.delegation.max_iterations = parsed;
            }
            "delegation.max_summary_chars" => {
                let parsed = value
                    .trim()
                    .parse::<usize>()
                    .with_context(|| format!("delegation.max_summary_chars 必须是整数: {value}"))?;
                if parsed < 2_000 {
                    bail!("delegation.max_summary_chars 必须大于等于 2000");
                }
                self.delegation.max_summary_chars = parsed;
            }
            "delegation.child_timeout_seconds" => {
                self.delegation.child_timeout_seconds =
                    value.trim().parse::<u64>().with_context(|| {
                        format!("delegation.child_timeout_seconds 必须是整数: {value}")
                    })?;
            }
            _ => bail!(
                "未知配置项 {key}；可用项: api_base, api_key, model, context_window, workspace, telegram.bot_token, telegram.allowed_user_id, telegram.rich_messages, telegram.allow_cjk_rich_messages, telegram.reactions, telegram.album_debounce_ms, update_repo, max_turn_iterations, empty_response_retries, truncation_retries, max_compression_attempts, max_output_tokens, max_queued_prompts, compression_timeout_seconds, compression_threshold, compression_keep_last_messages, compression_model, reasoning_effort, vision_model, vision.replay_recent_images, turn_inactivity_timeout_seconds, clarify_timeout_seconds, delegation.enabled, delegation.max_concurrent_children, delegation.max_tasks, delegation.max_iterations, delegation.max_summary_chars, delegation.child_timeout_seconds"
            ),
        }
        Ok(())
    }
}

pub fn validate_repo(value: &str) -> Result<()> {
    let parts = value.trim().split('/').collect::<Vec<_>>();
    if parts.len() != 2 || parts.iter().any(|part| part.trim().is_empty()) {
        bail!("update_repo 必须是 GitHub 的 owner/name 格式: {value}");
    }
    Ok(())
}

pub fn expand_tilde(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if text == "~" {
        return dirs::home_dir().unwrap_or_else(|| path.to_path_buf());
    }
    if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\"))
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_agent_scheduling_key_is_ignored() {
        // Old configs still carry the removed key; serde must ignore it and a
        // save must drop it.
        let cron: CronConfig =
            serde_json::from_str(r#"{"allow_agent_scheduling": false}"#).unwrap();
        let saved = serde_json::to_string(&cron).unwrap();
        assert!(!saved.contains("allow_agent_scheduling"), "{saved}");
    }

    #[test]
    fn telegram_intake_keys_set_and_get() {
        let mut config = Config::default();
        assert_eq!(config.get("telegram.reactions").unwrap(), "true");
        config.set("telegram.reactions", "off").unwrap();
        assert_eq!(config.get("telegram.reactions").unwrap(), "false");

        assert_eq!(config.get("telegram.album_debounce_ms").unwrap(), "800");
        config.set("telegram.album_debounce_ms", "0").unwrap();
        assert_eq!(config.get("telegram.album_debounce_ms").unwrap(), "0");
        // The cap the intake actually honours, so `config get` cannot promise
        // a debounce that never takes effect.
        config.set("telegram.album_debounce_ms", "60000").unwrap();
        assert_eq!(config.get("telegram.album_debounce_ms").unwrap(), "10000");
        assert!(config.set("telegram.album_debounce_ms", "soon").is_err());
    }

    #[test]
    fn telegram_starts_with_token_only() {
        let mut telegram = TelegramConfig {
            bot_token: "token".to_string(),
            ..TelegramConfig::default()
        };
        assert!(telegram.enabled());
        telegram.allowed_user_id = Some(42);
        assert!(telegram.enabled());
        telegram.bot_token.clear();
        assert!(!telegram.enabled());
    }

    #[test]
    fn delegation_config_set_and_get() {
        let mut config = Config::default();
        assert_eq!(
            config.get("delegation.max_concurrent_children").unwrap(),
            "4"
        );
        config
            .set("delegation.max_concurrent_children", "8")
            .unwrap();
        assert_eq!(
            config.get("delegation.max_concurrent_children").unwrap(),
            "8"
        );
        // The loader's clamp is what `config get` must promise.
        assert!(
            config
                .set("delegation.max_concurrent_children", "0")
                .is_err()
        );
        assert!(
            config
                .set("delegation.max_concurrent_children", "33")
                .is_err()
        );
        assert!(
            config
                .set("delegation.max_concurrent_children", "nope")
                .is_err()
        );
        config.set("delegation.enabled", "off").unwrap();
        assert_eq!(config.get("delegation.enabled").unwrap(), "false");
        config.set("delegation.max_summary_chars", "2000").unwrap();
        assert!(config.set("delegation.max_summary_chars", "1999").is_err());
        config
            .set("delegation.child_timeout_seconds", "600")
            .unwrap();
        assert_eq!(
            config.get("delegation.child_timeout_seconds").unwrap(),
            "600"
        );
    }

    #[test]
    fn reasoning_effort_config_set_and_get() {
        let mut config = Config::default();
        assert_eq!(config.get("reasoning_effort").unwrap(), "");
        config.set("reasoning_effort", "High").unwrap();
        assert_eq!(config.get("reasoning_effort").unwrap(), "high");
        config.set("reasoning_effort", "auto").unwrap();
        assert_eq!(config.get("reasoning_effort").unwrap(), "");
        assert!(config.set("reasoning_effort", "turbo").is_err());
    }

    #[test]
    fn preset_config_defaults_and_validates_names() {
        let mut config = Config::default();
        assert_eq!(config.get("preset").unwrap(), "default");
        config.set("preset", "role-play_1").unwrap();
        assert_eq!(config.get("preset").unwrap(), "role-play_1");
        config.set("preset", "  ").unwrap();
        assert_eq!(config.get("preset").unwrap(), "");
        assert!(config.set("preset", "../escape").is_err());
        assert!(config.set("preset", "a/b").is_err());
    }
}
