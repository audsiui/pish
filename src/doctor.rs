use anyhow::{Result, bail};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::runtime::Runtime;

use crate::config::Config;
use crate::cron::jobs::{CronJobsFile, normalize_record};
use crate::cron::schedule::JobZone;
use crate::memory_bank::{EmbeddingSettings, RerankSettings};
use crate::paths::PishPaths;
use crate::service;

/// Runtime memory queries wrap embedding and rerank requests in a 2-second
/// timeout, so doctor must use the same budget to catch endpoints that pass a
/// slower probe but always time out and degrade at query time.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const PROBE_BODY_LIMIT: usize = 64 * 1024;
const DB_CHECK_TIMEOUT: Duration = Duration::from_secs(10);
/// Keep in sync with `HEARTBEAT_FRESH_SECONDS` in `cron::scheduler`.
const CRON_HEARTBEAT_FRESH_SECONDS: i64 = 180;

pub fn run(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    let mut errors = 0usize;
    let mut warnings = 0usize;

    println!("pish doctor");
    println!("home: {}", paths.home.display());
    if let Ok(exe) = std::env::current_exe() {
        println!("exe: {}", exe.display());
    }
    println!();

    if paths.config.exists() {
        ok(format!("配置文件存在: {}", paths.config.display()));
    } else {
        fail(
            &mut errors,
            format!("配置文件不存在: {}", paths.config.display()),
        );
    }

    let config = match Config::load(paths) {
        Ok(config) => {
            ok("配置完整");
            println!("  api_base: {}", config.api_base);
            println!("  model: {}", config.model);
            if config.workspace.is_dir() {
                ok(format!("workspace 存在: {}", config.workspace.display()));
            } else {
                fail(
                    &mut errors,
                    format!("workspace 不存在: {}", config.workspace.display()),
                );
            }
            if config.update_repo.is_some() {
                ok("update_repo 已配置");
            } else {
                warn(
                    &mut warnings,
                    "update_repo 未配置；pish update 和自动更新检查不可用",
                );
            }
            Some(config)
        }
        Err(err) => {
            fail(&mut errors, format!("配置加载失败: {err:#}"));
            None
        }
    };

    let daemon_running = service::is_running(paths, rt);
    if let Some(config) = &config {
        check_chat_entries(paths, config, &mut errors, &mut warnings);
        check_security(paths, &mut errors, &mut warnings);
        check_databases(paths, rt, &mut errors, &mut warnings);
        check_endpoints(config, rt, &mut errors, &mut warnings);
        check_cron(
            paths,
            config,
            rt,
            daemon_running,
            &mut errors,
            &mut warnings,
        );
    }

    println!();
    println!("服务状态");
    let status = service::status(paths);
    if !status.installed {
        fail(
            &mut errors,
            "自动启动未配置；用 root 运行 pish setup（Linux 安装系统级 systemd 服务）",
        );
    } else if !status.path.exists() {
        fail(
            &mut errors,
            format!("自动启动文件不存在: {}", status.path.display()),
        );
    } else {
        ok(format!("自动启动已配置: {}", status.path.display()));
        #[cfg(target_os = "linux")]
        {
            if systemd_enabled() {
                ok("systemd 服务已启用");
            } else {
                fail(&mut errors, "systemd 服务未启用");
            }
        }
    }

    if daemon_running {
        ok("daemon 正在运行");
    } else {
        warn(&mut warnings, "daemon 未运行；运行 pish start");
    }

    println!();
    if errors > 0 {
        bail!("doctor 发现 {errors} 个问题（{warnings} 个警告）");
    }
    println!("doctor 检查完成：0 个问题，{warnings} 个警告");
    Ok(())
}

fn ok(message: impl AsRef<str>) {
    println!("[ok] {}", message.as_ref());
}

fn warn(warnings: &mut usize, message: impl AsRef<str>) {
    *warnings += 1;
    println!("[!] {}", message.as_ref());
}

fn fail(errors: &mut usize, message: impl AsRef<str>) {
    *errors += 1;
    println!("[x] {}", message.as_ref());
}

#[derive(Debug)]
enum CheckOutcome {
    Ok(String),
    Warn(String),
    Error(String),
}

fn emit(errors: &mut usize, warnings: &mut usize, outcome: CheckOutcome) {
    match outcome {
        CheckOutcome::Ok(message) => ok(message),
        CheckOutcome::Warn(message) => warn(warnings, message),
        CheckOutcome::Error(message) => fail(errors, message),
    }
}

// ---------------------------------------------------------------------------
// 对话入口
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WebuiTokenSource {
    Config,
    Env,
    File,
    /// No token is configured and the token file does not exist yet: the first
    /// daemon start generates it, so the entry counts as configured.
    Pending,
    /// The token file exists (or cannot be read) but yields no usable token.
    Missing,
}

impl WebuiTokenSource {
    fn is_present(self) -> bool {
        !matches!(self, Self::Missing)
    }
}

fn resolve_webui_token_source(
    configured: &str,
    env: Option<&str>,
    file: Option<&str>,
    file_missing: bool,
) -> WebuiTokenSource {
    if env.is_some_and(|value| !value.trim().is_empty()) {
        WebuiTokenSource::Env
    } else if !configured.trim().is_empty() {
        WebuiTokenSource::Config
    } else if file.is_some_and(|value| !value.trim().is_empty()) {
        WebuiTokenSource::File
    } else if file_missing {
        WebuiTokenSource::Pending
    } else {
        WebuiTokenSource::Missing
    }
}

fn read_webui_token_file(path: &Path) -> (Option<String>, bool) {
    match std::fs::read_to_string(path) {
        Ok(text) => (Some(text), false),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => (None, true),
        Err(_) => (None, false),
    }
}

fn webui_token_source(paths: &PishPaths, config: &Config) -> WebuiTokenSource {
    let env = std::env::var("PISH_WEBUI_TOKEN").ok();
    let (file, file_missing) = read_webui_token_file(&paths.webui_token());
    resolve_webui_token_source(
        &config.webui.token,
        env.as_deref(),
        file.as_deref(),
        file_missing,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EntryAvailability {
    webui: bool,
    telegram: bool,
}

impl EntryAvailability {
    fn any(self) -> bool {
        self.webui || self.telegram
    }
}

fn entry_availability(
    webui_enabled: bool,
    webui_token_present: bool,
    telegram_token_present: bool,
    telegram_user_id: Option<u64>,
) -> EntryAvailability {
    EntryAvailability {
        webui: webui_enabled && webui_token_present,
        telegram: telegram_token_present && telegram_user_id.is_some(),
    }
}

fn validate_webui_host(host: &str) -> Option<String> {
    let host = host.trim();
    if host.is_empty() {
        return Some("host 不能为空".to_string());
    }
    if host.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Some("host 不能包含空白或控制字符".to_string());
    }
    if host.contains("://") || host.contains('/') {
        return Some("host 只填主机名或 IP，不要包含协议或路径".to_string());
    }
    if host.parse::<std::net::IpAddr>().is_ok() || host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    if host.len() > 253 {
        return Some("主机名过长".to_string());
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Some("主机名标签长度非法".to_string());
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Some("主机名标签不能以连字符开头或结尾".to_string());
        }
        if !label
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        {
            return Some("host 包含非法字符".to_string());
        }
    }
    None
}

fn webui_local_url(host: &str, port: u16) -> String {
    let host = host.trim();
    let display = match host {
        "" | "0.0.0.0" => "127.0.0.1",
        "::" => "::1",
        other => other,
    };
    if display.contains(':') {
        format!("http://[{display}]:{port}")
    } else {
        format!("http://{display}:{port}")
    }
}

