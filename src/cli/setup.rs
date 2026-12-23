use super::*;
use crate::config::{TelegramConfig, WebuiConfig};
use dialoguer::Password;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WebuiPrompt {
    Skip,
    Ask { default_enabled: bool },
}

/// Telegram can hold a conversation only once both the bot token and the
/// allowed user whitelist are configured. A token alone can only answer /id.
fn telegram_can_chat(telegram: &TelegramConfig) -> bool {
    telegram.enabled() && telegram.allowed_user_id.is_some()
}

/// Decide whether setup should ask about enabling WebUI. A Telegram entry that
/// can actually chat or an already enabled WebUI never gets an extra prompt; an
/// existing config keeps its current choice as the default answer.
fn webui_prompt_for(telegram_can_chat: bool, existing_webui_enabled: Option<bool>) -> WebuiPrompt {
    if telegram_can_chat || existing_webui_enabled == Some(true) {
        WebuiPrompt::Skip
    } else {
        WebuiPrompt::Ask {
            default_enabled: existing_webui_enabled.is_none(),
        }
    }
}

/// Environment overrides that affect the setup summary (and the WebUI prompt).
/// Kept separate from the written config: daemon startup applies these on top
/// of config.json, so setup must display the same effective values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SetupEnvOverrides {
    telegram_token: Option<String>,
    telegram_user_id: Option<u64>,
    webui_token: Option<String>,
    webui_host: Option<String>,
    webui_port: Option<u16>,
}

impl SetupEnvOverrides {
    fn from_process() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let non_empty = |name: &str| get(name).filter(|value| !value.trim().is_empty());
        Self {
            telegram_token: non_empty("PISH_TELEGRAM_TOKEN"),
            telegram_user_id: get("PISH_TELEGRAM_USER_ID")
                .and_then(|value| value.trim().parse::<u64>().ok()),
            webui_token: non_empty("PISH_WEBUI_TOKEN").map(|value| value.trim().to_string()),
            webui_host: non_empty("PISH_WEBUI_HOST").map(|value| value.trim().to_string()),
            webui_port: get("PISH_WEBUI_PORT")
                .and_then(|value| value.trim().parse::<u16>().ok())
                .filter(|port| *port > 0),
        }
    }

    fn apply_telegram(&self, telegram: &TelegramConfig) -> TelegramConfig {
        let mut telegram = telegram.clone();
        if let Some(token) = &self.telegram_token {
            telegram.bot_token = token.clone();
        }
        if let Some(id) = self.telegram_user_id {
            telegram.allowed_user_id = Some(id);
        }
        telegram
    }

    fn apply_webui(&self, webui: &WebuiConfig) -> WebuiConfig {
        let mut webui = webui.clone();
        if let Some(token) = &self.webui_token {
            webui.token = token.clone();
        }
        if let Some(host) = &self.webui_host {
            webui.host = host.clone();
        }
        if let Some(port) = self.webui_port {
            webui.port = port;
        }
        webui
    }

    fn apply_config(&self, config: &Config) -> Config {
        let mut config = config.clone();
        config.telegram = self.apply_telegram(&config.telegram);
        config.webui = self.apply_webui(&config.webui);
        config
    }
}

fn parse_yes_no(raw: &str, default: bool) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" => Some(default),
        "y" | "yes" | "true" | "1" | "on" | "是" => Some(true),
        "n" | "no" | "false" | "0" | "off" | "否" => Some(false),
        _ => None,
    }
}

/// Build the browser URL shown in setup summaries. Wildcard bind addresses
/// are rewritten to a loopback address that the local browser can open.
fn webui_access_url(host: &str, port: u16) -> String {
    let raw = host.trim();
    let resolved = match raw {
        "" | "0.0.0.0" => "127.0.0.1",
        "::" | "[::]" => "::1",
        other => other,
    };
    let display_host =
        if resolved.contains(':') && !(resolved.starts_with('[') && resolved.ends_with(']')) {
            format!("[{resolved}]")
        } else {
            resolved.to_string()
        };
    format!("http://{display_host}:{port}")
}

