# pish 当前功能清单

📋 按源码逐项梳理。`pish` 当前是 `0.0.1`，约 2.3 万行 Rust，核心形态是 **单 daemon + CLI/REPL/headless + Telegram 两个前端 + 内置 cron 调度器**。

## 0. 运行结构

```mermaid
flowchart LR
  CLI[CLI / REPL / headless] -->|JSONL IPC| D[daemon]
  TG[Telegram long-poll] --> D
  D --> S[会话回合循环<br/>流式模型 + 工具]
  S --> P[OpenAI 兼容 API]
  S --> T[16 个内置工具]
  T --> SH[PowerShell / bash]
  T --> FS[工作区文件]
  T --> BG[后台进程]
  S --> DB[(state.db<br/>会话/消息/用量/TODO)]
  CR[Cron 调度器] --> D
  CR --> CQ[(cron.db<br/>执行/incident/notepad)]
  CR --> OUT[cron/output]
  D --> MEM[SOUL.md / MEMORY.md / USER.md / skills]
  D --> UP[更新检查]
```

---

## 1. 顶层 CLI

全局参数，仅用于默认的无子命令模式：

| 参数 | 作用 |
|---|---|
| `-p, --print <PROMPT>` | 非交互执行一条提示词，流式打印后退出 |
| `-c, --continue` | 继续最近一个会话 |
| `--session <ID>` | 恢复指定会话 |
| `--model <NAME>` | 本次会话临时切换模型 |

子命令：

| 命令 | 功能 |
|---|---|
| `pish` | 进入 REPL |
| `pish -p "..."` | headless 单次执行 |
| `pish daemon` | 前台运行守护进程（调试/看日志） |
| `pish start` | 后台启动 daemon；Linux 用系统级 systemd，Windows 用隐藏 VBS |
| `pish setup` | 交互式写配置，并安装/启动系统服务 |
| `pish status` | 输出 daemon 信息 + 服务状态；daemon 不在时也输出服务状态 |
| `pish doctor` | 检查配置完整性、自动启动配置和 daemon 状态；仅 CLI |
| `pish logs [-f]` | 查看最近 100 行日志；`-f` 跟随最新日志并处理轮转 |
| `pish stop` | 先 IPC 请求优雅关闭，超时再平台兜底 |
| `pish restart` | 停止后按已安装服务或直接 spawn 启动 |
| `pish update [--check] [--force]` | 检查/下载 GitHub Release；`--check` 只查询；`--force` 忽略忙碌和开发构建检查 |
| `pish config get/set` | 读写配置 |
| `pish sessions list [--all]/show/rm` | 会话列表（默认隐藏 cron 会话）、历史、删除 |
| `pish cron ...` | 定时任务全套管理 |

`pish config` 支持的 key：

`api_base`、`api_key`、`model`、`context_window`、`workspace`、`telegram.bot_token`、`telegram.allowed_user_id`、`telegram.rich_messages`、`telegram.allow_cjk_rich_messages`、`update_repo`、`max_turn_iterations`、`empty_response_retries`、`truncation_retries`、`max_compression_attempts`、`compression_threshold`、`compression_keep_last_messages`、`compression_model`、`reasoning_effort`、`vision_model`、`vision.replay_recent_images`、`turn_inactivity_timeout_seconds`、`max_cached_sessions`、`max_cached_session_bytes`、`cron.session_retention`。`pricing` 只从 `config.json` 读取。

---

## 2. REPL 与 headless

- REPL 使用 `rustyline`，读取/保存 `~/.pish/history.txt`。
- Ctrl-C 中断当前回合并向 daemon 发 `session.interrupt`。
- daemon 断线后 REPL 会自动重连，并重新打印最近会话摘要。
- headless 遇到断线也会重连，并按 `seq` 基线尝试补打印本轮新产生的 assistant 消息。
- 恢复会话时打印“上次会话”摘要：最近 10 轮，用户消息截 300 字，助手消息 3 行/200 字，最后一条助手消息尽量完整。
- 恢复被 daemon 中断的会话时，会提示 `interrupted_at` 并自动 ack。
- 历史命令会隐藏 tool 结果，只显示用户/助手内容。

REPL 斜杠命令：

| 命令 | 作用 |
|---|---|
| `/quit`、`/exit` | 退出 |
| `/help` | 命令帮助 |
| `/new` | 新建会话 |
| `/resume [id\|序号]` | 列出或恢复会话 |
| `/delete [id\|序号]` | 删除当前或指定会话；删当前后自动新建 |
| `/history [N] [--before <seq>]` | 最近历史；按 `--before` 向前翻页 |
| `/search <query>` | 搜索历史消息（显示 message_id/seq/role） |
| `/read <id> [window]` | 读取该消息前后各 `window` 条上下文（默认 5，最大 20） |
| `/usage` | 当前会话 token 用量 |
| `/model <name>` | 切换当前会话模型 |
| `/reasoning [level]` | 查看/设置思考等级；`auto` 恢复继承全局 |
| `/title <text>` | 设置会话标题 |
| `/stop` | 中断当前回合并停止本会话后台进程；带 turn generation，已结束/正在切换会明确提示 |
| `/status` | daemon + 会话状态 JSON |
| `/memory` | 查看 MEMORY/USER；`/memory add <text>`、`/memory user <text>` 写入 |
| `/compact` | 异步压缩当前会话；立即返回 turn id，进度由 compaction 事件推送 |
| `/queue [list\|cancel <n>\|clear]` | 查看、取消或清空排队消息 |
| `/discard` | 丢弃未知回合并恢复队列 |
| `/skill [name] [request]` | 列出技能，或把技能内容作为提示词提交 |
| `/learn [request]` | 从一个代码目录/文档/URL/当前对话提炼技能，由模型调用 `skill_manage` 落盘 |
| `/cron [list\|add\|rm]` | 快捷 cron 管理；完整管理走 `pish cron` |

---

## 3. 会话系统

- 会话、消息、标题、模型、系统提示词、token 用量（含 cached/reasoning/估算成本）全部持久化到 SQLite。
- 单会话同一时间只跑一个回合；运行中/压缩中/待确认时可排队，用户队列上限 `max_queued_prompts`（默认 32），超限提交返回“队列已满”并把 admission 标为 `cancelled`。
- 后台进程通知（`notice`）不受上限限制，并插到所有用户消息之前；多条 notice 保持到达顺序。
- 每次提交先写入 `turn_admissions`（`submission_id` 幂等，`kind` 区分 user/notice），再进入内存队列；daemon 重启后恢复 `queued` 回合。
- `prompt.attach` 可在提交幂等重试、断线重连或队列恢复后附加到同一回合的事件流；已有前台接收者时不重复投递。
- daemon 重启后恢复的 `queued` 回合若 origin 是 Telegram，最终答案会经 outbox 补发到原 chat（只发一次）。
- 会话回合拥有 durable lease（`session_turn_leases`，generation + 300s TTL，60s 心跳）；lease 丢失会取消当前回合。
- 回合被中断或失败时，已流出的部分文本会作为 assistant 消息落库，并带 `[interrupted]` / `[failed]` 标记。
- daemon 启动时把 `started` admission 标为 `unknown`、暂停该会话队列、插入“结果未知”提示；`/discard`（或 `session.resolve_unknown`）把它们标为 `interrupted` 并恢复队列。
- 首条用户消息自动生成标题，取首行前 50 字符；空标题回退为“新对话”。
- `/model`、`--model`、Telegram `/model` 都只改当前会话模型。
- `/usage` 读每会话 prompt/completion/total/cached/reasoning token 与 `estimated_cost_usd`。
- `session.messages` 支持 `before_seq` 分页、`total/filtered_total`，单条消息内容/工具调用最多返回 4000 字符并标记 `truncated`；`has_attachments` 表示该消息带图片附件。
- 会话级思考等级存 `sessions.reasoning_effort`；NULL 表示继承全局 `config.reasoning_effort`，`auto` 也存 NULL。
- 删除会话要求回合空闲；队列中的 admission 先标 `cancelled`，再级联删 DB，并清理该会话的 shell 状态目录和 attachments 目录。
- `/queue cancel <n>` 会先把消息移出内存队列，再在 DB 中把 `queued` admission 标为 `cancelled`；DB 竞争失败（已开始）时按原位置插回并兜底启动。`/queue clear` 逐条取消，失败的条目恢复。
- `/stop` 携带调用方看到的 `turn_id`：匹配则取消；不匹配返回 `stale`（不误杀新回合）；空闲/启动中分别返回 `not_running` / `starting`。同时 kill 该会话所有运行中的后台进程，watcher 不再发 notice。
- Telegram 使用 `routes` 表把 chat 映射到会话；CLI 不写 route。

