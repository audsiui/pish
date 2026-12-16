use super::*;
use dialoguer::Password;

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
    if config.telegram.enabled() {
        println!("Telegram 已启用；启动 daemon 后会开始 long-poll。");
        if config.telegram.allowed_user_id.is_none() {
            println!(
                "Telegram 用户 ID 未设置；启动后在私聊里发送 /id 获取，再填到配置文件或重新运行 pish setup。"
            );
        }
    }
    let was_running = crate::service::is_running(paths, rt);
    match crate::service::install(paths).and_then(|()| {
        if was_running {
            crate::service::restart(paths, rt)
        } else {
            crate::service::start(paths, rt)
        }
    }) {
        Ok(()) => println!(
            "系统服务已安装并{}。",
            if was_running { "重启" } else { "启动" }
        ),
        Err(err) => {
            eprintln!("系统服务安装或启动失败: {err:#}");
            println!("配置已保存；仍可手动运行 `pish daemon`。");
        }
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