struct NextSteps<'a> {
    telegram_token_configured: bool,
    allowed_user_id: Option<u64>,
    webui: &'a WebuiConfig,
    token_file: &'a Path,
    service_ready: bool,
}

fn next_steps_lines(input: &NextSteps<'_>) -> Vec<String> {
    let mut lines = Vec::new();
    let telegram_token = input.telegram_token_configured;
    let telegram_ready = telegram_token && input.allowed_user_id.is_some();
    let webui_enabled = input.webui.enabled();
    if !input.service_ready {
        lines.push(
            "  - 系统服务未就绪：请运行 `pish start`（或修复后重新运行 `pish setup`），也可以手动运行 `pish daemon`；daemon 运行后对话入口才可用。"
                .to_string(),
        );
    }
    if webui_enabled {
        let url = webui_access_url(&input.webui.host, input.webui.port);
        lines.push(format!("  - WebUI 访问地址: {url}"));
        if !input.webui.is_loopback_bind() {
            lines.push(format!(
                "  - WebUI 正在监听 {}:{}（非仅本机地址）；局域网访问请改用本机 IP，并注意保护登录 token。",
                input.webui.bind_host(),
                input.webui.port
            ));
        }
        if input.webui.token.trim().is_empty() {
            lines.push(format!(
                "  - WebUI 登录 token：未设置 webui.token / PISH_WEBUI_TOKEN；首次启动时自动生成 {}。",
                input.token_file.display()
            ));
        } else {
            lines.push(
                "  - WebUI 登录 token：已通过 config.json 的 webui.token 或环境变量 PISH_WEBUI_TOKEN 配置（环境变量优先，不在此显示明文）。"
                    .to_string(),
            );
        }
    }
    if telegram_token {
        match input.allowed_user_id {
            Some(id) => {
                lines.push(format!(
                    "  - Telegram 对话入口：可用（token 与 allowed_user_id = {id} 均已配置）；直接在 Telegram 私聊 bot 即可对话。如需更换用户，私聊 bot 发送 /id 获取自己的 ID，更新 allowed_user_id 后运行 `pish restart`。"
                ));
            }
            None => {
                lines.push(
                    "  - Telegram 尚未完成绑定：已配置 bot token，但缺少 allowed_user_id，当前只能发送 /id，不能正常对话："
                        .to_string(),
                );
                lines.push(
                    "    1. 在 Telegram 私聊 bot，发送 /id 获取你的数字用户 ID。".to_string(),
                );
                lines.push(
                    "    2. 运行 `pish config set telegram.allowed_user_id <你的ID>`（或重新运行 `pish setup`）填入白名单。"
                        .to_string(),
                );
                lines.push("    3. 运行 `pish restart` 使配置生效。".to_string());
            }
        }
    }
    if !telegram_ready && !webui_enabled {
        if telegram_token {
            lines.push(
                "  - 警告：Telegram 尚未完成绑定（缺少 allowed_user_id），且 WebUI 未启用，当前没有可用的对话入口！"
                    .to_string(),
            );
        } else {
            lines
                .push("  - 警告：Telegram 与 WebUI 均未启用，当前没有可用的对话入口！".to_string());
        }
        lines.push(
            "    启用方式：完成上面的 Telegram /id 绑定并运行 `pish restart`，或重新运行 `pish setup` 并开启 WebUI，或运行 `pish config set webui.enabled true` 后执行 `pish restart`；也可以填写 Telegram bot token 启用 Telegram。"
                .to_string(),
        );
    } else if webui_enabled && !telegram_ready {
        if telegram_token {
            lines.push(
                "  - Telegram 尚未完成绑定（缺少 allowed_user_id）；可按上面的 /id 指引补齐后运行 `pish restart`，或直接打开上面的 WebUI 地址登录开始对话。"
                    .to_string(),
            );
        } else {
            lines.push(
                "  - 未启用 Telegram；打开上面的 WebUI 地址登录即可开始对话。如需 Telegram，重新运行 `pish setup` 填写 bot token 后执行 `pish restart`。"
                    .to_string(),
            );
        }
    }
    lines
}

