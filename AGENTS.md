hermes-agent 目录下的源码仅供参考，禁止做任何修改。

## 平台范围
只支持 Windows 与 Linux。不要编写、维护或验证 macOS / launchd 分支；遇到 macOS 相关实现直接删除。

## 提交前门禁（强制）
任何提交或推送前，必须完整运行并通过以下门禁，与 CI（.github/workflows/ci.yml）保持一致：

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
   cargo check --all-targets
   cargo clippy --all-targets -- -D warnings
   cargo test
   ```
4. WebUI lint、测试与构建（包含 TypeScript 检查）：
   ```bash
   cd webui
   pnpm install --frozen-lockfile
   pnpm lint
   pnpm test
   pnpm build
   ```

以上任一命令失败，禁止提交或推送；先修复并重新完整运行全部门禁。