fn display_bind(host: &str, port: u16) -> String {
    let host = host.trim();
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn token_source_description(source: WebuiTokenSource, paths: &PishPaths) -> String {
    match source {
        WebuiTokenSource::Config => "配置项 webui.token（已设置，不显示明文）".to_string(),
        WebuiTokenSource::Env => "环境变量 PISH_WEBUI_TOKEN（已设置，不显示明文）".to_string(),
        WebuiTokenSource::File => format!("文件 {}（存在）", paths.webui_token().display()),
        WebuiTokenSource::Pending => {
            "不存在（启用后首次启动 daemon 会自动生成 webui.token）".to_string()
        }
        WebuiTokenSource::Missing => format!(
            "文件 {} 存在但为空或无法读取（需删除或修复权限）",
            paths.webui_token().display()
        ),
    }
}

fn check_chat_entries(
    paths: &PishPaths,
    config: &Config,
    errors: &mut usize,
    warnings: &mut usize,
) {
    println!();
    println!("对话入口");

    let webui = &config.webui;
    let host = webui.bind_host();
    let local_url = webui_local_url(host, webui.port);
    let bind_display = display_bind(host, webui.port);
    let token_source = webui_token_source(paths, config);
    let token_present = token_source.is_present();

    let host_error = validate_webui_host(host);
    let port_error = (webui.port == 0).then(|| "port 必须在 1-65535 之间".to_string());
    let webui_valid = host_error.is_none() && port_error.is_none();

    if webui.enabled() {
        if let Some(reason) = host_error.or(port_error) {
            fail(
                errors,
                format!(
                    "WebUI 配置非法（{reason}）：host={:?} port={}",
                    webui.host, webui.port
                ),
            );
        } else {
            ok(format!(
                "WebUI 已启用，监听 {bind_display}，本地访问地址 {local_url}"
            ));
            if !webui.is_loopback_bind() {
                warn(
                    warnings,
                    format!("WebUI 监听非回环地址 {bind_display}，请确认网络可信并保护登录 token"),
                );
            }
        }
        match token_source {
            WebuiTokenSource::Pending => {
                warn(
                    warnings,
                    format!(
                        "WebUI 已启用，token 文件尚未生成（{}）；入口已配置，首次启动 daemon 会自动生成 token，也可设置环境变量 PISH_WEBUI_TOKEN",
                        paths.webui_token().display()
                    ),
                );
            }
            WebuiTokenSource::Missing => {
                let token_path = paths.webui_token();
                warn(
                    warnings,
                    format!(
                        "WebUI 已启用但 token 文件异常：文件 {} 存在但为空或无法读取；入口不可用，请删除该文件后执行 `pish restart` 重新生成，或设置 webui.token / 环境变量 PISH_WEBUI_TOKEN",
                        token_path.display()
                    ),
                );
            }
            source => ok(format!(
                "WebUI token 来源: {}",
                token_source_description(source, paths)
            )),
        }
    } else {
        ok("WebUI 未启用");
        println!("  监听地址: {bind_display}（本地访问: {local_url}）");
        println!(
            "  token 来源: {}",
            token_source_description(token_source, paths)
        );
    }

    if config.telegram.bot_token.trim().is_empty() {
        ok("Telegram 未启用");
    } else if config.telegram.allowed_user_id.is_none() {
        warn(
            warnings,
            "Telegram token 已设置，但缺少 telegram.allowed_user_id；在 Telegram 私聊发送 /id 获取",
        );
    } else {
        ok("Telegram 配置完整（token 与 allowed_user_id 均已设置）");
    }

    let availability = entry_availability(
        webui.enabled() && webui_valid,
        token_present,
        config.telegram.enabled(),
        config.telegram.allowed_user_id,
    );
    if availability.any() {
        let mut entries = Vec::new();
        if availability.webui {
            entries.push(format!("WebUI（{local_url}）"));
        }
        if availability.telegram {
            entries.push("Telegram".to_string());
        }
        ok(format!("可用对话入口: {}", entries.join("、")));
    } else {
        let mut missing = Vec::new();
        if !webui.enabled() {
            missing.push("WebUI 未启用");
        } else if !webui_valid {
            missing.push("WebUI host/port 配置非法");
        } else if !token_present {
            missing.push(match token_source {
                WebuiTokenSource::Missing => "WebUI token 文件存在但为空或无法读取",
                _ => "WebUI 已启用但缺少 token 来源",
            });
        }
        if !config.telegram.enabled() {
            missing.push("Telegram 未配置 token");
        } else if config.telegram.allowed_user_id.is_none() {
            missing.push("Telegram 缺少 allowed_user_id");
        }
        fail(
            errors,
            format!(
                "没有可用的对话入口（{}）。修复：运行 `pish setup` 配置 Telegram 或启用 WebUI；或运行 `pish config set webui.enabled true` 启用 WebUI 后执行 `pish restart`（daemon 未运行时用 `pish start`；首次启动会生成 webui.token，也可设置 PISH_WEBUI_TOKEN）；Telegram 需同时配置 token 和 allowed_user_id",
                missing.join("，")
            ),
        );
    }
}

// ---------------------------------------------------------------------------
// 配置与密钥安全
// ---------------------------------------------------------------------------

fn file_nonempty(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .map(|text| !text.trim().is_empty())
        .unwrap_or(false)
}

fn stored_file_secrets(paths: &PishPaths) -> Vec<String> {
    let mut found = Vec::new();
    if let Ok(text) = std::fs::read_to_string(&paths.config)
        && let Ok(value) = serde_json::from_str::<Value>(&text)
    {
        for (pointer, label) in [
            ("/api_key", "config.api_key"),
            ("/telegram/bot_token", "config.telegram.bot_token"),
            ("/webui/token", "config.webui.token"),
            (
                "/memory/embedding/api_key",
                "config.memory.embedding.api_key",
            ),
            ("/memory/rerank/api_key", "config.memory.rerank.api_key"),
        ] {
            if value
                .pointer(pointer)
                .and_then(Value::as_str)
                .is_some_and(|secret| !secret.trim().is_empty())
            {
                found.push(label.to_string());
            }
        }
    }
    if file_nonempty(&paths.webui_token()) {
        found.push("webui.token 文件".to_string());
    }
    // `ipc.token` is generated and rotated by the daemon for local IPC on
    // Windows; it is runtime state, not a user-managed plaintext secret, so it
    // is deliberately excluded from the plaintext/permission warnings.
    found
}

fn check_security(paths: &PishPaths, errors: &mut usize, warnings: &mut usize) {
    println!();
    println!("配置与密钥安全");
    let secrets = stored_file_secrets(paths);
    if secrets.is_empty() {
        ok("未在配置或 token 文件中发现明文密钥（密钥可能来自环境变量）");
    } else {
        println!("  明文密钥位置: {}", secrets.join("、"));
    }

    #[cfg(unix)]
    check_unix_permissions(paths, !secrets.is_empty(), errors, warnings);

    #[cfg(windows)]
    let _ = errors;
    #[cfg(windows)]
    if !secrets.is_empty() {
        warn(
            warnings,
            "密钥明文保存于文件，Windows 无自动文件权限收紧，请依赖用户目录 ACL 或使用环境变量（PISH_API_KEY / PISH_TELEGRAM_TOKEN / PISH_WEBUI_TOKEN）",
        );
    }
}

#[cfg(unix)]
fn check_unix_permissions(
    paths: &PishPaths,
    check_secret_files: bool,
    errors: &mut usize,
    warnings: &mut usize,
) {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    // SAFETY: `geteuid` has no preconditions and only reads the calling
    // process's effective user id.
    let euid = unsafe { libc::geteuid() };
    match std::fs::metadata(&paths.home) {
        Ok(metadata) if metadata.uid() != euid => fail(
            errors,
            format!(
                "PISH_HOME 不属于当前用户，daemon 在 Unix 上会拒绝启动: {}",
                paths.home.display()
            ),
        ),
        Ok(metadata) if metadata.permissions().mode() & 0o077 != 0 => fail(
            errors,
            format!(
                "PISH_HOME 权限不安全（{:o}），daemon 在 Unix 上会拒绝启动；请运行 chmod 700 {}",
                metadata.permissions().mode() & 0o777,
                paths.home.display()
            ),
        ),
        Ok(_) => ok(format!(
            "PISH_HOME 权限仅当前用户可访问: {}",
            paths.home.display()
        )),
        Err(err) => warn(warnings, format!("无法读取 PISH_HOME 权限: {err}")),
    }

    if check_secret_files {
        check_private_file(&paths.config, "配置文件", euid, warnings);
        let token = paths.webui_token();
        if token.exists() {
            check_private_file(&token, "WebUI token 文件", euid, warnings);
        }
    }
}

#[cfg(unix)]
fn check_private_file(path: &Path, label: &str, euid: u32, warnings: &mut usize) {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    if metadata.uid() != euid {
        warn(
            warnings,
            format!("{label} 不属于当前用户: {}", path.display()),
        );
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        warn(
            warnings,
            format!(
                "{label} 权限过宽（{:o}），包含明文密钥；请运行 chmod 600 {}",
                metadata.permissions().mode() & 0o777,
                path.display()
            ),
        );
    }
}

// ---------------------------------------------------------------------------
// 数据库只读检查
// ---------------------------------------------------------------------------

fn sqlite_sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn has_wal_sidecars(path: &Path) -> bool {
    sqlite_sidecar(path, "-wal").exists() || sqlite_sidecar(path, "-shm").exists()
}

async fn open_readonly(path: &Path) -> std::result::Result<SqlitePool, String> {
    let options = |immutable: bool| {
        SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false)
            .busy_timeout(Duration::from_secs(2))
            .immutable(immutable)
    };
    let connect = |immutable| {
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options(immutable))
    };
    match connect(false).await {
        Ok(pool) => Ok(pool),
        Err(err) => {
            // `immutable` ignores SQLite locks and WAL/SHM files, which can
            // silently show a stale database while a writer is active. Only
            // fall back when no WAL sidecars exist; otherwise report the
            // original error and let the caller retry later.
            if has_wal_sidecars(path) {
                return Err(format!(
                    "无法只读打开数据库: {err}（检测到 -wal/-shm 文件；为避免忽略 WAL 数据，未使用 immutable 回退，请停止写入或稍后重试）"
                ));
            }
            match connect(true).await {
                Ok(pool) => Ok(pool),
                Err(immutable_err) => Err(format!(
                    "无法只读打开数据库: {err}; 无 -wal/-shm 文件，immutable 重试: {immutable_err}"
                )),
            }
        }
    }
}

