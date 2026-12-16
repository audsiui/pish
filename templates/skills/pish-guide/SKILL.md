---
name: pish-guide
description: pish 的 CLI、Telegram、WebUI 用法、服务更新与 config.json 配置说明。
---

# pish 使用指南

pish 是单 daemon + 运维 CLI + Telegram/WebUI 的个人 AI agent。日常对话可以在 Telegram 或 WebUI 里进行；`pish` 只负责安装、服务、排障和升级，配置保存在 `~/.pish/config.json`。

## 常用命令

| 命令 | 作用 |
|---|---|
| `pish` | 打印命令帮助 |
| `pish setup` | 交互式写配置，安装并启动系统服务 |
| `pish start` | 后台启动 daemon |
| `pish daemon` | 前台运行 daemon（调试用） |
| `pish stop` | 停止 daemon |
| `pish restart` | 重启 daemon |
| `pish status` | 查看 daemon、服务、更新状态 |
| `pish doctor` | 检查配置、自动启动和 daemon 状态 |
| `pish logs [-f]` | 查看日志；`-f` 跟随 |
| `pish update [--check] [--force]` | 检查/安装更新；`--force` 忽略忙碌和开发构建检查 |
| `pish config get/set/complete` | 读写配置；`complete` 递归补齐当前版本缺失项并保留已有值、显式 `null` 和未知字段 |

会话管理：Telegram 用 `/new`、`/resume`，WebUI 在侧栏新建和切换；历史检索与会话删除交给 AI（`session_search` / `session_delete` 工具）。定时任务由 AI 用 `cronjob_manage` 创建、暂停、查询或删除，WebUI 也提供定时任务面板；CLI 和 Telegram 都没有 `/cron`、`/history`、`/search`、`/read`、`/delete` 命令。

记忆和技能由 AI 通过 `memory`、`memory_manage`、`memory_search`、`memory_view`、`memory_list`、`skill_manage` 等工具管理；Telegram 没有 `/memory` 和 `/learn` 命令。记忆库会在普通用户回合自动召回相关条目（首次非寒暄消息查询，之后每 `memory.recall_interval` 轮刷新并在中间复用缓存；重排分数低于 `memory.recall_min_rerank_score` 的不注入），cron、子代理和寒暄/确认消息不自动查。直接说“记住这件事”“忘掉那条”或“把这套流程存成技能”，AI 会在当前回合完成对应操作；写记忆时会保持每条简短，先搜索已有条目，相似的就 patch/append 而不是新建。后台 self-review 也会按 `memory.nudge_interval` 和 `skills.creation_nudge_interval` 定期复盘。

安装和更新位置：

- Windows 默认：`C:\Users\<you>\.pish\bin`
- Linux 默认：`~/.pish/bin`
- 设置 `PISH_HOME` 时，二进制和状态都跟着 `PISH_HOME` 走。
- `pish start` / `pish stop` 只管理 daemon；`pish setup` 负责写入配置和注册开机启动。

## 配置文件

默认路径：`~/.pish/config.json`，也可以用 `PISH_HOME` 改变根目录。  
API key 明文保存；环境变量优先于文件。

### 核心配置

| 配置项 | 含义 |
|---|---|
| `api_base` | OpenAI 兼容 API 地址，例如 `https://api.openai.com/v1` |
| `api_key` | API key；可用 `PISH_API_KEY` 覆盖 |
| `model` | 默认模型名，例如 `deepseek-chat` |
| `context_window` | 上下文窗口 token 数，默认 128000 |
| `workspace` | agent 的工作区目录，默认 `~/pish-workspace` |
| `update_repo` | 自更新仓库，默认 `audsiui/pish`；设为 `null` 可禁用 |
| `reasoning_effort` | 全局思考强度：`auto/none/minimal/low/medium/high/xhigh/max`；`auto` 表示不发送该字段 |
| `vision_model` | `view_image` 使用的辅助视觉模型；不填则由当前模型看图 |
| `preset` | 新会话使用的人格预设名，默认 `default`，对应 `~/.pish/presets/default.json`；空字符串或读不到文件时不注入人格 |

### Telegram

