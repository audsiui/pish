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
pish setup                 # 写配置并安装/启动服务
pish                       # 打印命令帮助
pish status                # 查看 daemon / 服务 / 更新
pish doctor                # 检查配置、自动启动和 daemon
pish start / stop          # 后台启动 / 停止
pish logs -f               # 跟随日志
pish update                # 更新 pish（aic 用 aic update）
```

日常对话、会话管理和定时任务都在 Telegram 里完成；CLI 只做安装、服务、排障和升级。

## 配置

配置文件：`~/.pish/config.json`（或 `$PISH_HOME/config.json`）。  
主要配置：`api_base`、`api_key`、`model`、`context_window`、`workspace`、`preset`、`telegram.*`、`update_repo`、`reasoning_effort`。

- `preset`：新会话使用的人格预设名，默认 `default`；空字符串或读不到文件时不注入人格。
- `~/.pish/presets/<name>.json`：预设文件，顶层是 `role`/`content`/可选 `reasoning` 的消息数组；`reasoning` 只用于 assistant，并同时回放到 `reasoning_content` 与 `reasoning`；首次运行/`setup` 生成 `default.json`。
- 工作区 `AGENTS.md`：项目上下文，`setup` 在文件不存在时生成。
- `~/.pish/skills/pish-guide/SKILL.md`：默认使用指南，`setup` 生成。
- `update_repo` 默认 `audsiui/pish`；`aic` 独立发版和更新。

## 从源码构建

```bash
cargo build --release
```