async fn quick_check_pool(pool: &SqlitePool) -> std::result::Result<(), String> {
    let rows: Vec<String> = sqlx::query_scalar("PRAGMA quick_check")
        .fetch_all(pool)
        .await
        .map_err(|err| format!("执行 quick_check 失败: {err}"))?;
    match rows.as_slice() {
        [only] if only.eq_ignore_ascii_case("ok") => Ok(()),
        [] => Err("quick_check 未返回结果".to_string()),
        rows => Err(format!(
            "quick_check 发现问题: {}",
            rows.iter().take(3).cloned().collect::<Vec<_>>().join("; ")
        )),
    }
}

async fn check_state_db(path: &Path) -> CheckOutcome {
    if !path.exists() {
        return CheckOutcome::Warn(format!(
            "state.db 不存在（尚未首次运行可接受）: {}",
            path.display()
        ));
    }
    if !path.is_file() {
        return CheckOutcome::Error(format!("state.db 不是文件: {}", path.display()));
    }
    let inspect = async {
        let pool = open_readonly(path).await?;
        let result = quick_check_pool(&pool).await;
        pool.close().await;
        result
    };
    match tokio::time::timeout(DB_CHECK_TIMEOUT, inspect).await {
        Ok(Ok(())) => CheckOutcome::Ok(format!(
            "state.db 完整性检查通过（只读 quick_check）: {}",
            path.display()
        )),
        Ok(Err(err)) => CheckOutcome::Error(format!(
            "state.db 完整性检查失败: {err}（{}）",
            path.display()
        )),
        Err(_) => CheckOutcome::Error(format!(
            "state.db 完整性检查超时（数据库可能被锁定）: {}",
            path.display()
        )),
    }
}

async fn check_memory_db(path: &Path) -> CheckOutcome {
    if !path.exists() {
        return CheckOutcome::Ok(format!(
            "记忆库尚未创建（首次使用记忆功能时自动初始化）: {}",
            path.display()
        ));
    }
    if !path.is_file() {
        return CheckOutcome::Error(format!("memory.db 不是文件: {}", path.display()));
    }
    let inspect = async {
        let pool = open_readonly(path).await?;
        let outcome = async {
            quick_check_pool(&pool).await?;
            let entries = match sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM memory_entries",
            )
            .fetch_one(&pool)
            .await
            {
                Ok(count) => count,
                Err(err) => {
                    let message = err.to_string();
                    if message.contains("no such table") {
                        return Ok(CheckOutcome::Warn(format!(
                            "memory.db 缺少 memory_entries 表（可能尚未初始化）: {}",
                            path.display()
                        )));
                    }
                    return Err(format!("查询记忆条数失败: {message}"));
                }
            };
            let fts_tables: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'memory_entries_fts'",
            )
            .fetch_one(&pool)
            .await
            .map_err(|err| format!("查询表结构失败: {err}"))?;
            if fts_tables == 0 {
                return Ok(CheckOutcome::Warn(format!(
                    "memory.db 缺少 FTS 表 memory_entries_fts（{entries} 条记忆，FTS 检索不可用；重启 daemon 或重建记忆库初始化）: {}",
                    path.display()
                )));
            }
            let probe = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM memory_entries_fts WHERE memory_entries_fts MATCH ?",
            )
            .bind("pishdoctorprobe")
            .fetch_one(&pool)
            .await;
            match probe {
                Ok(_) => Ok(CheckOutcome::Ok(format!(
                    "记忆库可用: memory.db 完整性检查通过，FTS 查询正常（{entries} 条记忆）"
                ))),
                Err(err) => {
                    let message = err.to_string();
                    if message.contains("no such table") {
                        Ok(CheckOutcome::Warn(format!(
                            "memory.db 缺少 FTS 表 memory_entries_fts（{entries} 条记忆）: {}",
                            path.display()
                        )))
                    } else {
                        Err(format!("FTS 查询失败: {message}"))
                    }
                }
            }
        }
        .await;
        pool.close().await;
        outcome
    };
    match tokio::time::timeout(DB_CHECK_TIMEOUT, inspect).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(err)) => {
            CheckOutcome::Error(format!("memory.db 检查失败: {err}（{}）", path.display()))
        }
        Err(_) => CheckOutcome::Error(format!(
            "memory.db 检查超时（数据库可能被锁定）: {}",
            path.display()
        )),
    }
}

fn check_databases(paths: &PishPaths, rt: &Runtime, errors: &mut usize, warnings: &mut usize) {
    println!();
    println!("存储完整性");
    let memory_db = paths.memory_db();
    let (state_outcome, memory_outcome) =
        rt.block_on(async { tokio::join!(check_state_db(&paths.db), check_memory_db(&memory_db)) });
    emit(errors, warnings, state_outcome);
    emit(errors, warnings, memory_outcome);
}

