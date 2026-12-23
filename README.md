# pish

个人 AI agent：Telegram 聊天入口 + 后台 daemon + 运维 CLI，支持 cron、会话、技能、记忆和工具调用。

## 安装

### Windows

```powershell
irm https://raw.githubusercontent.com/audsiui/pish/main/install.ps1 | iex
```

同时安装 pish 和 aic。只装 pish：

```powershell
irm https://github.com/audsiui/pish/releases/latest/download/pish-installer.ps1 | iex
```

安装后新开终端，然后运行：

```powershell
pish setup
```

### Linux

```bash
curl -fsSL https://raw.githubusercontent.com/audsiui/pish/main/install.sh | sh
```

同时安装 pish 和 aic。只装 pish：

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/audsiui/pish/releases/latest/download/pish-installer.sh | sh
```

如果解压提示缺少 `xz`：

```bash
apt-get update && apt-get install -y xz-utils
```

默认安装到 `~/.pish/bin`；设置 `PISH_HOME` 时安装到 `$PISH_HOME/bin`。  
Linux 的自动启动服务是系统级 `/etc/systemd/system/pish.service`，需要 root 运行 `pish setup`。

## 快速开始

```bash
pish setup                 # 写配置并引导启用对话入口（Telegram/WebUI），安装/启动服务
pish                       # 打印命令帮助
pish status                # 查看 daemon / 服务 / 更新
pish doctor                # 检查配置、自动启动和 daemon
pish start / stop          # 后台启动 / 停止
pish logs -f               # 跟随日志
pish update                # 更新 pish（aic 用 aic update）
```

日常对话、会话管理和定时任务都在 Telegram 或 WebUI 里完成；CLI 只做安装、服务、排障和升级。`pish setup` 结束时会按实际生效配置（`PISH_WEBUI_*` / `PISH_TELEGRAM_*` 环境变量优先）打印下一步指引：WebUI 访问地址与登录 token 来源、Telegram `/id` 绑定方式；若 Telegram 和 WebUI 都未启用，或 Telegram 只有 token 而缺少 `allowed_user_id`（尚未完成绑定），会明确警告暂时没有可用的对话入口。

## 配置

配置文件：`~/.pish/config.json`（或 `$PISH_HOME/config.json`）。  
主要配置：`api_base`、`api_key`、`model`、`context_window`、`workspace`、`preset`、`telegram.*`、`webui.*`、`update_repo`、`reasoning_effort`。

- `preset`：新会话使用的人格预设名，默认 `default`；空字符串或读不到文件时不注入人格。
- `~/.pish/presets/<name>.json`：预设文件，顶层是 `role`/`content`/可选 `reasoning` 的消息数组；`reasoning` 只用于 assistant，并同时回放到 `reasoning_content` 与 `reasoning`；首次运行/`setup` 生成 `default.json`。
- 工作区 `AGENTS.md`：项目上下文，`setup` 在文件不存在时生成。
- `~/.pish/skills/pish-guide/SKILL.md`：默认使用指南，`setup` 生成。
- `update_repo` 默认 `audsiui/pish`；`aic` 独立发版和更新。

## WebUI

WebUI 默认关闭。`pish setup` 在未启用 Telegram 时会询问是否启用 WebUI（新配置默认建议开启，已有配置保留当前选择为默认）。也可以手动启用并重启 daemon：

```bash
pish config set webui.enabled true
pish restart
```

默认监听 `127.0.0.1:8787`，也可配置 `webui.host`、`webui.port`。登录 token 来自 `webui.token`、
环境变量 `PISH_WEBUI_TOKEN`，或首次启动时生成的 `$PISH_HOME/webui.token` 文件。

设置页保存后可在重启提示条点击“立即重启”：未修改 WebUI 自身配置时页面会自动等待重连；若修改了
`webui.enabled` / `webui.host` / `webui.port` / `webui.token`，重启后需手动打开新地址并使用新 token 重新登录（页面不会自动重连）。

## 从源码构建

`webui/dist` 不入库；编译 Rust 前可先构建前端（未构建时二进制仍可编译，但 WebUI 页面会提示尚未构建）：

```bash
cd webui && pnpm install --frozen-lockfile && pnpm build && cd ..
cargo build --release
```

### WebUI 开发环境与支持范围

- 构建环境：Node.js `>=24`、pnpm `12.16.1`（与 `webui/package.json` 及 CI 一致）。
- 浏览器支持（见 `webui/package.json` 的 `browserslist`）：Chrome / Edge `>=111`、Firefox `>=121`、Safari `>=16.4`。构建目标为 `es2020`。
- 前端检查命令（在 `webui/` 下）：`pnpm typecheck`、`pnpm lint`、`pnpm test`、`pnpm build`、`pnpm check:bundle`（构建后检查首屏 gzip 体积预算与懒加载块是否被提前预加载）。
- `xlsx` 依赖来自 SheetJS 官方 CDN tarball（`https://cdn.sheetjs.com/xlsx-0.20.3/xlsx-0.20.3.tgz`），锁文件已记录其 sha512 完整性。如果 CI 或内网无法访问该 CDN，可将该 tarball 镜像到内部地址并同步更新 `webui/package.json` 中的 URL（保持版本与锁文件 integrity 一致后重新运行 `pnpm install`）。