pub(crate) fn setup(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    let mut existing = None;
    if paths.config.exists() {
        println!("配置文件已存在: {}", paths.config.display());
        let overwrite = ask("覆盖现有配置? [y/N]（n = 保留现有值作为默认值继续）", "n")?;
        if !overwrite.eq_ignore_ascii_case("y") {
            match Config::load_raw(paths) {
                Ok(config) => {
                    println!("现有配置已加载，下面直接回车保留当前值。");
                    existing = Some(config);
                }
                Err(err) => {
                    eprintln!("读取现有配置失败: {err:#}");
                    eprintln!("将继续使用空配置。");
                }
            }
        }
    }

    println!("pish setup：配置 OpenAI 兼容接口。");
    println!(
        "API key 会以明文写入 {}，之后也可以用环境变量覆盖。",
        paths.config.display()
    );
    let api_base_default = existing
        .as_ref()
        .map(|config| config.api_base.clone())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
    let api_base = ask("API base URL", &api_base_default)?;

    let existing_api_key = existing.as_ref().map(|config| config.api_key.as_str());
    let api_key = loop {
        let value = ask_secret("API key", existing_api_key)?;
        if !value.trim().is_empty() {
            break value;
        }
        eprintln!("不能为空，请重新输入。");
    };

    let model_default = existing
        .as_ref()
        .map(|config| config.model.clone())
        .unwrap_or_default();
    let model = choose_model(rt, &api_base, &api_key, &model_default)?;

    let reasoning_default = existing
        .as_ref()
        .and_then(|config| config.reasoning_effort)
        .map(|level| level.as_str())
        .unwrap_or("auto");
    let reasoning_effort = loop {
        let raw = ask(
            "思考强度 (auto/none/minimal/low/medium/high/xhigh/max)",
            reasoning_default,
        )?;
        match ReasoningLevel::parse(&raw) {
            Ok(level) => break level,
            Err(err) => eprintln!("{err}"),
        }
    };

    let context_default = existing
        .as_ref()
        .map(|config| config.context_window)
        .filter(|value| *value > 0)
        .unwrap_or(128000)
        .to_string();
    let context_window = ask("上下文窗口 tokens", &context_default)?
        .parse::<u64>()
        .context("context_window 必须是整数")?;

    let workspace_default = existing
        .as_ref()
        .map(|config| config.workspace.display().to_string())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "~/pish-workspace".to_string());
    let workspace =
        Config::resolve_workspace(paths, Path::new(&ask("工作区目录", &workspace_default)?));
    std::fs::create_dir_all(&workspace)
        .with_context(|| format!("创建工作区失败: {}", workspace.display()))?;
    if ensure_workspace_agents(&workspace)? {
        println!(
            "已生成默认项目上下文: {}",
            workspace.join("AGENTS.md").display()
        );
    }

    let existing_token = existing.as_ref().and_then(|config| {
        let token = config.telegram.bot_token.trim();
        (!token.is_empty()).then_some(token)
    });
    let telegram_token = ask_secret(
        "Telegram bot token（留空则暂不启用；输入 - 清除）",
        existing_token,
    )?;
    let mut telegram = existing
        .as_ref()
        .map(|config| config.telegram.clone())
        .unwrap_or_default();
    if telegram_token.trim().is_empty() {
        telegram.bot_token.clear();
        telegram.allowed_user_id = None;
    } else {
        let user_default = existing
            .as_ref()
            .and_then(|config| config.telegram.allowed_user_id)
            .map(|id| id.to_string())
            .unwrap_or_default();
        let allowed_user_id = loop {
            let raw = ask(
                "Telegram 用户 ID（可留空；输入 - 清除；之后私聊 bot 发送 /id 获取）",
                &user_default,
            )?;
            let raw = raw.trim();
            if raw.is_empty() || raw == "-" {
                break None;
            }
            match raw.parse::<u64>() {
                Ok(id) => break Some(id),
                Err(_) => eprintln!("Telegram 用户 ID 必须是整数，或留空"),
            }
        };
        telegram.bot_token = telegram_token.trim().to_string();
        telegram.allowed_user_id = allowed_user_id;
    }

    let env_overrides = SetupEnvOverrides::from_process();
    let effective_telegram = env_overrides.apply_telegram(&telegram);
    let existing_webui_enabled = existing.as_ref().map(|config| config.webui.enabled);
    let mut webui = existing
        .as_ref()
        .map(|config| config.webui.clone())
        .unwrap_or_default();
    if let WebuiPrompt::Ask { default_enabled } = webui_prompt_for(
        telegram_can_chat(&effective_telegram),
        existing_webui_enabled,
    ) {
        let default_hint = if default_enabled { "y" } else { "n" };
        let enabled = loop {
            let raw = ask(
                "未启用 Telegram；启用 WebUI 以便浏览器访问? (y/n)",
                default_hint,
            )?;
            if let Some(value) = parse_yes_no(&raw, default_enabled) {
                break value;
            }
            eprintln!("请输入 y 或 n。");
        };
        webui.enabled = enabled;
    }

    let update_default = match &existing {
        Some(config) => config.update_repo.clone().unwrap_or_default(),
        None => "audsiui/pish".to_string(),
    };
    let update_repo = ask(
        "GitHub 仓库 owner/name（用于 pish update，留空则禁用）",
        &update_default,
    )?;
    let update_repo = if update_repo.trim().is_empty() {
        None
    } else {
        crate::config::validate_repo(&update_repo)?;
        Some(update_repo.trim().to_string())
    };

    let mut config = existing.unwrap_or_else(Config::default);
    config.api_base = api_base.trim().to_string();
    config.api_key = api_key.trim().to_string();
    config.model = model.trim().to_string();
    config.context_window = context_window;
    config.workspace = workspace;
    config.telegram = telegram;
    config.webui = webui;
    config.update_repo = update_repo;
    config.reasoning_effort = (!reasoning_effort.is_auto()).then_some(reasoning_effort);
    config.save(paths)?;

    println!("配置已写入: {}", paths.config.display());
    println!(
        "人格预设: {}（可直接编辑；preset 默认 default）",
        paths
            .home
            .join("presets")
            .join(crate::preset::DEFAULT_NAME)
            .with_extension("json")
            .display()
    );
    if ensure_default_skill(paths)? {
        println!(
            "已生成默认技能: {}",
            paths.skills.join("pish-guide").join("SKILL.md").display()
        );
    }
    let was_running = crate::service::is_running(paths, rt);
    let service_ready = match crate::service::install(paths).and_then(|()| {
        if was_running {
            crate::service::restart(paths, rt)
        } else {
            crate::service::start(paths, rt)
        }
    }) {
        Ok(()) => {
            println!(
                "系统服务已安装并{}。",
                if was_running { "重启" } else { "启动" }
            );
            true
        }
        Err(err) => {
            eprintln!("系统服务安装或启动失败: {err:#}");
            println!("配置已保存；仍可手动运行 `pish daemon`。");
            false
        }
    };
    let token_file = paths.webui_token();
    let display_config = env_overrides.apply_config(&config);
    let steps = next_steps_lines(&NextSteps {
        telegram_token_configured: display_config.telegram.enabled(),
        allowed_user_id: display_config.telegram.allowed_user_id,
        webui: &display_config.webui,
        token_file: &token_file,
        service_ready,
    });
    println!();
    println!("下一步：");
    for line in steps {
        println!("{line}");
    }
    Ok(())
}