// ---------------------------------------------------------------------------
// embedding / rerank 端点探测
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum EndpointConfig {
    Disabled,
    Partial(Vec<&'static str>),
    Enabled,
}

fn endpoint_config(api_base: &str, api_key: &str, model: &str) -> EndpointConfig {
    let fields = [
        ("api_base", api_base.trim().is_empty()),
        ("api_key", api_key.trim().is_empty()),
        ("model", model.trim().is_empty()),
    ];
    let missing: Vec<&'static str> = fields
        .iter()
        .filter_map(|(name, empty)| (*empty).then_some(*name))
        .collect();
    if missing.len() == fields.len() {
        EndpointConfig::Disabled
    } else if missing.is_empty() {
        EndpointConfig::Enabled
    } else {
        EndpointConfig::Partial(missing)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HttpStatusClass {
    Ok,
    Unauthorized,
    NotFound,
    Other,
}

fn classify_http_status(status: u16) -> HttpStatusClass {
    match status {
        200..=299 => HttpStatusClass::Ok,
        401 | 403 => HttpStatusClass::Unauthorized,
        404 => HttpStatusClass::NotFound,
        _ => HttpStatusClass::Other,
    }
}

#[derive(Debug, Clone, Copy)]
enum ProbeExpect {
    Embedding { dimensions: Option<usize> },
    Rerank { documents: usize },
}

#[derive(Debug)]
enum ProbeOutcome {
    Disabled,
    Partial(Vec<&'static str>),
    Ok { status: u16 },
    Unauthorized { status: u16 },
    NotFound { status: u16 },
    HttpError { status: u16 },
    InvalidResponse { status: u16, detail: String },
    Timeout,
    ConnectFailed(String),
}

#[derive(Debug)]
enum ProbeExchangeError {
    Timeout,
    Connect(String),
    Invalid { status: u16, detail: String },
}

fn probe_for_config(mode: EndpointConfig) -> Option<ProbeOutcome> {
    match mode {
        EndpointConfig::Disabled => Some(ProbeOutcome::Disabled),
        EndpointConfig::Partial(missing) => Some(ProbeOutcome::Partial(missing)),
        EndpointConfig::Enabled => None,
    }
}

fn probe_blocked(api_base: &str, api_key: &str, model: &str, reason: &str) -> ProbeOutcome {
    match endpoint_config(api_base, api_key, model) {
        EndpointConfig::Disabled => ProbeOutcome::Disabled,
        EndpointConfig::Partial(missing) => ProbeOutcome::Partial(missing),
        EndpointConfig::Enabled => ProbeOutcome::ConnectFailed(reason.to_string()),
    }
}

fn endpoint_url(api_base: &str) -> String {
    api_base.trim().trim_end_matches('/').to_string()
}

fn validate_embedding_payload(
    value: &Value,
    expected_dimensions: Option<usize>,
) -> std::result::Result<(), String> {
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "响应 JSON 缺少 data 数组".to_string())?;
    if data.is_empty() {
        return Err("响应 data 数组为空".to_string());
    }
    for (position, item) in data.iter().enumerate() {
        let embedding = item
            .get("embedding")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("data[{position}] 缺少 embedding 数组"))?;
        if embedding.is_empty() {
            return Err(format!("data[{position}] 的 embedding 向量为空"));
        }
        if embedding.iter().any(|value| !value.is_number()) {
            return Err(format!("data[{position}] 的 embedding 向量包含非数字元素"));
        }
        if let Some(expected) = expected_dimensions
            && embedding.len() != expected
        {
            return Err(format!(
                "data[{position}] 的 embedding 向量长度为 {}，与配置的 dimensions={expected} 不一致",
                embedding.len()
            ));
        }
    }
    Ok(())
}

fn validate_rerank_payload(value: &Value, documents_len: usize) -> std::result::Result<(), String> {
    let results = value
        .get("results")
        .and_then(Value::as_array)
        .or_else(|| value.get("data").and_then(Value::as_array))
        .or_else(|| value.as_array())
        .ok_or_else(|| "响应 JSON 缺少 results 数组".to_string())?;
    if results.is_empty() {
        return Err("响应 results 数组为空".to_string());
    }
    for (position, item) in results.iter().enumerate() {
        let index = item
            .get("index")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("results[{position}] 缺少数字 index"))?;
        if index as usize >= documents_len {
            return Err(format!(
                "results[{position}] 的 index={index} 越界（探测只发送 {documents_len} 个文档）"
            ));
        }
        if item
            .get("relevance_score")
            .or_else(|| item.get("score"))
            .and_then(Value::as_f64)
            .is_none()
        {
            return Err(format!(
                "results[{position}] 缺少数值 relevance_score 或 score"
            ));
        }
    }
    Ok(())
}

async fn read_limited_body(
    response: reqwest::Response,
) -> std::result::Result<Vec<u8>, ProbeExchangeError> {
    use futures::StreamExt;
    let status = response.status().as_u16();
    if let Some(length) = response.content_length()
        && length > PROBE_BODY_LIMIT as u64
    {
        return Err(ProbeExchangeError::Invalid {
            status,
            detail: format!(
                "响应体过大（{length} 字节，超过 {} KB 限制）",
                PROBE_BODY_LIMIT / 1024
            ),
        });
    }
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| {
            if err.is_timeout() {
                ProbeExchangeError::Timeout
            } else {
                ProbeExchangeError::Invalid {
                    status,
                    detail: format!("读取响应体失败: {}", err.without_url()),
                }
            }
        })?;
        if bytes.len().saturating_add(chunk.len()) > PROBE_BODY_LIMIT {
            return Err(ProbeExchangeError::Invalid {
                status,
                detail: format!("响应体超过 {} KB 限制", PROBE_BODY_LIMIT / 1024),
            });
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn send_probe(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    body: &Value,
    expect: ProbeExpect,
) -> ProbeOutcome {
    let exchange = async {
        let response = client
            .post(url)
            .bearer_auth(api_key)
            .json(body)
            .send()
            .await
            .map_err(|err| {
                if err.is_timeout() {
                    ProbeExchangeError::Timeout
                } else {
                    ProbeExchangeError::Connect(err.without_url().to_string())
                }
            })?;
        let status = response.status().as_u16();
        match classify_http_status(status) {
            HttpStatusClass::Ok => {
                let bytes = read_limited_body(response).await?;
                let value: Value =
                    serde_json::from_slice(&bytes).map_err(|err| ProbeExchangeError::Invalid {
                        status,
                        detail: format!(
                            "响应不是有效 JSON（{}），可能是 HTML 登录页或错误页面",
                            crate::memory_bank::single_line(&err.to_string())
                        ),
                    })?;
                let validated = match expect {
                    ProbeExpect::Embedding { dimensions } => {
                        validate_embedding_payload(&value, dimensions)
                    }
                    ProbeExpect::Rerank { documents } => validate_rerank_payload(&value, documents),
                };
                validated.map_err(|detail| ProbeExchangeError::Invalid { status, detail })?;
                Ok::<ProbeOutcome, ProbeExchangeError>(ProbeOutcome::Ok { status })
            }
            HttpStatusClass::Unauthorized => Ok(ProbeOutcome::Unauthorized { status }),
            HttpStatusClass::NotFound => Ok(ProbeOutcome::NotFound { status }),
            HttpStatusClass::Other => Ok(ProbeOutcome::HttpError { status }),
        }
    };
    match tokio::time::timeout(PROBE_TIMEOUT, exchange).await {
        Err(_) => ProbeOutcome::Timeout,
        Ok(Ok(outcome)) => outcome,
        Ok(Err(ProbeExchangeError::Timeout)) => ProbeOutcome::Timeout,
        Ok(Err(ProbeExchangeError::Connect(reason))) => ProbeOutcome::ConnectFailed(reason),
        Ok(Err(ProbeExchangeError::Invalid { status, detail })) => {
            ProbeOutcome::InvalidResponse { status, detail }
        }
    }
}

async fn probe_embedding(client: &reqwest::Client, settings: &EmbeddingSettings) -> ProbeOutcome {
    let mode = endpoint_config(&settings.api_base, &settings.api_key, &settings.model);
    if let Some(outcome) = probe_for_config(mode) {
        return outcome;
    }
    let url = endpoint_url(&settings.api_base);
    let dimensions = settings.dimensions.filter(|value| *value > 0);
    let mut body = json!({
        "model": settings.model.trim(),
        "input": ["pish doctor probe"],
    });
    if let Some(dimensions) = dimensions {
        body["dimensions"] = json!(dimensions);
    }
    send_probe(
        client,
        &url,
        settings.api_key.trim(),
        &body,
        ProbeExpect::Embedding { dimensions },
    )
    .await
}

async fn probe_rerank(client: &reqwest::Client, settings: &RerankSettings) -> ProbeOutcome {
    let mode = endpoint_config(&settings.api_base, &settings.api_key, &settings.model);
    if let Some(outcome) = probe_for_config(mode) {
        return outcome;
    }
    let url = endpoint_url(&settings.api_base);
    let body = json!({
        "model": settings.model.trim(),
        "query": "pish doctor probe",
        "documents": ["pish doctor probe"],
        "top_n": 1,
    });
    send_probe(
        client,
        &url,
        settings.api_key.trim(),
        &body,
        ProbeExpect::Rerank { documents: 1 },
    )
    .await
}

struct ProbeLabels<'a> {
    prefix: &'a str,
    url: &'a str,
    feature: &'a str,
    fallback: &'a str,
    path_hint: &'a str,
}

fn report_probe(
    labels: ProbeLabels<'_>,
    outcome: ProbeOutcome,
    errors: &mut usize,
    warnings: &mut usize,
) {
    let ProbeLabels {
        prefix,
        url,
        feature,
        fallback,
        path_hint,
    } = labels;
    match outcome {
        ProbeOutcome::Disabled => ok(format!(
            "{prefix} 未启用，{feature}关闭，当前仅使用{fallback}"
        )),
        ProbeOutcome::Partial(missing) => {
            let fields = missing
                .iter()
                .map(|field| format!("{prefix}.{field}"))
                .collect::<Vec<_>>()
                .join("、");
            warn(
                warnings,
                format!(
                    "{prefix} 配置不完整（缺少 {fields}），{feature}不会启用、仅使用{fallback}；补齐后重启 daemon"
                ),
            );
        }
        ProbeOutcome::Ok { status } => ok(format!("{prefix} 端点探测成功（HTTP {status}）: {url}")),
        ProbeOutcome::Unauthorized { status } => fail(
            errors,
            format!("{prefix} 鉴权失败（HTTP {status}），检查 {prefix}.api_key: {url}"),
        ),
        ProbeOutcome::NotFound { status } => fail(
            errors,
            format!(
                "{prefix} 返回 HTTP {status}，{prefix}.api_base 可能少了或多了路径；api_base 必须是完整 URL（不自动追加路径{path_hint}）: {url}"
            ),
        ),
        ProbeOutcome::HttpError { status } => fail(
            errors,
            format!(
                "{prefix} 端点返回异常状态 HTTP {status}，检查 {prefix}.api_base、model、api_key 与端点兼容性: {url}"
            ),
        ),
        ProbeOutcome::InvalidResponse { status, detail } => fail(
            errors,
            format!(
                "{prefix} 端点返回 HTTP {status} 但响应格式不符合预期（{detail}），{feature}运行时无法使用并会自动降级为{fallback}；检查 {prefix}.api_base 是否指向正确的接口、model 是否兼容{path_hint}: {url}"
            ),
        ),
        ProbeOutcome::Timeout => warn(
            warnings,
            format!(
                "{prefix} 探测超时（{} 秒，与运行时查询超时一致），{feature}在运行时也会超时并自动降级为{fallback}；检查端点可达性、网络或代理: {url}",
                PROBE_TIMEOUT.as_secs()
            ),
        ),
        ProbeOutcome::ConnectFailed(reason) => warn(
            warnings,
            format!(
                "{prefix} 无法连接（{reason}），{feature}会自动降级为{fallback}；检查 api_base、网络或代理: {url}"
            ),
        ),
    }
}

fn check_endpoints(config: &Config, rt: &Runtime, errors: &mut usize, warnings: &mut usize) {
    println!();
    println!("记忆检索端点");
    let embedding = &config.memory.embedding;
    let rerank = &config.memory.rerank;

    let built = reqwest::Client::builder()
        .timeout(PROBE_TIMEOUT)
        .connect_timeout(PROBE_TIMEOUT)
        .build();
    let (embedding_outcome, rerank_outcome) = match built {
        Ok(client) => rt.block_on(async {
            tokio::join!(
                probe_embedding(&client, embedding),
                probe_rerank(&client, rerank)
            )
        }),
        Err(err) => {
            let reason = format!("HTTP 客户端初始化失败: {err}");
            (
                probe_blocked(
                    &embedding.api_base,
                    &embedding.api_key,
                    &embedding.model,
                    &reason,
                ),
                probe_blocked(&rerank.api_base, &rerank.api_key, &rerank.model, &reason),
            )
        }
    };

    report_probe(
        ProbeLabels {
            prefix: "memory.embedding",
            url: &endpoint_url(&embedding.api_base),
            feature: "语义向量检索",
            fallback: "关键词检索",
            path_hint: "，例如 /v1/embeddings",
        },
        embedding_outcome,
        errors,
        warnings,
    );
    report_probe(
        ProbeLabels {
            prefix: "memory.rerank",
            url: &endpoint_url(&rerank.api_base),
            feature: "重排序",
            fallback: "融合排序",
            path_hint: "，例如 /v1/rerank 或 /v1/reranks",
        },
        rerank_outcome,
        errors,
        warnings,
    );
}

// ---------------------------------------------------------------------------
// cron 健康
// ---------------------------------------------------------------------------

struct CronDbInfo {
    open_incidents: Option<i64>,
    failed_recent: Option<i64>,
    unknown_recent: Option<i64>,
}

fn is_missing_table(message: &str) -> bool {
    message.to_ascii_lowercase().contains("no such table")
}

async fn query_count_opt(
    pool: &SqlitePool,
    sql: &'static str,
    bind: Option<&str>,
) -> std::result::Result<Option<i64>, String> {
    let mut query = sqlx::query_scalar::<_, i64>(sql);
    if let Some(value) = bind {
        query = query.bind(value);
    }
    match query.fetch_one(pool).await {
        Ok(count) => Ok(Some(count)),
        Err(err) => {
            let message = err.to_string();
            if is_missing_table(&message) {
                Ok(None)
            } else {
                Err(message)
            }
        }
    }
}

async fn inspect_cron_db(path: &Path) -> std::result::Result<CronDbInfo, String> {
    let pool = open_readonly(path).await?;
    let result = async {
        quick_check_pool(&pool).await?;
        let open_incidents = query_count_opt(
            &pool,
            "SELECT COUNT(*) FROM cron_incidents WHERE state IN ('detected', 'alerted')",
            None,
        )
        .await?;
        let cutoff = (chrono::Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
        let failed_recent = query_count_opt(
            &pool,
            "SELECT COUNT(*) FROM cron_executions WHERE status = 'failed' AND claimed_at >= ?",
            Some(&cutoff),
        )
        .await?;
        let unknown_recent = query_count_opt(
            &pool,
            "SELECT COUNT(*) FROM cron_executions WHERE status = 'unknown' AND claimed_at >= ?",
            Some(&cutoff),
        )
        .await?;
        Ok(CronDbInfo {
            open_incidents,
            failed_recent,
            unknown_recent,
        })
    }
    .await;
    pool.close().await;
    result
}

fn is_legacy_job_shape(value: &Value) -> bool {
    value.get("id").is_none() || value.get("schedule").is_some_and(Value::is_string)
}

fn summarize_error(text: &str) -> String {
    crate::memory_bank::clip_chars(&crate::memory_bank::single_line(text), 160)
}

fn cron_job_status_issues(file: &CronJobsFile) -> Vec<String> {
    let mut issues = Vec::new();
    for job in &file.jobs {
        if job.effective_state() == "error" {
            let detail = job
                .last_error
                .as_deref()
                .map(summarize_error)
                .unwrap_or_else(|| "未知错误".to_string());
            issues.push(format!(
                "cron 任务 {} ({}) 状态异常: {detail}",
                job.name, job.id
            ));
            continue;
        }
        if matches!(job.last_status.as_deref(), Some("error" | "failed")) {
            let detail = job
                .last_error
                .as_deref()
                .map(summarize_error)
                .unwrap_or_else(|| "无错误详情".to_string());
            if job.failure_streak > 0 {
                issues.push(format!(
                    "cron 任务 {} ({}) 最近运行失败（连续 {} 次）: {detail}",
                    job.name, job.id, job.failure_streak
                ));
            } else {
                issues.push(format!(
                    "cron 任务 {} ({}) 最近运行失败: {detail}",
                    job.name, job.id
                ));
            }
        }
    }
    issues
}

fn check_cron_jobs(
    paths: &PishPaths,
    config: &Config,
    zone: Option<JobZone>,
    errors: &mut usize,
    warnings: &mut usize,
) {
    let jobs_path = paths.home.join("cron").join("jobs.json");
    let text = match std::fs::read_to_string(&jobs_path) {
        Ok(text) => text,
        Err(err) => {
            fail(
                errors,
                format!("读取 cron/jobs.json 失败（{}）: {err}", jobs_path.display()),
            );
            return;
        }
    };
    if text.trim().is_empty() {
        ok("cron/jobs.json 为空（无定时任务）");
        return;
    }
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(err) => {
            fail(
                errors,
                format!("解析 cron/jobs.json 失败（{}）: {err}", jobs_path.display()),
            );
            return;
        }
    };
    let Some(zone) = zone else {
        return;
    };
    let legacy = value
        .get("jobs")
        .and_then(Value::as_array)
        .is_some_and(|jobs| jobs.iter().any(is_legacy_job_shape));
    let file = if legacy {
        match crate::cron::legacy::migrate_file(&value, zone) {
            Ok(file) => {
                warn(warnings, "cron/jobs.json 为旧格式；daemon 启动时会自动迁移");
                file
            }
            Err(err) => {
                fail(
                    errors,
                    format!(
                        "cron/jobs.json 旧格式检查失败（{}）: {err:#}",
                        jobs_path.display()
                    ),
                );
                return;
            }
        }
    } else {
        match serde_json::from_value::<CronJobsFile>(value) {
            Ok(mut file) => {
                for job in &mut file.jobs {
                    normalize_record(job, zone);
                }
                file
            }
            Err(err) => {
                fail(
                    errors,
                    format!("解析 cron/jobs.json 失败（{}）: {err}", jobs_path.display()),
                );
                return;
            }
        }
    };

    if file.jobs.is_empty() {
        ok("cron 任务配置为空（无定时任务）");
        return;
    }
    let issues = crate::cron::scheduler::doctor_report(
        &file.jobs,
        &config.cron,
        config.telegram.enabled(),
        &paths.home.join("scripts"),
    );
    if issues.is_empty() {
        ok(format!(
            "cron 任务配置检查通过（{} 个任务）",
            file.jobs.len()
        ));
    } else {
        for issue in issues.iter().take(10) {
            warn(warnings, format!("cron 任务配置: {issue}"));
        }
        if issues.len() > 10 {
            warn(
                warnings,
                format!(
                    "cron 任务还有 {} 个问题未列出；在会话中执行 cronjob_manage action=doctor 查看全部",
                    issues.len() - 10
                ),
            );
        }
    }
    for issue in cron_job_status_issues(&file) {
        warn(warnings, issue);
    }
}

fn cron_heartbeat_warning(paths: &PishPaths, now: i64) -> Option<String> {
    let path = paths.home.join("cron").join("ticker_heartbeat");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Some(format!(
                "cron 有任务数据但缺少调度器心跳文件 {}；daemon 可能刚启动或 cron ticker 未运行，稍后重试或查看日志（daemon 已运行时可执行 `pish restart`）",
                path.display()
            ));
        }
        Err(err) => {
            return Some(format!(
                "无法读取 cron 调度器心跳文件 {}: {err}；cron ticker 状态未知",
                path.display()
            ));
        }
    };
    let Some(stamp) = text
        .split_whitespace()
        .next()
        .and_then(|value| value.parse::<i64>().ok())
    else {
        return Some(format!(
            "cron 调度器心跳文件 {} 格式无效（应为“时间戳 pid”）；cron ticker 可能异常",
            path.display()
        ));
    };
    let age = now.saturating_sub(stamp);
    if age > CRON_HEARTBEAT_FRESH_SECONDS {
        return Some(format!(
            "cron 调度器心跳已过期（{age} 秒未更新，超过 {CRON_HEARTBEAT_FRESH_SECONDS} 秒阈值；{}）；cron ticker 可能卡住，查看日志并考虑 `pish restart`",
            path.display()
        ));
    }
    None
}