### 会话搜索

- SQLite FTS5 `unicode61` 索引；CJK 另建 **trigram** 索引。
- CJK 查询 ≥3 字符走 trigram，不足 3 字符或 trigram 无结果回退 `LIKE`。
- tool 行不进入 trigram 索引，避免大输出撑爆索引。
- 搜索结果 snippet 带 `[命中] …`。
- 压缩归档的旧消息仍可被搜索。
- 每条搜索结果带 `message_id/role/content`；`session_search` 可用 `around_message_id` 回读命中上下文，或用 `before_seq` 向前翻页；CLI/Telegram 对应 `/read` 与 `/history --before`。
- 搜索结果内容截断到 4000 字符并标记 `content_truncated`。

### 上下文压缩

- 每轮 API 调用前、每次工具批次结束后检查；阈值是 `(context_window - max_output_tokens) * compression_threshold`，默认窗口 50%，并计入工具 schema token。
- 预算不再每轮全量 BPE 编码：每条消息写入时缓存 `rough_text_tokens`（ASCII 约 4 字节/token，CJK 等宽字符 1 token/字符）与 `image_count`；上一次请求的 provider usage 记成锚点（`usage_anchor_json`，含历史位置 + 该位置的 message id/seq），命中锚点时预算 = prompt + completion + 新增行的 rough 之和，首行为 assistant 时跳过（已计入 completion）。系统提示变更、prune、压缩提交都会清除锚点；锚点失效时退回全量 rough 求和（仍不做 BPE）。
- **head**：首个 user 请求原文保留；**tail**：token 预算窗口（窗口 2.5%，10K–25K，且 ≤50% 阈值、≤20% 窗口），`compression_keep_last_messages`（默认 20）只是尾部初始目标，预算不足会收缩；最后一条消息永远不进摘要，尾部不会以孤立的 tool 结果开头。
- 当前 user 行被卷入摘要时，提交后原样追加 `[Active request restated after context compaction]`，保证模型仍看到当前请求（图片附件一并复制）。
- 摘要输入上限 160,000 字符：超长时保留头 45% + 尾 55%，中间插入省略标记；切割按 UTF-8 字符边界。
- **确定性 tool-result prune**：`role=tool`、非 `skill_view`、≥8000 字符、不在当前回合、不在最近 8 条、不在 head；只有累计 reclaim ≥4096 token 且能单独把上下文压到阈值以下才提交，否则留给 LLM 摘要。原文归档到 `attachments/<session>/pruned/<message_id>.txt`，DB 内容替换为短 stub，FTS 同步更新。
- would-grow 拒绝：摘要后 token 估算不降反升时拒绝提交，不触碰消息表，并累计 `compression_ineffective`。
- 真实 usage 防抖：压缩提交后置 `compression_verdict_pending`；下一次主模型 usage 若仍 ≥ 阈值则 `compression_ineffective+1`，连续 2 次进入 600s 冷却；低于阈值则清零。
- 摘要失败累计 `compression_failures` 并进入 60/300/900 秒冷却；取消（`Interrupted`）不算失败、不写冷却。floor（system+tools 已超过阈值）会直接进入 600s 冷却，避免每轮重试不可能成功的压缩。
- `max_compression_attempts` 真正限制单次压缩 episode 的尝试数；超限发 `limit` 事件并跳过。
- API 返回上下文超限时强制压缩后重试同一轮。
- 原始消息不删除，只标 `archived=1`，因此仍可 `/search`。
- 摘要消息在 API 重放时按前后角色转成 user/assistant，避免在 transcript 中间插入 system 消息。
- 手动 `/compact` 要求会话空闲且未处于待确认状态；立即返回 `{started, turn_id}`，压缩在后台执行，可被 `/stop` 取消。
- 压缩事件：`started/completed/failed/cancelled/timeout/noop/limit/floor/cooldown/pruned`，另有 `phase=verdict,status=ineffective`；`compression_timeout_seconds`（默认 600，0 关闭）控制单次压缩总超时。
- 压缩后会重建 system prompt。

---

## 4. Agent 回合与模型调用

