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
| `pish setup` | 交互式写配置（Telegram 未完成 token+allowed_user_id 绑定时引导启用 WebUI），安装并启动系统服务，结束时按生效环境变量打印下一步指引 |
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

插话与排队：回合运行中，WebUI 默认发送插话（输入框旁可切换为排队，`Ctrl/Cmd+Enter` 临时使用另一种方式）；Telegram 用 `/steer <text>` 插话，普通消息仍进入队列。插话不会打断正在进行的模型请求或工具，而是在当前步骤结束后的下一个安全边界生效；子代理结果和后台终端任务完成通知在父会话运行中也会作为插话送入。步数预算用尽时未生效的插话会转为下一回合执行。

错误重试与撤回：模型请求遇到限流、超时、连接失败、5xx，或代理包装成 400/404/422 的 transient 错误时，会自动指数退避重试（最多 5 次尝试；可重试状态会尽量遵守 `Retry-After`，超过 120s 则直接失败交由用户决定；上下文溢出会先压缩再重试；鉴权失败、配额耗尽、参数校验错误不重试）。仍然失败时：WebUI 可点失败气泡的“重试”，或用户消息上的“撤回/重发”；Telegram 用 `/retry` 撤回上一轮提问并重新发送。撤回会把该提问及之后的回复从活动上下文软归档（保留搜索与审计），消息文本和附件放回输入框供修改（Telegram 直接重发原文）。

记忆和技能由 AI 通过 `memory`、`memory_manage`、`memory_search`、`memory_view`、`memory_list`、`skill_manage` 等工具管理；Telegram 没有 `/memory` 和 `/learn` 命令。记忆库通过 `memory_search` / `memory_list` / `memory_view` 按需检索；`memory.recall_interval` 大于 0 且会话启用 memory 工具集时，普通用户回合会额外自动召回相关条目（首次非寒暄消息查询，之后每 N 轮刷新并在中间复用缓存；记忆库写入或向量补全后会立即刷新；重排分数低于 `memory.recall_min_rerank_score` 的不注入），cron、子代理、后台通知和寒暄/确认消息不自动查。用户明确说“记住这件事”“忘掉那条”或“把这套流程存成技能”时，AI 会在当前回合完成对应操作。后台 self-review 受 `review.enabled` 控制，按 `memory.nudge_interval` 和 `skills.creation_nudge_interval` 触发，不替代当前回合操作。

安装和更新位置：

- Windows 默认：`C:\Users\<you>\.pish\bin`
- Linux 默认：`~/.pish/bin`
- 设置 `PISH_HOME` 时，二进制和状态都跟着 `PISH_HOME` 走。
- `pish start` / `pish stop` 只管理 daemon；`pish setup` 负责写入配置和注册开机启动。

## 记忆与技能

- 记忆库通过 `memory_search` / `memory_list` 查找，用 `memory_view` 读取完整条目，用 `memory_manage` 创建或维护；写入规范与去重规则以系统提示和工具描述为准。
- 技能由 `skill_manage` 维护：frontmatter 的 `name` 必须与技能目录名一致，`description` 非空（建议一句话 60 字符以内，硬上限 1024）；正文建议顺序：标题与简介、When to Use、Prerequisites、How to Run、Quick Reference、Procedure、Pitfalls、Verification（空节可省）；简单技能约 100 行，复杂技能约 200 行；脚本放 `scripts/`、模板放 `templates/`、数据放 `assets/`，按需加载的长文放 `references/`；不要写只指向其他技能的 router 技能。访问已有技能用 `skills_list` / `skill_view`，不要绕过 `skill_manage` 直接改技能目录。

## 配置文件

默认路径：`~/.pish/config.json`，也可以用 `PISH_HOME` 改变根目录。  
API key 明文保存；环境变量优先于文件。

下表列出常见的默认值和取值范围，不代表当前配置；回答当前配置前，请读取 `$PISH_HOME/config.json`（默认 `~/.pish/config.json`）或运行 `pish config get <key>`。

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

`allowed_user_id` 留空时，私聊 bot 发送 `/id` 获取自己的 ID，再填入配置或重新运行 `pish setup`；只有 token 而缺少 `allowed_user_id` 时只能接收 `/id`，不能作为可用对话入口。

### WebUI

WebUI 默认关闭。`pish setup` 在 Telegram 尚未完成 token+allowed_user_id 绑定时会询问是否启用 WebUI（新配置默认建议开启，已有配置保留当前选择为默认），结束时按生效环境变量打印访问地址与登录 token 来源。启用后默认监听 `127.0.0.1:8787`，也可以手动开启：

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

WebUI 设置页的“立即重启”在未修改 `webui.enabled` / `webui.host` / `webui.port` / `webui.token` 时会自动等待重连；修改了这些 WebUI 自身配置后重启，页面不会自动重连，需手动按新地址/端口访问并使用新 token 重新登录。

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
| `memory.recall_interval` | 自动召回刷新间隔（非寒暄用户回合）；0 关闭自动召回（默认 0）；大于 0 时首次消息查询，之后每 N 个用户回合刷新并复用缓存 |
| `memory.recall_min_rerank_score` | 自动召回启用 rerank 时的最低分数门槛（0-1）；重排成功且分数低于门槛的结果不注入；0 表示不设门槛（默认 0.45） |
| `memory.embedding.api_base` / `api_key` / `model` | 记忆库语义检索的独立 embedding 端点；`api_base` 必须填完整 POST 地址（如 `https://host/v1/embeddings`，不会自动补路径）；三项齐全才启用，否则只用关键词检索 |
| `memory.embedding.dimensions` | 可选输出维度（1–16384）；填写后随请求发送并校验返回维度，留空由模型决定；同模型维度变化会自动重嵌入 |
| `memory.rerank.api_base` / `api_key` / `model` | 可选的 rerank 端点；`api_base` 必须填完整 POST 地址（如 `https://host/v1/reranks`，不会自动补路径）；响应兼容 Cohere/Jina 风格的 `results`/`data` 数组（项含 `index` 与 `relevance_score` 或 `score`）；三项齐全才启用，失败或超时保持原检索顺序 |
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

- `~/.pish/presets/<name>.json`：人格预设。顶层是 JSON 数组，≤64 条，以 `user` 开头、`user`/`assistant` 交替并以 `assistant` 结尾；每条只有 `role`、`content` 和可选 `reasoning`（只能写在 assistant 上）；`content` 非空，单字段 ≤200000 字符，总字段 ≤200000 字符，文件 ≤2MiB，未知字段会被拒绝。`reasoning` 会回放到 `reasoning_content` 和 `reasoning` 两个字段；如果目标 endpoint 不接受，删掉该字段。新建会话时，这些模拟消息会作为聊天记录的前几条写入；读不到预设文件时就不注入人格。首次运行或 `pish setup` 生成 `default.json`，不覆盖已有文件。
- 工作区 `AGENTS.md`：项目上下文。`pish setup` 在文件不存在时生成默认模板；系统提示词只自动注入这个工作区文件，不会自动读取仓库里的其他文件。

## 目录与状态

`~/.pish/` 下常见内容：

- `config.json`：配置
- `state.db`：会话、消息、用量、TODO
- `logs/`：日志
- `memories/MEMORY.md`、`memories/USER.md`：记忆与用户画像
- `memories/memory.db`：记忆库数据文件（通过 `memory_search` / `memory_view` / `memory_manage` 工具访问）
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