fn check_cron(
    paths: &PishPaths,
    config: &Config,
    rt: &Runtime,
    daemon_running: bool,
    errors: &mut usize,
    warnings: &mut usize,
) {
    println!();
    println!("定时任务");
    let jobs_path = paths.home.join("cron").join("jobs.json");
    let db_path = crate::cron::store::db_path(paths);
    let has_jobs = jobs_path.is_file();
    let has_db = db_path.is_file();
    let zone = match JobZone::from_config(config.cron.timezone.as_deref()) {
        Ok(zone) => Some(zone),
        Err(err) => {
            fail(errors, format!("cron.timezone 配置非法: {err:#}"));
            None
        }
    };
    if !has_jobs && !has_db {
        if zone.is_some() {
            ok("未配置定时任务（无 cron 数据）");
        }
        return;
    }
    if has_jobs {
        check_cron_jobs(paths, config, zone, errors, warnings);
    }

    if has_db {
        match rt.block_on(tokio::time::timeout(
            DB_CHECK_TIMEOUT,
            inspect_cron_db(&db_path),
        )) {
            Ok(Ok(info)) => {
                ok(format!("cron.db 完整性检查通过: {}", db_path.display()));
                let mut missing = Vec::new();
                if info.open_incidents.is_none() {
                    missing.push("cron_incidents");
                }
                if info.failed_recent.is_none() || info.unknown_recent.is_none() {
                    missing.push("cron_executions");
                }
                if !missing.is_empty() {
                    warn(
                        warnings,
                        format!(
                            "cron.db 缺少表 {}（可能尚未初始化或版本过旧）: {}",
                            missing.join("、"),
                            db_path.display()
                        ),
                    );
                }
                let mut abnormal = false;
                if let Some(count) = info.open_incidents
                    && count > 0
                {
                    abnormal = true;
                    warn(
                        warnings,
                        format!(
                            "cron 有 {count} 个未解决的故障事件（incident）；在会话中执行 cronjob_manage action=incidents 查看，或 action=doctor 检查任务配置"
                        ),
                    );
                }
                let failed = info.failed_recent.unwrap_or(0);
                let unknown = info.unknown_recent.unwrap_or(0);
                if failed > 0 || unknown > 0 {
                    abnormal = true;
                    warn(
                        warnings,
                        format!(
                            "cron 最近 24 小时有 {failed} 次失败、{unknown} 次 unknown 运行；用 cronjob_manage action=runs 查看详情"
                        ),
                    );
                }
                if !abnormal && missing.is_empty() {
                    ok("cron 运行记录正常（近 24 小时无失败/unknown，无未解决 incident）");
                }
            }
            Ok(Err(err)) => fail(
                errors,
                format!(
                    "cron.db 完整性或读取检查失败: {err}（{}）",
                    db_path.display()
                ),
            ),
            Err(_) => fail(
                errors,
                format!(
                    "cron.db 检查超时（数据库可能被长时间锁定）: {}",
                    db_path.display()
                ),
            ),
        }
    }

    if daemon_running {
        match cron_heartbeat_warning(paths, chrono::Utc::now().timestamp()) {
            Some(message) => warn(warnings, message),
            None => ok(format!(
                "cron 调度器心跳正常: {}",
                paths.home.join("cron").join("ticker_heartbeat").display()
            )),
        }
    }
}