| 配置项 | 含义 |
|---|---|
| `telegram.bot_token` | Bot token；填了就启动 long-poll |
| `telegram.allowed_user_id` | 白名单用户 ID；可留空 |
| `telegram.rich_messages` | 是否使用 Bot API rich 消息，默认 true |
| `telegram.allow_cjk_rich_messages` | 是否允许中文等 CJK 内容使用 rich 消息，默认 false |
| `telegram.reactions` | 用 reaction 做轻确认：收到 👀、完成 👍、失败 👎、中断清空，默认 true |
| `telegram.album_debounce_ms` | 相册去抖毫秒数，整组相册（照片、视频等）合成一轮，默认 800，上限 10000；0 = 逐张成轮 |

`allowed_user_id` 留空时，私聊 bot 发送 `/id` 获取自己的 ID，再填入配置或重新运行 `pish setup`。

### WebUI

WebUI 默认关闭。启用后默认监听 `127.0.0.1:8787`：

```bash
pish config set webui.enabled true
pish restart
```

| 配置项 | 含义 |
|---|---|
| `webui.enabled` | 是否启动 WebUI，默认 false |
| `webui.host` | 监听地址，默认 `127.0.0.1` |
| `webui.port` | 监听端口，默认 8787 |
| `webui.token` | 登录 token；空值使用 `PISH_WEBUI_TOKEN` 或 `$PISH_HOME/webui.token` |

### 回合、压缩与队列

| 配置项 | 含义 |
|---|---|
| `max_turn_iterations` | 单回合最多工具轮次 |
| `empty_response_retries` | 模型返回空响应时的重试次数 |
| `truncation_retries` | 因输出截断而重试的次数 |
| `max_output_tokens` | 为模型输出预留的 token；不填表示不预留 |
| `max_compression_attempts` | 单次压缩最多尝试次数 |
| `compression_threshold` | 触发压缩的上下文比例，默认 0.5 |
| `compression_keep_last_messages` | 压缩时原样保留的最近消息数 |
| `compression_model` | 压缩摘要使用的模型；不填复用当前会话模型 |
| `compression_timeout_seconds` | 自动或手动压缩超时秒数，0 关闭 |
| `max_queued_prompts` | 单会话最多排队用户消息数 |
| `turn_inactivity_timeout_seconds` | 回合无活动超时秒数，0 禁用 |
| `clarify_timeout_seconds` | 模型等待用户回答的秒数，默认 300，范围 30–1800 |
| `max_cached_sessions` | daemon 内存会话上限，默认 32，0 不限 |
| `max_cached_session_bytes` | 会话缓存近似内存预算，默认 256MiB，0 不限 |

### 记忆、技能、复盘与 cron

| 配置项 | 含义 |
|---|---|
| `memory.nudge_interval` | 每 N 个完成回合提醒复盘记忆，0 关闭 |
| `memory.recall_interval` | 自动召回刷新间隔（非寒暄用户回合）；首次消息查询，之后每 N 个用户回合刷新并复用缓存，0 关闭（默认 5） |
| `memory.recall_min_rerank_score` | 自动召回启用 rerank 时的最低分数门槛（0-1）；重排成功且分数不达标不注入，0 关闭（默认 0.45） |
| `memory.embedding.api_base` / `api_key` / `model` | 记忆库语义检索的独立 embedding 端点；`api_base` 必须填完整 POST 地址（如 `https://host/v1/embeddings`，不会自动补路径）；三项齐全才启用，否则只用关键词检索 |
| `memory.embedding.dimensions` | 可选输出维度（1–16384）；填写后随请求发送并校验返回维度，留空由模型决定；同模型维度变化会自动重嵌入 |
| `memory.rerank.api_base` / `api_key` / `model` | 可选的 rerank 端点（兼容 `/rerank` 或 `/reranks` 响应的 Cohere/Jina 风格）；`api_base` 必须填完整 POST 地址（如 `https://host/v1/reranks`，不会自动补路径）；三项齐全才启用，失败或超时回退融合排序 |
| `skills.index_desc_limit` | 技能索引描述字符上限 |
| `skills.auto_load` | 启用 skills 工具集的会话自动全文注入的技能名列表 |
| `skills.creation_nudge_interval` | 每 N 次工具迭代提醒沉淀技能，0 关闭 |
| `review.enabled` | 是否启用后台自我复盘 |
| `review.max_seconds` | 单次后台自审总时限，0 不限制 |
| `delegation.enabled` | 是否启用后台子代理 |
| `delegation.max_concurrent_children` / `max_tasks` / `max_iterations` / `max_summary_chars` / `child_timeout_seconds` | 子代理并发、单次任务数、每回合往返上限、回传摘要字符上限和子代理空闲超时（0 沿用全局） |
| `vision.replay_recent_images` | 重放最近几张历史图片给模型（默认 3，0 关闭） |
| `cron.catch_up_missed` | 停机后是否补跑错过的周期任务（只补最近一次），默认 true |
| `cron.retry_unreachable` | 模型或数据库不可达导致本次未执行时是否重试，默认 true |
| `cron.preflight` | 是否在每次运行前预检脚本和配置，默认 true |
| `cron.wrap_response` | 是否用统一包装发送 cron 结果 |
| `cron.max_parallel_jobs` | 最大并行 cron 任务数；不填不限 |
| `cron.output_retention` | cron 输出保留份数，0 全部保留 |
| `cron.session_retention` | cron 会话保留个数，0 全部保留；超出后连同 shell/附件目录删除 |
| `cron.script_timeout_seconds` | cron 脚本/监控超时 |
| `cron.failure_repeat_alert_hours` | 持续失败再次提醒间隔（小时），0 关闭 |
| `cron.failure_nudge_threshold` | 连续失败多少次后追加复盘提醒，0 关闭 |
| `cron.timezone` | cron 使用的时区 |