pub(crate) fn ensure_default_skill(paths: &PishPaths) -> Result<bool> {
    let path = paths.skills.join("pish-guide").join("SKILL.md");
    if path.exists() {
        return Ok(false);
    }
    crate::paths::write_private(&path, crate::defaults::SKILL.as_bytes())?;
    Ok(true)
}

pub(crate) fn ensure_workspace_agents(workspace: &Path) -> Result<bool> {
    let path = workspace.join("AGENTS.md");
    if path.exists() {
        return Ok(false);
    }
    std::fs::write(&path, crate::defaults::AGENTS)
        .with_context(|| format!("写入默认 AGENTS.md 失败: {}", path.display()))?;
    Ok(true)
}

/// Read one line, treating EOF as an error so an interactive setup cannot
/// spin forever when stdin is closed.
fn read_line_or_eof() -> Result<String> {
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        bail!("输入已结束（EOF）；请在终端中运行 `pish setup`");
    }
    Ok(line)
}

pub(crate) fn ask(label: &str, default: &str) -> Result<String> {
    print!("{label} [{default}]: ");
    io::stdout().flush().ok();
    let line = read_line_or_eof()?;
    let value = line.trim();
    Ok(if value.is_empty() {
        default.to_string()
    } else {
        value.to_string()
    })
}