- 使用 OpenAI 兼容 Chat Completions，支持流式文本、stream usage、工具调用、vision（base64 data URL）。
- 单回合默认最多 **500** 次模型调用（`max_turn_iterations`）。达到 90% 时在最新 tool 消息后注入进度提醒；耗尽后追加一次**不带工具**的总结请求。
- 工具调用先校验：未知工具、重复 id、参数不是 JSON object 都会以 `tool_status=error` 回给模型；连续 3 轮全部非法则回合失败。
- 连续只读工具（read_file/list_files/search_files/session_search/skills_list/skill_view）在批次内并发执行，其余工具串行；结果按原顺序落库。
- 外层超时按工具计算：默认 120s；`terminal` 为其 `timeout`（默认 180s）+30s；`process wait` 为 `timeout`（默认 30s）+15s；`send_file` 固定 300s。工具执行期间每 30s 喂一次回合活动心跳，长任务不会被无活动看门狗误杀。
- 工具消息持久化 `tool_status`（ok/error/timeout/skipped）与 `tool_duration_ms`；中断后的剩余调用标记 `skipped`。
- `stream_options`、`reasoning_effort` 被端点拒绝时自动记住并去掉该字段重试（最多 3 次尝试，已输出内容后不降级）。
- `reasoning_effort` 来自会话覆盖或全局配置；未设置或 `auto` 表示**完全不发送该字段**，使用提供商默认思考行为（不是关闭思考；关闭需显式 `none`）。o1/o3/o4/gpt-5/gpt-6 系列改用 `max_completion_tokens`。
- 回合级重试：429（尊重 `retry after Ns`）、5xx、超时、连接/流错误的退避重试，最多 3 次尝试；已输出内容、401/403、超限重试失败等直接失败。async-openai 传输层自身还会对 429/5xx/连接错误重试最多 3 次。
- 空回复按 `empty_response_retries` 重试，并在下一条消息追加系统提示；耗尽后落库 `(empty)` 并以 `empty_response` 结束。
- `finish_reason=length` 的文本按 `truncation_retries` 提高 `max_tokens` 重试并拼接；工具调用参数不完整时不执行任何工具，先重试再失败。
- 请求超时 120s，流空闲超时 180s，非流式压缩请求 180s；回合无活动超时默认 1800s（`turn_inactivity_timeout_seconds`，0 关闭）。
- 中断/失败时保存已生成的部分文本。
- 回合以 `completed` 结束后，按计数触发**后台自我复盘**（`review.enabled`，cron 会话不触发）：每 N 个完成的用户回合复盘记忆，每 N 次工具迭代复盘技能；计数器在会话重新载入时从持久化历史恢复，重启不会把下一次复盘无限推迟；本回合成功写入 `memory`/`skill_manage` 会重置对应计数（失败或未执行的调用不再抑制复盘）。复盘在独立任务中运行，不阻塞队列：回合返回后会话立即空闲，下一条消息可以开始；新用户回合开始时最多等 2s，让运行中的复盘响应取消（`/stop`、`/delete`、daemon 关闭同样会取消）；被取消/预占的复盘不消耗复盘计数，下一次机会重试，只有完成的复盘才重置计数。复盘启动时快照历史与 system prompt，之后不再读写消息历史；模型只能调用 `memory/skill_manage/skill_view/skills_list`，最多 8 轮，写现有技能前必须在本次复盘中先 `skill_view`（读前写）。复盘 usage（含取消前 provider 已上报的部分 usage）计入会话 totals，`/usage` 与 `pish status` 可见；成功写入后向 Telegram 发一条 `[自审] ...` 摘要（直写 outbox，不再触发 agent 回合）。复盘失败、取消或 panic 只记日志，永不影响回合结果，也不会永久占用会话。
- 历史重放独立为 `transcript` 模块：丢弃 orphan tool 行、补齐缺失的工具结果、丢弃空 assistant、修复角色交替，并对相同输入产生逐字节稳定的消息列表。
- 图片按内容寻址存放：`attachments/<session>/images/<sha256>.<ext>`，同一份字节只落一个文件，删除某条消息不会让别的消息丢图；`attachments_json` 记录 `sha256`/`bytes`/`width`/`height`（旧行仍带 `path`，继续兼容读取）。读取时重算 sha256，不一致或缺失都降级为文本标记，不阻断回合。
- 请求只回放最近 `vision.replay_recent_images`（默认 3）张图，窗口按整批推进（`frontier = ((total-keep)/keep)*keep`），其余图片在原文位置留 `[image attached: sha256:…]` 标记；回放窗口按消息缓存在会话内（上限 64MB/64 条），同一回合的后续请求不再读盘。
- `view_image` 把图片压缩到 ≤2048 边长、≤2MiB 后落盘并发给下一轮；配置 `vision_model` 时改为调用该模型描述图片，只把文字描述返回给主模型（不落盘、不挂图）。
- 回合开始时收到的图片（Telegram 等）在写入 user 消息前压缩并保存到 `attachments/<session>/images/`，`attachments_json` 随消息落库。
- 无 usage 时用同一套 rough 估算记账（不再引入 BPE）；有 usage 时记录 cached/reasoning token 并刷新锚点，按 `pricing` 估算成本。
- 回合事件新增 step/tool/retry/compaction/usage/failed 等；CLI 只在 stdout 输出正文，进度写 stderr。

---

## 5. 内置工具（15 个）

| 工具 | 能力与边界 |
|---|---|
| `read_file` | 带行号读取；`offset/limit`，默认 2000 行、最多 5000 行；总输出最多 100,000 字符；含 NUL 视为二进制拒绝；返回 `full_read`，只有完整读取（offset=1 且读到末尾、未截断）才建立写保护基线 |
| `view_image` | png/jpg/jpeg/webp/gif，≤10MB；解码压缩到 ≤2048 边长、≤2MiB；无 `vision_model` 时落盘并排入下一轮输入，有 `vision_model` 时返回文字描述 |
| `write_file` | 新建文件自动建目录；已存在文件必须先**完整** `read_file` 且磁盘内容未变（部分读取或被 `patch` 后都不算基线）；写完对 JSON/YAML 做“新引入语法错误”提示，不回滚 |
| `patch` | 精确字符串替换；多处匹配必须 `replace_all=true`；可在未读文件上执行，但成功后清除写基线 |
| `list_files` | 目录遍历，遵守 `.gitignore` 与隐藏文件规则；支持 glob 与 `order=discovery|modified`（按修改时间倒序，需全量扫描）；默认 1000、最多 5000；返回 `total_count/truncated/limit_reason` |
| `search_files` | 正则搜索文件内容，`grep` 风格 `path:line:match`；`output_mode=count` 返回按文件聚合计数；支持 glob；默认 200、最多 1000；跳过二进制；返回 `total_count/truncated/limit_reason` |
| `session_search` | 搜索（返回 message_id）/ 列出最近会话 / 读取指定会话 / `around_message_id` 读命中上下文 / `before_seq` 向前翻页；单条内容截 4000 字符 |
| `terminal` | Windows 优先 `pwsh`（PowerShell 7），未安装则回退 `powershell.exe`；Linux 用 bash；每次新起 shell；cwd 与环境变量通过状态文件跨调用保持；超时默认 180s、最大 3600s（外层预算再加 30s）；`workdir` 只对本次生效；`background=true` 启动托管进程；自动注入 `PISH_ORIGIN`；输出 100,000 字符，超出落盘，ANSI 清理，UTF-8 容错；中断退出码 130，超时 124 |
| `process` | `list / poll / log / wait / kill / write / submit / close`；最多 50 个后台进程；输出保留尾部 100,000 字符；完成时发通知 |
| `send_file` | 仅 Telegram 来源可用；按扩展名走 photo/animation/voice/audio/video/document；发送失败降级 document；≤50MB |
| `todo_list` | 读或写入：默认整表替换，`merge=true` 按 id 只改传入字段并追加新项；状态 `pending/in_progress/completed/cancelled`（未识别归为 pending）；多个 `in_progress` 自动只留一个；content ≤4000 字符、≤256 项；重复 id 保留最后一项；悬空/成环 `parent` 自动剪断并在 `notice` 说明；清单不在上下文时（压缩后、新进程）自动以 `[Current task list]` 注入活跃项 |
| `memory` | `memory` / `user` 两个目标；`add/patch/remove` 批量原子操作，只检查最终字符上限；`old_text` 唯一匹配（整条精确 > 字节精确 > 排版折叠），歧义/无命中会返回 `kind` + `closest_entries`；单回合连续失败 4 次后要求停止重试 |
| `skill_view` | 读 `SKILL.md` 或技能内链接文件；阻止路径穿越；单文件 ≤100KB；返回 name/description/category/path/content/linked_files；平台不符直接拒绝 |
| `skills_list` | 列出技能名、描述与分类；`category` 前缀过滤 |
| `skill_manage` | `create/edit/patch/write_file/remove_file/delete`；名字/分类/路径/体积/frontmatter 校验，目录级串行锁 |
| `cronjob_manage` | `create/list/update/pause/resume/remove/run/cancel`；普通 agent 默认不暴露，需 `cron.allow_agent_scheduling=true` |

### 工具集（9 组）

| toolset | 工具 |
|---|---|
| `terminal` | `terminal`, `process` |
| `file` | `read_file`, `write_file`, `patch`, `list_files`, `search_files` |
| `session` | `session_search` |
| `skills` | `skill_view`, `skills_list`, `skill_manage` |
| `memory` | `memory` |
| `todo` | `todo_list` |
| `vision` | `view_image` |
| `messaging` | `send_file` |
| `cronjob` | `cronjob_manage` |

普通会话默认全量工具；cron 任务可按 toolset 过滤。cron 会话永远去掉 `messaging`，`cronjob` 仅在允许 agent 调度时保留。

---

## 6. 系统提示词、人格、记忆、技能

### 提示词拼装

按 stable → context → volatile 三层顺序拼接（线协议仍是一条 system 消息）：

