hermes-agent 目录下的源码仅供参考，禁止做任何修改。

## 平台范围
只支持 Windows 与 Linux。不要编写、维护或验证 macOS / launchd 分支；遇到 macOS 相关实现直接删除。

## 提交与推送门禁（强制）

门禁分两档：日常提交走**快速门禁**，推送前必须跑完与 CI（.github/workflows/ci.yml）一致的**完整门禁**。

### 提交前：快速门禁

目标是几十秒内完成，不编译/链接完整测试二进制（`cargo test` 即使只跑定向测试也会构建测试目标；跨多个模块的大改不要在这里跑全量测试）：

1. Rust 格式与 lint（`clippy --all-targets` 已覆盖类型检查，不再单独跑 `cargo check`）：
   ```bash
   cargo fmt --check
   cargo clippy --all-targets -- -D warnings
   ```
2. 改动模块的定向测试（按模块路径前缀过滤，例如改了 `src/store/usage.rs` 跑 `cargo test store::usage::`，改了 `src/turn_loop/retry.rs` 跑 `cargo test turn_loop::retry::`；改动较小时使用，不确定或跨模块大改直接留到推送前完整门禁）：
   ```bash
   cargo test <changed_module>::
   ```
3. 如果改动了 `webui/`，只跑快速检查，不跑 production build：
   ```bash
   cd webui
   pnpm lint
   pnpm test
   ```
4. 如果改动了协议（`src/webui/protocol.rs`、`webui/protocol.schema.json`、`webui/src/protocol.generated.ts`），提交前可以只跑定向测试，但**推送前必须跑完整门禁里的 schema/TS 漂移检查**。

### 推送前：完整门禁

推送前必须完整运行并通过以下门禁，与 CI（.github/workflows/ci.yml）保持一致：

1. 检查 release 工作流仍嵌入 WebUI：
   ```bash
   grep -q '^  build-webui:' .github/workflows/release.yml
   grep -q 'webui-dist' .github/workflows/release.yml
   ```
2. 协议 schema 与 TypeScript 生成物无漂移：
   ```bash
   cargo test --bin pish export_protocol_schema -- --ignored
   git diff --exit-code webui/protocol.schema.json
   cd webui
   pnpm install --frozen-lockfile
   pnpm gen:protocol
   cd ..
   git diff --exit-code webui/src/protocol.generated.ts
   ```
3. Rust 格式、编译、lint、测试：
   ```bash
   cargo fmt --check
   cargo clippy --all-targets -- -D warnings
   cargo test
   ```
   性能门禁（`src/perf_tests.rs`）在 debug 测试中标记为 ignored，完整门禁的 `cargo test` 不会运行它们；需要时单独运行 `cargo test --release perf_ -- --nocapture`。
4. WebUI lint、测试与构建（包含 TypeScript 检查）：
   ```bash
   cd webui
   pnpm install --frozen-lockfile
   pnpm lint
   pnpm test
   pnpm build
   ```

快速门禁或完整门禁任一命令失败，禁止继续提交或推送；先修复并重新运行对应门禁。完整门禁未通过禁止推送，CI 也会在推送后运行同一套完整检查。