pub(crate) fn ask_required_with_default(label: &str, default: &str) -> Result<String> {
    loop {
        let value = ask(label, default)?;
        if !value.trim().is_empty() {
            return Ok(value);
        }
        eprintln!("不能为空，请重新输入。");
    }
}

pub(crate) fn ask_secret(label: &str, existing: Option<&str>) -> Result<String> {
    let has_existing = existing.is_some_and(|value| !value.trim().is_empty());
    let prompt = if has_existing {
        format!("{label} [已配置，回车保留，输入 - 清除]")
    } else {
        label.to_string()
    };
    // Hide the secret on a terminal; piped setup has no echo to suppress and
    // is often scripted.
    let value = if io::stdin().is_terminal() {
        Password::new()
            .with_prompt(prompt.as_str())
            .allow_empty_password(true)
            .interact()
            .context("读取密钥失败")?
    } else {
        print!("{prompt}: ");
        io::stdout().flush().ok();
        read_line_or_eof()?.trim().to_string()
    };
    let value = value.trim();
    Ok(if value.is_empty() {
        existing.unwrap_or("").to_string()
    } else if value == "-" {
        String::new()
    } else {
        value.to_string()
    })
}

pub(crate) fn choose_model(
    rt: &Runtime,
    api_base: &str,
    api_key: &str,
    current: &str,
) -> Result<String> {
    let models = match fetch_models(rt, api_base, api_key) {
        Ok(models) => models,
        Err(err) => {
            eprintln!("无法从 /models 获取模型列表: {err:#}");
            Vec::new()
        }
    };
    if models.is_empty() || !io::stdin().is_terminal() {
        return ask_required_with_default("模型名（例如 deepseek-chat）", current);
    }

    println!("从 /models 获取到 {} 个模型。", models.len());
    let items = models
        .iter()
        .map(String::as_str)
        .chain(std::iter::once("手动输入"))
        .collect::<Vec<_>>();
    let default_index = if current.is_empty() {
        0
    } else {
        models
            .iter()
            .position(|model| model.as_str() == current)
            .unwrap_or(models.len())
    };
    let selection = match Select::new()
        .with_prompt("选择模型（上下键移动，回车确认）")
        .items(&items)
        .default(default_index)
        .max_length(20)
        .interact()
    {
        Ok(selection) => selection,
        Err(err) => {
            eprintln!("模型选择失败: {err}");
            return ask_required_with_default("模型名（例如 deepseek-chat）", current);
        }
    };
    if selection < models.len() {
        Ok(models[selection].clone())
    } else {
        ask_required_with_default("模型名（例如 deepseek-chat）", current)
    }
}