#[cfg(target_os = "linux")]
fn systemd_enabled() -> bool {
    std::process::Command::new("systemctl")
        .args(["is-enabled", "pish.service"])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_config_classifies_disabled_partial_enabled() {
        assert_eq!(endpoint_config("", "", ""), EndpointConfig::Disabled);
        assert_eq!(
            endpoint_config("http://x/v1/embeddings", "key", "model"),
            EndpointConfig::Enabled
        );
        assert_eq!(
            endpoint_config("http://x/v1/embeddings", "key", ""),
            EndpointConfig::Partial(vec!["model"])
        );
        assert_eq!(
            endpoint_config("", "key", "model"),
            EndpointConfig::Partial(vec!["api_base"])
        );
    }

    #[test]
    fn probe_status_classification_matches_contract() {
        assert_eq!(classify_http_status(200), HttpStatusClass::Ok);
        assert_eq!(classify_http_status(204), HttpStatusClass::Ok);
        assert_eq!(classify_http_status(401), HttpStatusClass::Unauthorized);
        assert_eq!(classify_http_status(403), HttpStatusClass::Unauthorized);
        assert_eq!(classify_http_status(404), HttpStatusClass::NotFound);
        assert_eq!(classify_http_status(400), HttpStatusClass::Other);
        assert_eq!(classify_http_status(500), HttpStatusClass::Other);
    }

    #[test]
    fn probe_timeout_matches_runtime_query_timeout() {
        assert_eq!(PROBE_TIMEOUT, Duration::from_secs(2));
    }

    #[test]
    fn webui_token_source_prefers_env_then_config_then_file() {
        assert_eq!(
            resolve_webui_token_source("cfg", Some("env"), Some("file"), false),
            WebuiTokenSource::Env
        );
        assert_eq!(
            resolve_webui_token_source("cfg", Some("  "), Some("file"), false),
            WebuiTokenSource::Config
        );
        assert_eq!(
            resolve_webui_token_source("  ", None, Some("file"), false),
            WebuiTokenSource::File
        );
        assert_eq!(
            resolve_webui_token_source("  ", None, Some("  "), false),
            WebuiTokenSource::Missing
        );
    }

    #[test]
    fn webui_token_source_distinguishes_pending_from_invalid_file() {
        assert_eq!(
            resolve_webui_token_source("", None, None, true),
            WebuiTokenSource::Pending
        );
        assert_eq!(
            resolve_webui_token_source("", None, None, false),
            WebuiTokenSource::Missing
        );
        assert_eq!(
            resolve_webui_token_source("", Some(" "), Some("  "), true),
            WebuiTokenSource::Pending
        );
        assert!(WebuiTokenSource::Pending.is_present());
        assert!(!WebuiTokenSource::Missing.is_present());

        let dir = temp_dir("webui-token-file");
        let path = dir.join("webui.token");
        assert_eq!(read_webui_token_file(&path), (None, true));
        std::fs::write(&path, "  ").unwrap();
        assert_eq!(
            read_webui_token_file(&path),
            (Some("  ".to_string()), false)
        );
        std::fs::write(&path, "secret").unwrap();
        assert_eq!(
            read_webui_token_file(&path),
            (Some("secret".to_string()), false)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chat_entry_availability_requires_token_and_user_id() {
        assert!(entry_availability(true, true, false, None).webui);
        assert!(
            entry_availability(true, WebuiTokenSource::Pending.is_present(), false, None).any()
        );
        assert!(!entry_availability(true, false, false, None).any());
        assert!(entry_availability(false, false, true, Some(42)).telegram);
        assert!(!entry_availability(false, false, true, None).any());
        assert!(entry_availability(true, true, true, Some(42)).any());
    }

    #[test]
    fn webui_host_validation_accepts_common_hosts() {
        assert!(validate_webui_host("127.0.0.1").is_none());
        assert!(validate_webui_host("localhost").is_none());
        assert!(validate_webui_host("::1").is_none());
        assert!(validate_webui_host("agent.example.com").is_none());
        assert!(validate_webui_host("my-host").is_none());
        assert!(validate_webui_host("").is_some());
        assert!(validate_webui_host("http://127.0.0.1").is_some());
        assert!(validate_webui_host("a b").is_some());
        assert!(validate_webui_host("-bad").is_some());
        assert!(validate_webui_host("bad_underscore").is_some());
        assert!(validate_webui_host("foo/bar").is_some());
    }

    #[test]
    fn webui_local_url_rewrites_wildcard_binds() {
        assert_eq!(webui_local_url("0.0.0.0", 8787), "http://127.0.0.1:8787");
        assert_eq!(webui_local_url("127.0.0.1", 8787), "http://127.0.0.1:8787");
        assert_eq!(webui_local_url("::", 8787), "http://[::1]:8787");
        assert_eq!(webui_local_url("::1", 9000), "http://[::1]:9000");
        assert_eq!(
            webui_local_url("agent.example.com", 80),
            "http://agent.example.com:80"
        );
        assert_eq!(display_bind("::1", 8787), "[::1]:8787");
    }

    #[test]
    fn legacy_cron_job_shape_detection() {
        assert!(is_legacy_job_shape(&json!({"schedule": "every 5m"})));
        assert!(is_legacy_job_shape(
            &json!({"schedule": {"kind": "interval"}})
        ));
        assert!(!is_legacy_job_shape(&json!({
            "id": "abc",
            "schedule": {"kind": "interval"}
        })));
    }

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pish-doctor-test-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn test_paths(root: &Path) -> PishPaths {
        PishPaths {
            home: root.to_path_buf(),
            config: root.join("config.json"),
            db: root.join("state.db"),
            lock: root.join("pish.lock"),
            socket: root.join("pish.sock"),
            logs: root.join("logs"),
            memories: root.join("memories"),
            skills: root.join("skills"),
            attachments: root.join("attachments"),
        }
    }

    #[tokio::test]
    async fn state_db_missing_warns_and_corrupt_fails() {
        let dir = temp_dir("state");
        let path = dir.join("state.db");
        assert!(matches!(check_state_db(&path).await, CheckOutcome::Warn(_)));
        std::fs::write(&path, b"not a sqlite database").unwrap();
        assert!(matches!(
            check_state_db(&path).await,
            CheckOutcome::Error(_)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn memory_db_check_validates_fts_read_only() {
        let dir = temp_dir("memory");
        let path = dir.join("memory.db");
        assert!(matches!(check_memory_db(&path).await, CheckOutcome::Ok(_)));

        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        for statement in [
            "CREATE TABLE memory_entries (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, description TEXT NOT NULL, content TEXT NOT NULL, updated_at INTEGER NOT NULL)",
            "CREATE VIRTUAL TABLE memory_entries_fts USING fts5(name, description, content, tokenize = 'trigram')",
            "INSERT INTO memory_entries (name, description, content, updated_at) VALUES ('n', 'd', 'hello world', 1)",
            "INSERT INTO memory_entries_fts(rowid, name, description, content) VALUES (1, 'n', 'd', 'hello world')",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        pool.close().await;

        match check_memory_db(&path).await {
            CheckOutcome::Ok(message) => assert!(message.contains("1 条记忆"), "{message}"),
            other => panic!("expected ok, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn spawn_mock_response(
        status: u16,
        content_type: &'static str,
        payload: String,
    ) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 16 * 1024];
            let mut len = 0usize;
            let head_end = loop {
                if len == buf.len() {
                    return;
                }
                let Ok(n) = socket.read(&mut buf[len..]).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                len += n;
                if let Some(pos) = buf[..len].windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos;
                }
            };
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let content_length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            let total = head_end + 4 + content_length;
            while len < total && len < buf.len() {
                let Ok(n) = socket.read(&mut buf[len..]).await else {
                    break;
                };
                if n == 0 {
                    break;
                }
                len += n;
            }
            let reason = match status {
                200 => "OK",
                401 => "Unauthorized",
                404 => "Not Found",
                500 => "Internal Server Error",
                _ => "Status",
            };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        });
        (format!("http://{addr}"), handle)
    }

    fn probe_client() -> reqwest::Client {
        reqwest::Client::builder()
            .timeout(PROBE_TIMEOUT)
            .connect_timeout(PROBE_TIMEOUT)
            .build()
            .unwrap()
    }

    async fn mock_embedding_probe(
        status: u16,
        content_type: &'static str,
        payload: String,
        dimensions: Option<usize>,
    ) -> ProbeOutcome {
        let (base, handle) = spawn_mock_response(status, content_type, payload).await;
        let settings = EmbeddingSettings {
            api_base: format!("{base}/v1/embeddings"),
            api_key: "test-key".to_string(),
            model: "test-model".to_string(),
            dimensions,
        };
        let outcome = probe_embedding(&probe_client(), &settings).await;
        handle.abort();
        outcome
    }

    async fn mock_rerank_probe(
        status: u16,
        content_type: &'static str,
        payload: String,
    ) -> ProbeOutcome {
        let (base, handle) = spawn_mock_response(status, content_type, payload).await;
        let settings = RerankSettings {
            api_base: format!("{base}/v1/rerank"),
            api_key: "test-key".to_string(),
            model: "test-model".to_string(),
        };
        let outcome = probe_rerank(&probe_client(), &settings).await;
        handle.abort();
        outcome
    }

    #[tokio::test]
    async fn embedding_probe_validates_response_body_and_dimensions() {
        let valid = mock_embedding_probe(
            200,
            "application/json",
            json!({"data": [{"index": 0, "embedding": [0.1, 0.2, 0.3]}]}).to_string(),
            Some(3),
        )
        .await;
        assert!(
            matches!(valid, ProbeOutcome::Ok { status: 200 }),
            "{valid:?}"
        );

        let html = mock_embedding_probe(
            200,
            "text/html",
            "<html><body>login</body></html>".to_string(),
            None,
        )
        .await;
        match html {
            ProbeOutcome::InvalidResponse {
                status: 200,
                detail,
            } => {
                assert!(detail.contains("JSON"), "{detail}");
            }
            other => panic!("expected invalid response, got {other:?}"),
        }

        let missing = mock_embedding_probe(
            200,
            "application/json",
            json!({"data": [{"index": 0}]}).to_string(),
            None,
        )
        .await;
        match missing {
            ProbeOutcome::InvalidResponse { detail, .. } => {
                assert!(detail.contains("embedding"), "{detail}");
            }
            other => panic!("expected invalid response, got {other:?}"),
        }

        let mismatch = mock_embedding_probe(
            200,
            "application/json",
            json!({"data": [{"index": 0, "embedding": [0.1, 0.2, 0.3]}]}).to_string(),
            Some(4),
        )
        .await;
        match mismatch {
            ProbeOutcome::InvalidResponse { detail, .. } => {
                assert!(detail.contains("dimensions=4"), "{detail}");
            }
            other => panic!("expected invalid response, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn rerank_probe_validates_response_body() {
        let valid = mock_rerank_probe(
            200,
            "application/json",
            json!({"results": [{"index": 0, "relevance_score": 0.7}]}).to_string(),
        )
        .await;
        assert!(
            matches!(valid, ProbeOutcome::Ok { status: 200 }),
            "{valid:?}"
        );

        let html = mock_rerank_probe(
            200,
            "text/html",
            "<html><body>sign in</body></html>".to_string(),
        )
        .await;
        match html {
            ProbeOutcome::InvalidResponse {
                status: 200,
                detail,
            } => {
                assert!(detail.contains("JSON"), "{detail}");
            }
            other => panic!("expected invalid response, got {other:?}"),
        }

        let missing = mock_rerank_probe(
            200,
            "application/json",
            json!({"scores": [0.7]}).to_string(),
        )
        .await;
        match missing {
            ProbeOutcome::InvalidResponse { detail, .. } => {
                assert!(detail.contains("results"), "{detail}");
            }
            other => panic!("expected invalid response, got {other:?}"),
        }

        let empty =
            mock_rerank_probe(200, "application/json", json!({"results": []}).to_string()).await;
        assert!(
            matches!(empty, ProbeOutcome::InvalidResponse { .. }),
            "{empty:?}"
        );
    }

    fn job_json(
        id: &str,
        status: Option<&str>,
        streak: u32,
        state: &str,
        last_error: &str,
    ) -> Value {
        json!({
            "id": id,
            "name": format!("name-{id}"),
            "prompt": "check",
            "schedule": {"kind": "interval", "seconds": 300, "display": "every 5m"},
            "enabled": state != "error",
            "state": state,
            "next_run_at": "2099-01-01T00:00:00+00:00",
            "deliver": "local",
            "last_status": status,
            "last_error": last_error,
            "failure_streak": streak
        })
    }

    fn parse_jobs_file(value: Value, zone: JobZone) -> CronJobsFile {
        let mut file = serde_json::from_value::<CronJobsFile>(value).unwrap();
        for job in &mut file.jobs {
            normalize_record(job, zone);
        }
        file
    }

    #[test]
    fn cron_job_status_issues_cover_error_status_streak_and_state() {
        let zone = JobZone::from_config(Some("UTC")).unwrap();
        let file = parse_jobs_file(
            json!({"version": 1, "jobs": [
                job_json("err", Some("error"), 3, "scheduled", "boom"),
                job_json("zero", Some("error"), 0, "scheduled", "old failure"),
                job_json("legacy-failed", Some("failed"), 2, "scheduled", "legacy boom"),
                job_json("bad-state", Some("ok"), 0, "error", "schedule broken"),
                job_json("healthy", Some("ok"), 0, "scheduled", "")
            ]}),
            zone,
        );
        let issues = cron_job_status_issues(&file);
        assert_eq!(issues.len(), 4, "{issues:?}");
        assert!(
            issues.iter().any(|issue| issue.contains("name-err")
                && issue.contains("连续 3 次")
                && issue.contains("boom")),
            "{issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|issue| issue.contains("name-zero") && issue.contains("最近运行失败:")),
            "{issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|issue| issue.contains("name-legacy-failed") && issue.contains("连续 2 次")),
            "{issues:?}"
        );
        assert!(
            issues.iter().any(|issue| issue.contains("name-bad-state")
                && issue.contains("状态异常: schedule broken")),
            "{issues:?}"
        );
    }

    #[test]
    fn check_cron_jobs_warns_on_legacy_failure_status_and_error_state() {
        let dir = temp_dir("cron-jobs-legacy");
        let paths = test_paths(&dir);
        std::fs::create_dir_all(dir.join("cron")).unwrap();
        let legacy = json!({
            "jobs": [
                {
                    "name": "legacy-fail",
                    "schedule": "every 5m",
                    "prompt": "check",
                    "deliver": "local",
                    "enabled": true,
                    "next_run": "2099-01-01T00:00:00+00:00",
                    "last_status": "error"
                },
                {
                    "name": "legacy-broken",
                    "schedule": "not a schedule",
                    "prompt": "check",
                    "deliver": "local",
                    "enabled": true
                }
            ]
        });
        std::fs::write(dir.join("cron").join("jobs.json"), legacy.to_string()).unwrap();
        let config = Config::default();
        let zone = Some(JobZone::from_config(Some("UTC")).unwrap());
        let mut errors = 0usize;
        let mut warnings = 0usize;
        check_cron_jobs(&paths, &config, zone, &mut errors, &mut warnings);
        assert_eq!(errors, 0);
        assert!(warnings >= 4, "warnings={warnings}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_cron_jobs_warns_on_new_format_last_status_error() {
        let dir = temp_dir("cron-jobs-error");
        let paths = test_paths(&dir);
        std::fs::create_dir_all(dir.join("cron")).unwrap();
        let file = json!({
            "version": 1,
            "jobs": [job_json("err", Some("error"), 2, "scheduled", "boom")]
        });
        std::fs::write(dir.join("cron").join("jobs.json"), file.to_string()).unwrap();
        let config = Config::default();
        let zone = Some(JobZone::from_config(Some("UTC")).unwrap());
        let mut errors = 0usize;
        let mut warnings = 0usize;
        check_cron_jobs(&paths, &config, zone, &mut errors, &mut warnings);
        assert_eq!(errors, 0);
        assert_eq!(warnings, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cron_timezone_checked_without_cron_data() {
        let dir = temp_dir("cron-tz");
        let paths = test_paths(&dir);
        let rt = Runtime::new().unwrap();
        let mut config = Config::default();
        config.cron.timezone = Some("Not/AZone".to_string());
        let mut errors = 0usize;
        let mut warnings = 0usize;
        check_cron(&paths, &config, &rt, false, &mut errors, &mut warnings);
        assert_eq!(errors, 1);
        assert_eq!(warnings, 0);

        config.cron.timezone = Some("Asia/Shanghai".to_string());
        let mut errors = 0usize;
        let mut warnings = 0usize;
        check_cron(&paths, &config, &rt, false, &mut errors, &mut warnings);
        assert_eq!(errors, 0);
        assert_eq!(warnings, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cron_heartbeat_warning_detects_missing_stale_and_invalid() {
        let dir = temp_dir("cron-heartbeat");
        let paths = test_paths(&dir);
        let now = 1_000_000i64;
        let missing = cron_heartbeat_warning(&paths, now).unwrap();
        assert!(missing.contains("缺少"), "{missing}");

        std::fs::create_dir_all(dir.join("cron")).unwrap();
        let heartbeat = dir.join("cron").join("ticker_heartbeat");
        std::fs::write(&heartbeat, format!("{} 42", now - 60)).unwrap();
        assert!(cron_heartbeat_warning(&paths, now).is_none());

        std::fs::write(&heartbeat, format!("{} 42", now - 1_000)).unwrap();
        let stale = cron_heartbeat_warning(&paths, now).unwrap();
        assert!(stale.contains("过期"), "{stale}");

        std::fs::write(&heartbeat, "not-a-timestamp 42").unwrap();
        let invalid = cron_heartbeat_warning(&paths, now).unwrap();
        assert!(invalid.contains("格式无效"), "{invalid}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cron_heartbeat_checked_only_when_daemon_running() {
        let dir = temp_dir("cron-heartbeat-run");
        let paths = test_paths(&dir);
        std::fs::create_dir_all(dir.join("cron")).unwrap();
        let file = json!({
            "version": 1,
            "jobs": [job_json("ok", Some("ok"), 0, "scheduled", "")]
        });
        std::fs::write(dir.join("cron").join("jobs.json"), file.to_string()).unwrap();
        let config = Config::default();
        let rt = Runtime::new().unwrap();

        let mut errors = 0usize;
        let mut warnings = 0usize;
        check_cron(&paths, &config, &rt, false, &mut errors, &mut warnings);
        assert_eq!(errors, 0);
        assert_eq!(warnings, 0, "daemon 未运行不应因缺少心跳告警");

        let mut errors = 0usize;
        let mut warnings = 0usize;
        check_cron(&paths, &config, &rt, true, &mut errors, &mut warnings);
        assert_eq!(errors, 0);
        assert_eq!(warnings, 1, "daemon 运行且缺少心跳应告警");

        let heartbeat = dir.join("cron").join("ticker_heartbeat");
        std::fs::write(&heartbeat, format!("{} 42", chrono::Utc::now().timestamp())).unwrap();
        let mut errors = 0usize;
        let mut warnings = 0usize;
        check_cron(&paths, &config, &rt, true, &mut errors, &mut warnings);
        assert_eq!(errors, 0);
        assert_eq!(warnings, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn open_readonly_skips_immutable_fallback_when_wal_sidecars_exist() {
        let dir = temp_dir("open-readonly");
        let path = dir.join("missing.db");
        assert!(!has_wal_sidecars(&path));
        let err = open_readonly(&path).await.unwrap_err();
        assert!(err.contains("immutable 重试"), "{err}");

        std::fs::write(sqlite_sidecar(&path, "-wal"), b"wal").unwrap();
        assert!(has_wal_sidecars(&path));
        let err = open_readonly(&path).await.unwrap_err();
        assert!(!err.contains("immutable 重试"), "{err}");
        assert!(err.contains("-wal/-shm"), "{err}");

        std::fs::remove_file(sqlite_sidecar(&path, "-wal")).unwrap();
        assert!(!has_wal_sidecars(&path));
        std::fs::write(sqlite_sidecar(&path, "-shm"), b"shm").unwrap();
        assert!(has_wal_sidecars(&path));
        let err = open_readonly(&path).await.unwrap_err();
        assert!(!err.contains("immutable 重试"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn stored_file_secrets_ignores_runtime_ipc_token() {
        let dir = temp_dir("secrets");
        let paths = test_paths(&dir);
        std::fs::write(paths.ipc_token(), "runtime-token").unwrap();
        assert!(stored_file_secrets(&paths).is_empty());
        std::fs::write(paths.webui_token(), "user-token").unwrap();
        assert_eq!(
            stored_file_secrets(&paths),
            vec!["webui.token 文件".to_string()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