### 环境变量

常用覆盖项：

- `PISH_HOME`：状态根目录，默认 `~/.pish`
- `PISH_API_BASE` / `PISH_API_KEY` / `PISH_MODEL`
- `PISH_WORKSPACE` / `PISH_CONTEXT_WINDOW`
- `PISH_UPDATE_REPO`
- `PISH_REASONING_EFFORT`
- `PISH_VISION_MODEL`
- `PISH_TELEGRAM_TOKEN` / `PISH_TELEGRAM_USER_ID`
- `PISH_WEBUI_TOKEN`
- `PISH_POWERSHELL`：Windows PowerShell 路径

## 人格与项目上下文

- `~/.pish/presets/<name>.json`：人格预设。顶层是消息数组，每条只有 `role`（`user`/`assistant`）、`content` 和可选 `reasoning`；`reasoning` 只能写在 assistant 消息上，新建会话时会同时回放到 `reasoning_content` 和 `reasoning` 两个字段。新建会话时，这些模拟消息会作为聊天记录的前几条写入；读不到预设文件时就不注入人格。首次运行或 `pish setup` 生成 `default.json`，不覆盖已有文件。如果目标 endpoint 不接受注入的 assistant reasoning，删掉该字段即可。
- 工作区 `AGENTS.md`：项目上下文。`pish setup` 在文件不存在时生成默认模板；系统提示词只自动注入这个工作区文件，不会自动读取仓库里的其他文件。

## 目录与状态

`~/.pish/` 下常见内容：

- `config.json`：配置
- `state.db`：会话、消息、用量、TODO
- `logs/`：日志
- `memories/MEMORY.md`、`memories/USER.md`：记忆与用户画像
- `memories/memory.db`：记忆库（SQLite；旧 `refs/` 首次启动会自动迁移进来）
- `skills/<name>/SKILL.md`：技能；本指南位于 `skills/pish-guide/SKILL.md`
- `presets/<name>.json`：人格预设，默认 `default.json`
- `attachments/<session-id>/`：图片和附件
- `cron/`：定时任务、脚本和输出
- `update.json`：更新检查缓存

## 服务与更新

- Windows 自动启动使用 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 指向隐藏 VBS，不弹黑窗。
- Linux 自动启动使用 `/etc/systemd/system/pish.service`，以 root 运行；需要 root 执行 `pish setup`。
- `pish update`：只在 daemon 正在运行时停止，替换后只在原本运行时重启；有会话忙碌时默认拒绝，`--force` 强制。
- `pish doctor`：检查配置是否完整、自动启动是否配置、daemon 是否运行；只存在于 CLI，不是 Telegram 命令。

## 当前配置不完整时

`pish doctor` 会给出具体问题。常见修复：

```bash
pish setup
pish restart
```

如果只改了 `config.json`，运行 `pish restart` 让 daemon 重新加载；新会话会使用新的模型、人格和项目上下文。