pub(crate) fn fetch_models(rt: &Runtime, api_base: &str, api_key: &str) -> Result<Vec<String>> {
    let url = format!("{}/models", api_base.trim_end_matches('/'));
    let body = rt.block_on(async {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .user_agent(crate::provider::CLIENT_ID)
            .build()?;
        let response = client
            .get(&url)
            .bearer_auth(api_key)
            .header(
                crate::provider::CLIENT_ID_HEADER,
                crate::provider::CLIENT_ID,
            )
            .send()
            .await?;
        let status = response.status();
        if !status.is_success() {
            bail!("HTTP {status}");
        }
        Ok::<String, anyhow::Error>(response.text().await?)
    })?;
    parse_models(&body)
}

pub(crate) fn parse_models(body: &str) -> Result<Vec<String>> {
    let value: serde_json::Value = serde_json::from_str(body).context("解析 /models 响应失败")?;
    let mut models = value
        .get("data")
        .and_then(|data| data.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("id")
                        .and_then(|id| id.as_str())
                        .or_else(|| item.as_str())
                        .map(str::to_string)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    models.retain(|model| !model.trim().is_empty());
    models.sort();
    models.dedup();
    if models.is_empty() {
        bail!("/models 返回空列表");
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webui_prompt_skips_enabled_entries_and_preserves_existing_choice() {
        assert_eq!(webui_prompt_for(true, None), WebuiPrompt::Skip);
        assert_eq!(webui_prompt_for(true, Some(false)), WebuiPrompt::Skip);
        assert_eq!(webui_prompt_for(false, Some(true)), WebuiPrompt::Skip);
        assert_eq!(
            webui_prompt_for(false, None),
            WebuiPrompt::Ask {
                default_enabled: true
            }
        );
        assert_eq!(
            webui_prompt_for(false, Some(false)),
            WebuiPrompt::Ask {
                default_enabled: false
            }
        );
        // Token-only Telegram (no allowed_user_id) is not a chat entry, so
        // setup still asks about WebUI.
        let token_only = TelegramConfig {
            bot_token: "token".to_string(),
            allowed_user_id: None,
            ..Default::default()
        };
        assert!(!telegram_can_chat(&token_only));
        assert_eq!(
            webui_prompt_for(telegram_can_chat(&token_only), Some(false)),
            WebuiPrompt::Ask {
                default_enabled: false
            }
        );
    }

    #[test]
    fn yes_no_parser_handles_defaults_and_invalid_input() {
        assert_eq!(parse_yes_no("", true), Some(true));
        assert_eq!(parse_yes_no("", false), Some(false));
        assert_eq!(parse_yes_no(" Y ", true), Some(true));
        assert_eq!(parse_yes_no("n", true), Some(false));
        assert_eq!(parse_yes_no("1", false), Some(true));
        assert_eq!(parse_yes_no("0", true), Some(false));
        assert_eq!(parse_yes_no("maybe", true), None);
    }

    #[test]
    fn access_url_rewrites_wildcard_bind_addresses() {
        assert_eq!(webui_access_url("127.0.0.1", 8787), "http://127.0.0.1:8787");
        assert_eq!(webui_access_url("", 9000), "http://127.0.0.1:9000");
        assert_eq!(webui_access_url("0.0.0.0", 8787), "http://127.0.0.1:8787");
        assert_eq!(webui_access_url("::", 8787), "http://[::1]:8787");
        assert_eq!(webui_access_url("::1", 8787), "http://[::1]:8787");
        assert_eq!(
            webui_access_url("192.168.1.5", 8787),
            "http://192.168.1.5:8787"
        );
    }

    #[test]
    fn telegram_can_chat_requires_token_and_allowed_user() {
        let mut telegram = TelegramConfig {
            bot_token: "token".to_string(),
            allowed_user_id: None,
            ..Default::default()
        };
        assert!(!telegram_can_chat(&telegram));
        telegram.allowed_user_id = Some(42);
        assert!(telegram_can_chat(&telegram));
        telegram.bot_token.clear();
        assert!(!telegram_can_chat(&telegram));
    }

    #[test]
    fn next_steps_warn_when_no_conversation_entry_is_enabled() {
        let webui = WebuiConfig::default();
        let token_file = Path::new("/tmp/pish/webui.token");
        let lines = next_steps_lines(&NextSteps {
            telegram_token_configured: false,
            allowed_user_id: None,
            webui: &webui,
            token_file,
            service_ready: true,
        });
        let text = lines.join("\n");
        assert!(text.contains("没有可用的对话入口"));
        assert!(text.contains("pish setup"));
        assert!(text.contains("pish config set webui.enabled true"));
        assert!(text.contains("pish restart"));
        assert!(!text.contains("WebUI 访问地址"));
        assert!(!text.contains("未就绪"));
    }

    #[test]
    fn next_steps_token_only_telegram_is_not_a_usable_entry() {
        let webui = WebuiConfig::default();
        let token_file = Path::new("/tmp/pish/webui.token");
        let lines = next_steps_lines(&NextSteps {
            telegram_token_configured: true,
            allowed_user_id: None,
            webui: &webui,
            token_file,
            service_ready: true,
        });
        let text = lines.join("\n");
        assert!(text.contains("缺少 allowed_user_id"));
        assert!(text.contains("只能发送 /id"));
        assert!(text.contains("尚未完成绑定"));
        assert!(text.contains("/id"));
        assert!(text.contains("allowed_user_id"));
        assert!(text.contains("没有可用的对话入口"));
        assert!(text.contains("pish config set webui.enabled true"));
        assert!(!text.contains("Telegram 对话入口：可用"));
    }

    #[test]
    fn next_steps_describe_webui_url_token_and_telegram_onboarding() {
        let webui = WebuiConfig {
            enabled: true,
            ..Default::default()
        };
        let token_file = Path::new("/tmp/pish/webui.token");
        let lines = next_steps_lines(&NextSteps {
            telegram_token_configured: true,
            allowed_user_id: None,
            webui: &webui,
            token_file,
            service_ready: false,
        });
        let text = lines.join("\n");
        assert!(text.contains("WebUI 访问地址: http://127.0.0.1:8787"));
        assert!(text.contains("PISH_WEBUI_TOKEN"));
        assert!(text.contains("webui.token"));
        assert!(text.contains("首次启动时自动生成"));
        assert!(text.contains("/id"));
        assert!(text.contains("allowed_user_id"));
        assert!(text.contains("私聊 bot"));
        assert!(text.contains("pish restart"));
        assert!(text.contains("系统服务未就绪"));
        assert!(text.contains("pish start"));
        assert!(text.contains("pish daemon"));
        assert!(text.contains("Telegram 尚未完成绑定"));
        assert!(!text.contains("Telegram 对话入口：可用"));
        assert!(text.contains("打开上面的 WebUI 地址登录开始对话"));
    }

    #[test]
    fn next_steps_token_only_telegram_keeps_webui_guidance() {
        let webui = WebuiConfig {
            enabled: true,
            ..Default::default()
        };
        let token_file = Path::new("/tmp/pish/webui.token");
        let lines = next_steps_lines(&NextSteps {
            telegram_token_configured: true,
            allowed_user_id: None,
            webui: &webui,
            token_file,
            service_ready: true,
        });
        let text = lines.join("\n");
        assert!(text.contains("Telegram 尚未完成绑定"));
        assert!(text.contains("打开上面的 WebUI 地址登录开始对话"));
        assert!(text.contains("/id"));
        assert!(!text.contains("没有可用的对话入口"));
    }

    #[test]
    fn next_steps_use_configured_token_and_allowed_user() {
        let webui = WebuiConfig {
            enabled: true,
            token: "secret-token".to_string(),
            ..Default::default()
        };
        let token_file = Path::new("/tmp/pish/webui.token");
        let lines = next_steps_lines(&NextSteps {
            telegram_token_configured: true,
            allowed_user_id: Some(42),
            webui: &webui,
            token_file,
            service_ready: true,
        });
        let text = lines.join("\n");
        assert!(text.contains("config.json 的 webui.token"));
        assert!(text.contains("环境变量 PISH_WEBUI_TOKEN"));
        assert!(text.contains("Telegram 对话入口：可用"));
        assert!(text.contains("allowed_user_id = 42"));
        assert!(text.contains("私聊 bot"));
        assert!(text.contains("/id"));
        assert!(text.contains("pish restart"));
        assert!(!text.contains("系统服务未就绪"));
    }

    #[test]
    fn env_overrides_feed_displayed_next_steps_without_mutating_config() {
        let base = Config {
            telegram: TelegramConfig {
                bot_token: "file-token".to_string(),
                allowed_user_id: None,
                ..Default::default()
            },
            webui: WebuiConfig {
                enabled: true,
                host: "127.0.0.1".to_string(),
                port: 8787,
                token: "file-webui-token".to_string(),
            },
            ..Config::default()
        };
        let overrides = SetupEnvOverrides::from_lookup(|name| match name {
            "PISH_WEBUI_HOST" => Some("0.0.0.0".to_string()),
            "PISH_WEBUI_PORT" => Some("9000".to_string()),
            "PISH_WEBUI_TOKEN" => Some(" env-token ".to_string()),
            "PISH_TELEGRAM_TOKEN" => Some("env-bot-token".to_string()),
            "PISH_TELEGRAM_USER_ID" => Some("42".to_string()),
            _ => None,
        });
        let effective = overrides.apply_config(&base);
        assert_eq!(effective.webui.host, "0.0.0.0");
        assert_eq!(effective.webui.port, 9000);
        assert_eq!(effective.webui.token, "env-token");
        assert_eq!(effective.telegram.bot_token, "env-bot-token");
        assert_eq!(effective.telegram.allowed_user_id, Some(42));
        // The persisted config keeps the file values.
        assert_eq!(base.webui.host, "127.0.0.1");
        assert_eq!(base.webui.port, 8787);
        assert_eq!(base.telegram.bot_token, "file-token");

        let token_file = Path::new("/tmp/pish/webui.token");
        let lines = next_steps_lines(&NextSteps {
            telegram_token_configured: effective.telegram.enabled(),
            allowed_user_id: effective.telegram.allowed_user_id,
            webui: &effective.webui,
            token_file,
            service_ready: true,
        });
        let text = lines.join("\n");
        assert!(text.contains("WebUI 访问地址: http://127.0.0.1:9000"));
        assert!(text.contains("非仅本机地址"));
        assert!(text.contains("环境变量 PISH_WEBUI_TOKEN"));
        assert!(text.contains("Telegram 对话入口：可用"));
        assert!(text.contains("allowed_user_id = 42"));
        assert!(!text.contains("没有可用的对话入口"));
    }

    #[test]
    fn env_overrides_ignore_empty_or_invalid_values() {
        let overrides = SetupEnvOverrides::from_lookup(|name| match name {
            "PISH_WEBUI_HOST" => Some("   ".to_string()),
            "PISH_WEBUI_PORT" => Some("0".to_string()),
            "PISH_WEBUI_TOKEN" => Some("".to_string()),
            "PISH_TELEGRAM_USER_ID" => Some("not-a-number".to_string()),
            _ => None,
        });
        assert_eq!(overrides, SetupEnvOverrides::default());
    }

    #[test]
    fn env_token_only_telegram_warns_without_usable_entry() {
        let base = Config::default();
        let overrides = SetupEnvOverrides::from_lookup(|name| match name {
            "PISH_TELEGRAM_TOKEN" => Some("env-bot-token".to_string()),
            _ => None,
        });
        let effective = overrides.apply_config(&base);
        let token_file = Path::new("/tmp/pish/webui.token");
        let lines = next_steps_lines(&NextSteps {
            telegram_token_configured: effective.telegram.enabled(),
            allowed_user_id: effective.telegram.allowed_user_id,
            webui: &effective.webui,
            token_file,
            service_ready: true,
        });
        let text = lines.join("\n");
        assert!(text.contains("尚未完成绑定"));
        assert!(text.contains("/id"));
        assert!(text.contains("没有可用的对话入口"));
        assert!(!text.contains("Telegram 对话入口：可用"));
    }
}