- stable：`~/.pish/SOUL.md`（首次运行/`setup` 自动生成，可编辑；≤20,000 字符，超出保留头 70% + 尾 20%）、完成任务指引、并行工具调用指引、记忆路由指引、`session_search` 指引、技能写入指引、按模型家族追加的 tool-use 强制/执行纪律（gpt/codex/gemini/gemma/grok/glm/qwen/deepseek/muse）、`skills.auto_load` 里的技能全文。程序内不再保留内置人格兜底。
- context：工作区 `AGENTS.md`（≤20,000 字符）；`pish setup` 在工作区没有该文件时生成默认模板。
- volatile：`## Skills` 索引块（使用指导 + `<available_skills>`，按分类分组，单技能分类不打分类头，描述按 `skills.index_desc_limit` 在词边界裁剪）、`MEMORY` / `USER PROFILE` 块（`[百分比 — 已用/上限 chars]`）、`# Runtime`（起始时间含 UTC 偏移、模型、工作区、pish home、OS；跨天时追加“今天的日期”）。
- 会话创建时构建并持久化整条 system prompt；已有会话不自动重建，`/new` 新会话才会使用当前 guidance、记忆和技能索引。每轮 user 消息末尾追加 surface 提示（CLI / Telegram），cron 会话不加；技能索引相对 system prompt 发生变化时，追加一次变更提示（新增/移除的技能）。

### 记忆

- 文件：`memories/MEMORY.md`（2200 字符）、`memories/USER.md`（1375 字符）。
- 条目用 `§` 分隔；读取时去掉 BOM、去空、顺序去重。
- `add` / `patch` / `remove` 批量操作整体原子（失败不落盘），只检查最终大小；纯删除批次允许在超限时收缩。
- `add` 幂等：同内容条目已存在时不重复添加。
- `patch` 只替换一条条目中的一个 span：span 在条目内出现多次 → `ambiguous_span`；替换后无变化 → `noop`；模型打错引号/破折号时按排版折叠定位再回写原文。
- `old_text` 歧义 / 无命中会返回候选条目；空库以外的批次禁止删光全部条目（`would_empty`，单条 remove 例外）。
- 超限返回 `over_budget` + 当前条目，并说明需要释放多少字符；提示按“一个批次内先删/缩短再新增”重试。
- 文件含超过全库上限的单条（外部追加或上限被下调）时先落 `.bak.<ts>` 快照并拒绝改写（`drift`）；纯删除允许，但删掉超限条目同样先备份；备份失败则不写。
- 使用进程内 Mutex + 文件锁，避免并发写入丢条目。
- 写入文件 0600，目录 0700。
- `/memory` 写入的提示是“新会话生效”；压缩重建 system prompt 后当前会话也可能看到新条目。

### 技能

- 目录：`~/.pish/skills/[<category>/...]/<dir>/SKILL.md`，递归扫描最多 6 层（`ignore` walker，跳过隐藏项与 `references/templates/assets/scripts`）；分类取相对路径的父级，空则为 `general`。
- `pish setup` 会在 `~/.pish/skills/pish-guide/SKILL.md` 生成默认使用指南（CLI、配置项、服务、更新、人格/项目上下文）；已存在则不覆盖。
- frontmatter：`name`/`description` 取顶层；`platforms`、`requires_toolsets`、`fallback_for_toolsets`、`requires_tools`、`fallback_for_tools` 先取顶层，缺失时取 `metadata.hermes.<key>`；列表元素支持字符串或数组。YAML 坏了退回逐行 `name:` / `description:`，目录名兜底。
- 条件过滤：`requires_*` 必须全部满足，`fallback_for_*` 命中任一则隐藏；`platforms` 为空或含当前 OS（`windows`/`linux`）才可用。`skill_view` 显式加载只做平台检查。
- 名称解析：`name` 或目录名匹配；重名时用 `category/dir_name`，仍有歧义报错。
- `skill_view` 返回 `SKILL.md` + 按类分组的链接文件：`references/*.md`、`templates/*`（md/py/yaml/yml/json/tex/sh）、`assets/*`（全部，递归）、`scripts/*`（py/sh/bash/js/ts/rb），每组最多 100、总计 200。
- 技能文件禁止 `..`、绝对路径、跳出技能目录；单文件 ≤100KB。
- `skill_manage` 写入：名称/分类段必须 `^[a-z0-9][a-z0-9._-]{0,63}$`，分类最多 2 段；`create`/`edit` 要求 frontmatter `name` 等于技能名、`description` 非空且 ≤1024、内容 ≤100k 字符；`write_file`/`remove_file` 的 `file_path` 首段必须是四个支持目录之一；内容 ≤1MiB；写入 0600、目录 0700。
- 使用统计写在 `skills/.usage.json`（隐藏文件，不进索引）：`view_count`、`use_count`、`last_used_at`、`created_by`。
- `/skill name request` 会把技能内容拼成 `[Skill: name] ...` 后作为一轮用户提示提交。
- cron 任务可注入技能内容；运行期读不到（任务创建后技能被删）只记日志并在提示里列出被跳过的技能，preflight 仍然严格校验。

---

## 7. 持久 shell、后台进程与通知

### Shell

- Windows 使用 `powershell.exe -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass`。
- Linux 使用 `bash --noprofile --norc`。
- 每次命令生成临时脚本；命令结束后把 cwd 和导出的环境写回状态文件，下一条命令从这里继续。
- 超时/中断会杀整个进程组（Unix）或 `taskkill /T /F`（Windows）。
- 输出 UTF-8 增量解码、ANSI 转义清理。
- 超过 100,000 字符时保留头 40% / 尾 60%，完整输出落盘；单文件最多 5MB；spill 文件 7 天后清理。

### 后台进程

- 通过 `terminal background=true` 启动，返回 `proc-xxxxxxxx`。
- 每个进程有 stdin/stdout/stderr 管道，输出保留尾部 100,000 字符。
- `process poll` 只返回自上次 poll 以来的新输出；`log` 按行分页；`wait` 阻塞到退出或超时。
- 支持向 stdin 原始写入、写一行、关闭 stdin；支持杀进程树。
- 进程结束后默认发完成通知：进程 id、exit code、命令、输出尾部 2000 字符。
- 多个后台进程完成时合并成一批，作为一个新的 agent 回合处理；Telegram 来源会把最终回复发回对应 chat。
- 通知 channel 关闭时退回直接写会话消息。

---

## 8. Telegram 适配器

启用条件：`telegram.bot_token` 非空。`allowed_user_id` 可以留空；此时 Telegram 只响应私聊里的 `/id` / `/start`，用于首次获取用户 ID，其他消息一律忽略。填入 ID 后恢复白名单。

### 安全与入口

- 只处理白名单用户的 **私聊**；其他用户/群聊静默忽略。
- 出站消息也校验目标 chat 必须是白名单用户的正数 chat id。
- long polling；启动注册 bot command menu。
- Telegram 消息命令在创建会话之前分发，所以 `/help` 不会产生空会话。
- 每个 chat 通过 `routes` 固定一个当前会话。

### Telegram 命令

`/start`、`/id`、`/help`、`/new`、`/resume`、`/delete`、`/history`、`/search`、`/read`、`/usage`、`/model`、`/reasoning`、`/title`、`/stop`、`/status`、`/memory`、`/compact`、`/queue`、`/discard`、`/skill`、`/learn`、`/cron`。

`/id` 在未配置 `allowed_user_id` 时出现在命令菜单，并在私聊里直接返回发送者 ID；配置后隐藏。`start` / `doctor` 只在 CLI，不注册为 Telegram 命令。

`/stop` 总是取消当前回合/压缩（`turn_id: null`），回复 `interrupted/stale/not_running/starting` 和后台进程停止数量；`/compact` 立即回复“压缩已开始”并由后台事件推送完成/失败/取消/超时；`/queue [list|cancel <n>|clear]` 管理排队消息。

`/history [N] [--before <seq>]` 向前翻页；`/read <message_id> [window]` 读命中上下文；`/reasoning [level]` 查看或设置思考等级。

`/cron` 支持：

`list`、`show`、`add/create`、`pause`、`resume`、`remove`、`run`、`cancel`、`status`、`runs`、`incidents`。

### 媒体

- 照片：下载后作为 vision 图片，默认提示“请查看这张图片”；下载前检查 20MB 上限。
- 图片文档：按 MIME/扩展名识别 png/jpeg/webp/gif，也作为 vision 图片。
- 其他文档：下载到 `attachments/<session>/`，在文本后追加 `[file: 路径]`。
- 语音、音频、视频、视频消息、动画：下载并追加附件路径；**不做转写**。
- 文档/媒体下载上限 20MB；上传上限 50MB。
- 文件名做 basename 清洗，避免路径穿越；文件名前缀 Telegram `unique_id`，避免同一会话内同名覆盖。
- 收到的图片在回合开始时统一解码压缩（≤2048 边长、≤2MiB）并存入 `attachments/<session>/images/`，随 user 消息持久化；daemon 重启后仍可重放。

### 输出

- 回合中每 4 秒发送 typing 状态。
- 多迭代回合的正文按迭代分段：新迭代开始或工具调用前先发出已缓冲的正文，每段作为独立消息按顺序发送。分段按**内容归一化去重**（空白折叠后比对已发集合），不依赖迭代序号，因此事件重复或乱序都不会重发或漏发；整回合没有任何正文时才发送「完成」占位。
- 全进程只建一个 `TelegramClient`（`OnceLock` + 复用连接池），outbox、cron 投递、`send_file`、后台通知共用它；改 `telegram.bot_token` 需要重启 daemon。
- 最终回复、中断/失败提示、后台进程通知先写 `telegram_outbox` 账本再发送：失败按 30s/120s（或 `retry after Ns`）重试，最多 3 次或 24 小时后放弃；daemon 重启时把残留 `sending` 改为待发并加 `♻️ Recovered reply — may be a duplicate` 前缀。cron 投递仍走 `CronService` 自己的台账。
- 入站消息用 `telegram:<chat_id>:<message_id>` 作为 admission 的 `submission_id`，Telegram 重投不会产生第二个回合。
- 最终文本按内容选择发送形态：含 **rich 可渲染构造**（管道表格、任务列表、`<details>`、`$$` 块级公式）时优先走 Bot API 10.1 `sendRichMessage`（`telegram.rich_messages`，默认开启），其余回复继续用 MarkdownV2，保证字体与间距一致。CJK 内容默认仍走 MarkdownV2（Telegram Mac/Desktop 的 rich 渲染有字形重叠），需要时用 `telegram.allow_cjk_rich_messages=true` 打开；`<details>` 内嵌公式会让 Telegram Desktop 6.9.1 崩溃，这类消息直接跳过 rich。端点不存在（404/unknown method）时一次性关闭 rich，之后全部回落。
- MarkdownV2 没有表格语法：管道表格重写成 `**行标题**` + `• 列: 值` 分组。数据行比表头多一列时用第一列做标题（row-label 列），否则用第一个非空单元格做标题并跳过与之重复的列值。单元格只在未转义、且不在行内代码里的 `|` 上切分，`` `ls | grep` ``、`\|`、`` don`t | it`s `` 都不会错列；围栏代码里的 `|` 原样保留；重写漏掉的表格（例如引用块内的）渲染时也输出 `\|` 而不是裸分隔符。
- 发送失败按类别处理：Telegram 拒绝（`can't parse entities` 等）或本机错误时，把 MarkdownV2 标记剥离成纯文本重发，读者不会看到裸 `**`、反引号或 `|`；可能已到达的失败（超时、连接中断、Telegram 5xx、429 限流）不换形态重发，交给 outbox 用同一原文重试，错误文本里的 `retry after Ns` 直接成为重试延迟。
- 回复只渲染一次 MarkdownV2，再按 UTF-16 单元切块：切点在原子单元之间（转义对、行内代码、围栏、`[链接](...)` 都不会被切开），每块在尾部补齐它打断的实体/围栏，下一块开头重新打开；超过 8 块改为整份发送 `reply.md` 文件，避免连续 `sendMessage` 触发限流。
- 跨块的实体自动闭合/重开：`*粗体*`、`_斜体_`、`~删除~`、`||剧透||` 被切开后，前一块补闭合、后一块补打开；转义过的标记与代码里的标记不参与配对。单块仍装不下（例如一段超过 4096 的整块代码）才落 `reply.md`。
- Telegram 专有 MarkdownV2 构造：`||...||` 渲染为折叠剧透；prose 里常见 LaTeX 宏（`\rightarrow`、`\leq`、`\alpha` 等）转成 Unicode 符号，`$x \leq y$` 这种只含宏的行内公式连美元号一起去掉；代码、路径（`C:\in`）、URL 里的反斜杠原样保留。rich 消息额外转义货币 `$`（`$5`、`US$ 10`），保留 `$$...$$` 与公式型 `$...$` 交给客户端排版。
- `send_file` 按扩展名选择 photo/animation/voice/audio/video/document，失败降级 document。
- `pish status` 中暴露 `telegram_health`：`starting/running/stopped/error/disabled`。

---

## 9. Cron 定时任务

### 9.1 调度表达式

| 形式 | 示例 | 说明 |
|---|---|---|
| 5 段 cron | `*/5 * * * *`、`0 9 * * MON` | 交给 croner，支持命名星期/月份 |
| 间隔 | `30m`、`every 2h`、`hour`、`2 hours` | 循环 interval |
| 一次性延迟 | `in 30m` | 转成绝对时间，只跑一次 |
| ISO 时间 | `2026-12-02T15:00:00+08:00`、`2026-12-02`、`2026-12-02 15:00` | 无时区按任务/全局时区解释 |
| 自然语言 | `every monday 9am`、`weekdays at 9am`、`monday, wednesday at 3pm`、`daily 9am`、`weekends at 10am` | 转成 cron；支持 noon/midnight、am/pm |

- 每个任务可有自己的 IANA 时区；否则用 `cron.timezone`，再否则系统本地时区。
- 支持 DST/时区偏移修复：扫描时发现存储偏移与当前时区不一致，会重算下一次而不提前/延后跑。
- 一次性任务过期超过 120 秒且未开 catch-up，会记为 missed 并置 completed。
- 周期任务迟到在宽限期内直接跑；超出宽限期按 missed 记录。宽限默认是周期的一半，钳制 120–7200 秒；`grace_minutes` 可覆盖，最大 1440 分钟。
- 错过多个周期时只跑“最新一次”；默认 `catch_up_missed=true`，可全局或按任务关闭。
- 同一时刻只允许一个任务实例运行；全局并发可用 `cron.max_parallel_jobs` 限制。

### 9.2 任务配置项

任务支持：

- `name`、`prompt`、`schedule`、`repeat`、`timezone`
- `deliver` / `failure_deliver`：`telegram` 或 `local`
- `catch_up`：on/off
- `wrap_response`：on/off/inherit
- `skills`：可注入多个技能
- `script`：运行前预处理脚本
- `no_agent`：只跑脚本并投递 stdout，不调用模型
- `monitor`：URL 或脚本，输出变化时才运行 agent
- `context_from`：注入上游任务的最新输出；`self` 表示自己
- `continuity`：注入自己上一次输出
- `enabled_toolsets`：限制该任务可见工具
- `workdir`：绝对路径运行目录
- `grace_minutes`
- `paused` / `paused_reason`
- 内部字段 `interpreter`：jobs.json 可写，CLI/工具创建未暴露

约束：

- prompt、script、skills 至少有一个。
- `no_agent` 必须有 script，且不能与 monitor 同用。
- monitor 只能脚本或 URL 二选一。
- workdir 必须是存在的绝对路径。
- timezone 必须是合法 IANA 名称。
- `deliver=telegram` 要求 Telegram 已配置。
- `context_from` 引用必须存在。
- `enabled_toolsets` 名称必须合法。
- 一次性任务的 repeat 默认 1；周期任务 repeat≤0 表示永久。

### 9.3 单次运行流水线

1. **preflight**（默认开）：校验配置、脚本存在、技能存在、schedule 合法性。
2. **no_agent 分支**：跑脚本；成功且 stdout 非空则保存输出并投递；空输出或 `wakeAgent:false` 跳过；脚本失败记失败。
3. **monitor 门控**：拉 URL/跑脚本，SHA-256 对比上次输出；无变化直接成功跳过；首次运行记录 baseline 并把内容作为上下文；变化时生成 unified diff + 当前输出。
4. **script 预处理**：stdout 注入 prompt；失败时把 `Script Error` 作为证据交给 agent，而不是直接判失败。
5. **组装 prompt**：技能 → cron 提示 → 当前运行时间 → notepad → 上游 context → 上次输出 → script 输出 → monitor 变化 → 任务 prompt → 手动运行附加上下文。
6. **创建独立 cron 会话**：标题 `cron: <name>`，使用任务 workdir 和 toolset 限制，seed shell cwd。
7. **跑一个正常 agent 回合**：支持流式；cron 模式有 agent 不活动超时，默认 600 秒，可用 `PISH_CRON_TIMEOUT` 覆盖，0 表示不限。
8. **结果判定**：
   - 以 `[CRON_FAILURE]` 开头 → 失败。
   - 等于/首行/末行为 `[SILENT]`、`SILENT`、`NO_REPLY`、`NO REPLY` → 静默成功，不投递。
   - 其他 → 正常报告并投递。
9. **保存输出文档**：`cron/output/<job-id>/YYYYMMDD-HHMMSS-mmm.md`，包含 prompt、response、字符数、模式、运行时间。
10. **记录执行台账**、更新 last_status/last_error/failure_streak、计算下一次运行。
11. **投递**：按 deliver/failure_deliver；默认 Telegram 启用时用 telegram，否则 local。
12. **清理输出**：默认每个任务保留 50 份，0 表示不清理。

### 9.4 失败、重试与告警

- 失败通知默认跟随 `deliver`，可用 `failure_deliver` 单独指定。
- `wrap_response` 开启时，投递内容带任务名、Job ID、启停命令头部/尾部。
- 连续失败 streak 达到 `failure_nudge_threshold`（默认 3）时，在失败通知里追加“建议检查/暂停任务”。
- incident 用错误签名去重：折叠空白、把时长数字替换为 `<duration>`、截 200 字符；同一签名合并 occurrences。
- 重复告警间隔默认 6 小时；成功后自动 resolve 该任务的 incident；`ack` 可手动 closed。
- 取消的运行不算失败，不增加 streak。
- 只有投递失败、任务本身成功时，记录 `delivery_failed`，不增加失败 streak。
- **不可达重试**：仅当失败发生在模型产生任何 assistant/tool 消息之前：
  - `model_unreachable`：5 分钟、15 分钟、30 分钟重试；
  - `storage_busy`：1 分钟、5 分钟重试；
  - 只对周期任务、启用且未暂停的任务生效；若自然下一次运行更早，则不 park 重试。
- **Provider 配额 hold**：错误里出现 `retry after Ns` 时，hold 到 `N+60s`；interval 任务等到该时刻，cron 任务等到窗口后的下一个 cron occurrence。hold 期间扫描跳过。
- 失败通知在 retry park 时抑制，避免重试阶梯刷屏。

### 9.5 执行台账与 notepad

`cron/cron.db` 三张表：

- `cron_executions`：`claimed/running/completed/failed/interrupted/cancelled/missed/unknown`，记录 source、scheduled_instant、started/finished、error、detail、delivery_outcome。
- `cron_incidents`：`detected/alerted/resolved/closed`，记录 error_sig、failure_type、occurrences、首次/最后时间、告警时间。
- `cron_notepad`：任务级持久 key-value，注入每次 prompt；key ≤128 字符、单值 ≤16KiB、总量 ≤64KiB。

其他持久化：

- `cron/jobs.json`：任务定义，文件锁 `.jobs.lock`。
- `cron/.tick.lock`：防止多 tick 并发扫描。
- `cron/ticker_heartbeat` / `cron/ticker_last_success`：调度器心跳。
- 执行台账只保留最新 1000 条终态记录。
- daemon 重启时，`claimed/running` 的执行记录改为 `unknown`，不会自动重试。
- 旧格式 `jobs.json`（字符串 schedule、老字段名）会一次性迁移；旧 OS 定时 tick 任务会被清理（Windows schtasks / Linux systemd timer）。

### 9.6 调度器

- 每 **60 秒** tick 一次；同时监听手动 trigger channel。
- tick 时在文件锁保护下扫描所有任务：
  - 修复旧记录/暂停标记；
  - 跳过 legacy 解析失败任务；
  - 处理 quota hold；
  - 计算/修复 next_run；
  - 处理 DST 偏移；
  - 判定 due / missed / catch-up；
  - 记录 missed 台账；
  - 派发。
- `cron.status` 输出：心跳是否新鲜（≤180 秒）、心跳年龄/PID、上次成功年龄、任务数、scheduled/paused/completed/error 计数、运行中 job id、due 数、下一次运行时间。
- `cron doctor` 检查：空 payload、no_agent 缺脚本、monitor 冲突、脚本不存在、workdir 不合法、Telegram 未配置、legacy schedule、toolset 非法、一次性任务过期等。
- 手动运行不推进 `next_run_at`，也不增加 repeat 计数；会在 prompt 里附加 `## Run Context`。
- 删除任务会先取消运行中实例并最多等 5 秒，再删任务和 notepad。

### 9.7 三种管理入口

| 入口 | 能力 |
|---|---|
| CLI `pish cron` | `add/create/list/show/edit/pause/resume/remove/run/cancel/status/runs/incidents/notepad/doctor/tick`，最完整 |
| Telegram `/cron` | `list/show/add/create/pause/resume/remove/run/cancel/status/runs/incidents` |
| Agent 工具 `cronjob_manage` | `create/list/update/pause/resume/remove/run/cancel`，受 `cron.allow_agent_scheduling` 控制 |

---

## 10. 配置、环境变量与路径

### 配置

`~/.pish/config.json`：

- `api_base`、`api_key`、`model`、`context_window`（默认 128000）、`workspace`（默认 `~/pish-workspace`）
- `telegram.bot_token`、`telegram.allowed_user_id`（可留空；先启动 Telegram，私聊发送 `/id` 获取后再填）
- `telegram.rich_messages`（默认 true）：用 Bot API 10.1 rich 消息发原生表格/任务列表/`<details>`/块级公式
- `telegram.allow_cjk_rich_messages`（默认 false）：允许中文等 CJK 内容走 rich 消息（客户端有字形重叠风险）
- `update_repo`：GitHub `owner/name`
- `cron`：
  - `catch_up_missed`（默认 true）
  - `allow_agent_scheduling`（默认 false）
  - `retry_unreachable`（默认 true）
  - `preflight`（默认 true）
  - `wrap_response`（默认 true）
  - `max_parallel_jobs`（None 不限）
  - `output_retention`（默认 50）
  - `session_retention`（默认 20）：cron 会话保留个数；更旧的会话行连同 `shell/`、`attachments/` 目录一起删除，0 表示全部保留
  - `script_timeout_seconds`（默认 3600）
  - `failure_repeat_alert_hours`（默认 6）
  - `failure_nudge_threshold`（默认 3）
  - `timezone`
- `max_cached_sessions`（默认 32，0 不限）：daemon 内存中保留的会话数；只淘汰空闲且无排队、无自审、无其他持有者的会话
- `max_cached_session_bytes`（默认 256MiB，0 不限）：会话历史与图片缓存的近似内存预算
- `memory.nudge_interval`（默认 10，0 关闭）：每 N 个完成的用户回合触发一次记忆复盘
- `skills.index_desc_limit`（默认 60，读取时 clamp 到 60..=1024）：技能索引描述字符上限
- `skills.auto_load`（默认空）：每个新会话全文注入的技能名
- `skills.creation_nudge_interval`（默认 10，0 关闭）：每 N 次工具迭代触发一次技能复盘
- `review.enabled`（默认 true）：关闭后台自我复盘（`/learn` 不受影响）
- `review.max_seconds`（默认 600，0 关闭）：单次后台自审的总时限，防止多轮工具调用无限拖长
- `reasoning_effort`：全局默认思考等级（auto/none/minimal/low/medium/high/xhigh/max），会话可覆盖
- `vision_model`：`view_image` 的辅助 vision 模型；不配置时不做“关闭”，而是把图片挂到会话，由当前会话模型直接看图（默认模型）
- `vision.replay_recent_images`（默认 3，0 关闭回放）：每次请求把最近几张图以像素回放给模型，更早的图片只留 `[image attached: sha256:…]` 文本标记

`pish setup` 会交互式写入这些配置，并在结束时安装/启动系统服务；API key 明文写盘。配置已存在时，选择 `n` 不会退出：会加载现有配置作为默认值继续走一遍，直接回车保留当前值；API key / Telegram token 不回显，输入 `-` 可清除。选择 `y` 则重新填写。

- 模型：先请求 `GET {api_base}/models`，用上下键从返回列表选择；列表末尾有“手动输入”，也可以直接手输模型名。请求失败或非交互终端时回退为手输。
- 思考强度：配置流程会询问 `reasoning_effort`（auto/none/minimal/low/medium/high/xhigh/max），`auto` 写为空（继承提供商默认）。
- Telegram 用户 ID：可以留空；留空时 daemon 仍启动 Telegram，私聊发送 `/id` 获取后再填。
- 人格：首次运行/`setup` 在 `~/.pish/SOUL.md` 写入默认内容，之后完全以该文件为准；`setup` 不覆盖已有文件。
- 项目上下文：`setup` 在 workspace 生成默认 `AGENTS.md`（已存在则跳过），系统提示词只注入该文件。
- 默认技能：`setup` 在 `~/.pish/skills/pish-guide/SKILL.md` 生成使用指南（CLI、配置项、服务、更新），已存在则跳过。

### 环境变量

| 变量 | 作用 |
|---|---|
| `PISH_HOME` | 状态根目录，默认 `~/.pish` |
| `PISH_API_BASE` / `PISH_API_KEY` / `PISH_MODEL` | 覆盖配置 |
| `PISH_WORKSPACE` / `PISH_CONTEXT_WINDOW` | 覆盖工作区和上下文窗口 |
| `PISH_MAX_TURN_ITERATIONS` / `PISH_EMPTY_RESPONSE_RETRIES` / `PISH_TRUNCATION_RETRIES` | 覆盖回合预算与恢复重试 |
| `PISH_MAX_COMPRESSION_ATTEMPTS` / `PISH_COMPRESSION_THRESHOLD` / `PISH_COMPRESSION_KEEP_LAST_MESSAGES` / `PISH_COMPRESSION_MODEL` | 覆盖压缩策略 |
| `PISH_MAX_OUTPUT_TOKENS` | 输出预留 token（压缩阈值从窗口中减去）；0/空表示不预留 |
| `PISH_MAX_QUEUED_PROMPTS` | 单会话用户队列上限，默认 32 |
| `PISH_COMPRESSION_TIMEOUT_SECONDS` | 手动压缩总超时，默认 600；0 关闭 |
| `PISH_TURN_INACTIVITY_TIMEOUT` | 回合无活动超时秒数；0 表示禁用 |
| `PISH_REASONING_EFFORT` | 覆盖全局思考等级 |
| `PISH_VISION_MODEL` | 覆盖 `view_image` 的辅助 vision 模型 |
| `PISH_TELEGRAM_TOKEN` / `PISH_TELEGRAM_USER_ID` | 覆盖 Telegram |
| `PISH_UPDATE_REPO` | 覆盖更新仓库 |
| `PISH_CRON_MAX_PARALLEL` | 覆盖 cron 并发；0 表示不限 |
| `PISH_CRON_SCRIPT_TIMEOUT` | 覆盖脚本/监控超时；0 表示不限 |
| `PISH_CRON_TIMEOUT` | cron agent 不活动超时秒数；0 表示不限 |
| `PISH_POWERSHELL` | Windows PowerShell 可执行文件；默认优先 `pwsh.exe`（PowerShell 7），否则 `powershell.exe` |

### 目录布局

`~/.pish/` 下：

- `config.json`、`state.db`、`pish.lock`、`pish.sock`、`daemon.pid`、`ipc.token`
- `logs/pish*.log`
- `memories/MEMORY.md`、`memories/USER.md`
- `skills/<name>/SKILL.md`（`setup` 会生成默认的 `skills/pish-guide/SKILL.md`）
- `attachments/<session-id>/`：Telegram 下载的原始附件
- `attachments/<session-id>/images/`：压缩后的会话图片（`attachments_json` 引用，0600）
- `attachments/<session-id>/pruned/`：被确定性 prune 替换的原始工具输出（0600）
- `shell/<session-id>/`（临时脚本、cwd/env 状态、spill）
- `cron/jobs.json`、`cron/cron.db`、`cron/output/`、`cron/scripts/`、心跳/lock 文件
- `history.txt`、`update.json`
- `SOUL.md`（首次运行/`setup` 自动生成；可直接编辑）

Unix 下 `PISH_HOME` 必须是当前用户所有且 0700，否则 daemon 拒启；文件写入走 0600 + 临时文件 rename。

---

## 11. Daemon、IPC、服务与更新

### Daemon

- 文件锁保证单实例。
- 启动时：恢复中断回合、清理旧 cron tick、初始化 cron、恢复 cron 台账、启动后台通知消费者、启动 cron ticker、启动更新检查；Telegram 启用时先恢复 outbox 残留 `sending` 行并启动投递 worker，再启动 Telegram。
- 监听本地 socket；退出时删除 pid/token。
- `runtime.shutdown` 触发优雅关闭；cron 会 cancel_all。

### IPC

- JSONL，一行一条消息；请求/响应按 `id` 关联；事件由 daemon 主动推送。
- Unix：检查 peer uid 与当前 euid 相同。
- Windows：daemon 每次启动生成 `ipc.token`，客户端必须先 `runtime.authenticate`，token 常量时间比较。
- socket 名：支持命名空间时用 `pish-<PISH_HOME hash>`，否则用文件 socket。

IPC 方法：

`runtime.describe`、`runtime.busy`、`runtime.shutdown`、`runtime.authenticate`（Windows）、`session.create/resume/messages/list/search/set_model/set_title/interrupt/delete/compact/usage/ack_interrupted/resolve_unknown`、`session.queue`、`session.queue_cancel`、`session.queue_clear`、`memory.get/append`、`prompt.submit`、`prompt.attach`、`cron.trigger/cancel/tick/status`。

`prompt.submit` 响应含 `accepted/started/queued/paused/attached/already_attached/status/admission_id/turn_id/position`；`prompt.attach` 接受 `admission_id` 或 `turn_id`，返回 `{attached, running|status, receiver_count}`；`session.compact` 返回 `{started, turn_id}`；`session.interrupt` 返回 `{interrupt: {status, turn_id|current_turn_id}, background_killed}`；`session.queue` 返回 `{session_id, paused, queued, items}`。

回合事件（所有事件 data 都带 `session_id`）：`turn.started`、`turn.step`、`text.delta`、`reasoning.delta`、`tool.started`、`tool.completed`、`retrying`、`compaction`、`usage`、`turn.completed`、`turn.interrupted`、`turn.failed`、`stream.lagged`。`stream.lagged` 表示广播缓冲溢出，最终结果以消息历史为准。

### 系统服务

- Windows：写 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 启动项，值为 `wscript.exe //B "<PISH_HOME>\daemon.vbs"`；VBS 设置 `PISH_HOME` 后以窗口样式 0 隐藏运行 `pish daemon`，不创建前台黑窗。旧的 `daemon.cmd` 会被清理。
- Linux：写 `/etc/systemd/system/pish.service`，`User=root`、`Restart=on-failure`、`RestartSec=3`、`WantedBy=multi-user.target`；`systemctl daemon-reload && systemctl enable pish.service`。不再使用 systemd user service，也不再依赖用户 DBus/linger。
- `pish setup` 安装并启动；`pish start` 只启动；`pish restart` 停止后再启动；未安装服务时直接 spawn daemon。
- `pish stop` 先尝试 IPC 优雅关闭；3 秒未停再平台兜底（Windows 精确 PID `taskkill /T /F`，Linux `systemctl stop pish.service`）。
- Linux `/restart` 的 helper 在已安装 systemd 服务时通过 `systemd-run` 启动到独立 transient unit，避免旧 daemon 退出时被 `KillMode=control-group` 一起杀掉；未安装服务时退回普通后台进程。
- `pish doctor` 检查配置文件、API base/key/model、workspace、Telegram 一致性、update_repo、自动启动文件和 daemon 状态；只存在于 CLI，不注册 Telegram 命令。

### 更新

- 配置 `update_repo` 后，daemon 每小时检查一次，24 小时缓存；结果写入 `runtime.describe` 的 `update` 字段。
- `pish update --check` 查询 GitHub stable release，打印当前/最新版本和 release notes URL。
- `pish update` 只在 daemon 正在运行时停止，替换二进制后只在原本运行时重启；有会话忙碌时默认拒绝，`--force` 强制。
- 开发构建（`target/debug`、`target/release`、`target/dist`）默认拒绝自更新，`--force` 可覆盖。
- 资产格式与 cargo-dist 对齐：Windows `pish-<target>.zip`，Linux `pish-<target>.tar.xz`；`self_update` 负责下载、校验和解压。
- 不是自动安装：daemon 只检查并缓存，安装由 `pish update` 显式触发。

### 日志

- `flexi_logger` 写文件；单文件 10MB 轮转，保留 5 个。
- `pish logs` 默认打印最新日志尾部 100 行；`-f` 跟随并自动切换新轮转文件。
- REPL 历史单独存 `history.txt`。

---

## 12. 关键上限速查

| 项目 | 上限/默认 |
|---|---|
| 单会话用户排队 | `max_queued_prompts`，默认 32（notice 不受限） |
| 内存会话缓存 | `max_cached_sessions` 默认 32、`max_cached_session_bytes` 默认 256MiB；只淘汰空闲会话 |
| cron 会话保留 | `cron.session_retention` 默认 20；超出后删除 DB 行与 `shell/`、`attachments/` 目录 |
| 单回合工具轮次 | 100 |
| 后台进程 | 50 |
| `terminal` 超时 | 默认 180s，最大 3600s；外层预算 +30s |
| 工具外层超时 | 默认 120s；`process wait` +15s；`send_file` 300s |
| Telegram outbox | 最多 3 次尝试 / 24 小时 |
| shell 输出 | 100,000 字符；spill 5MB，7 天清理 |
| 后台进程输出 | 尾部 100,000 字符 |
| `read_file` | 默认 2000 行，最大 5000 行，100,000 字符 |
| `list_files` | 默认 1000，最大 5000 |
| `search_files` | 默认 200，最大 1000 |
| 图片 | 源文件 10MB；压缩后 ≤2048 边长、≤2MiB |
| Telegram 下载/上传 | 20MB / 50MB |
| Telegram 单条消息 | 4096 UTF-16 |
| Telegram 单条 rich 消息 | 32768 字符（超长拆成多条，超过 8 条落 `reply.md`） |
| MEMORY / USER | 2200 / 1375 字符 |
| 技能文件 | 100KB |
| 压缩阈值 | `(context_window - max_output_tokens) * compression_threshold`，默认 50% |
| 压缩保留 | 最近 20 条为目标，token 预算可收缩；最后一条永不摘要 |
| 压缩尾部预算 | 窗口 2.5%（10K–25K），且 ≤50% 阈值、≤20% 窗口 |
| 压缩输入 | 160,000 字符（头 45% + 尾 55%） |
| 压缩超时 | `compression_timeout_seconds`，默认 600s |
| prune 门槛 | ≥8000 字符 / 单次 ≥4096 token 且能压到阈值以下 |
| cron tick | 60s |
| cron 心跳新鲜度 | 180s |
| cron 单次脚本/监控 | 默认 3600s |
| cron agent 不活动超时 | 默认 600s |
| cron 输出保留 | 默认 50 份/任务 |
| cron 执行台账 | 最新 1000 条 |
| missed 计数封顶 | 1000 |
| notepad | key 128 字符，单值 16KiB，总量 64KiB |
| 日志轮转 | 10MB × 5 |

---

## 13. 明确的限制与未实现

- 只支持 **Windows / Linux**；macOS 分支未实现，按仓库规则也不维护。
- 没有工具调用审批/权限弹窗；shell、脚本、文件工具都以当前用户权限直接执行，没有沙箱。
- 没有内置浏览器、网页搜索、MCP、插件系统；唯一的 HTTP 拉取是 cron monitor URL。
- 没有语音转写；Telegram 语音/音频/视频只是下载为附件路径。
- Telegram 只支持单个白名单用户的私聊，不支持群聊/多用户。
- 自更新只支持 GitHub Release 裸二进制，不支持压缩包；daemon 只检查不自动安装。
- `local` 投递只是保存输出文档，没有桌面通知/邮件等其他通道。
- CLI 展示工具完成名/状态/耗时和重试进度，但不展示工具调用参数；事件流溢出时只提示 `stream.lagged`。
- 没有会话分支/fork、向量记忆、RAG。
- `pish sessions` 需要 daemon；`pish cron` 的 create/list/edit 等直接读写文件，`run/cancel/status/tick` 需要 daemon。

几个源码层面的小细节：

- `pish cron cancel --reason` 的 reason 只在 CLI 回显，daemon 不落库。
- `CronJob.interpreter` 存在于数据结构，但 CLI 和 agent 工具都没有暴露创建/修改入口，只能直接改 `jobs.json`。
- `session.messages` 负责 `/history --before` 分页；命中回读走独立 IPC `session.read_around`。
- 图片附件路径存绝对路径；`PISH_HOME` 迁移后旧 `attachments_json` 失效，重放时降级为文本提示。
