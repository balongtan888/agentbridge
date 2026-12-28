# 贡献指南

感谢愿意改进 AgentBridge！无论是 bug 报告、文档修订、新适配器还是核心改进都欢迎。

## 参与方式

- **报 Bug**：使用 Issue 模板，写清版本（`agentbridge-server version`）、操作系统、所用 Agent CLI 与版本、复现步骤、期望行为、实际行为、相关日志（`RUST_LOG=debug` 下的服务端输出，注意打码 Token/API Key）。
- **提功能**：先开 Issue 讨论动机与接口影响，避免大改动做完才发现方向不一致。
- **改代码**：Fork → 分支 → 提交 PR；小而聚焦的 PR 最容易合入。
- **写适配器**：按 [`docs/ADAPTERS.md`](docs/ADAPTERS.md) 实现并附带假 CLI 测试，非常欢迎。
- **改文档**：拼写、示例过时、表述不清直接 PR。
- **安全问题**：不要公开开 Issue，按 [`SECURITY.md`](SECURITY.md) 私下报告。

## 开发流程

```bash
git clone https://github.com/agentbridge/agentbridge.git
cd agentbridge
rustup target add wasm32-unknown-unknown
# 需要构建 Web 时安装 wasm-bindgen-cli 0.2.130（见 scripts/build-web.sh 注释）

cargo check --workspace --all-targets
cargo test --workspace
./scripts/build-web.sh          # 仅改动了 apps/web 时需要
```

环境与调试细节见 [`docs/DEVELOPMENT.md`](docs/DEVELOPMENT.md)。

## 提交前检查

- [ ] `cargo fmt --all -- --check` 通过（或已执行 `cargo fmt --all`）。
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` 无告警。
- [ ] `cargo test --workspace` 全绿（含集成测试；`real_cli` 在无真实 CLI 时会自动跳过）。
- [ ] 改动了 `apps/web` 已重新执行 `./scripts/build-web.sh` 并提交 `apps/web/dist/` 产物。
- [ ] 行为/接口变化已同步更新 `docs/API.md`、`ARCHITECTURE.md` 或 `docs/ADAPTERS.md`。
- [ ] 新增依赖已在 `THIRD_PARTY_DEPENDENCIES.md` 登记，且许可证为宽松许可（MIT / Apache-2.0 / BSD / ISC / Zlib / Unlicense / BSL-1.0 等）。
- [ ] 所有新功能有对应测试；不提交空实现、TODO 占位或模拟数据冒充功能。

## 代码约定

- **语言与版本**：Rust 2021 edition，`rust-version = "1.85"`；Web 客户端单独 wasm32 crate（不进 workspace）。
- **格式**：`rustfmt.toml`（`max_width = 110`）。
- **错误**：库 crate 用 `thiserror` 定义错误枚举；API 层统一转 `ApiError`；禁止 `unwrap()` 用在可预期的运行时失败上（测试与 `expect("window")` 这类不变量除外）。
- **异步**：全项目 `tokio`；避免在持有锁（`std::sync::Mutex`/`RwLock`）时 `.await`；`std::sync::Mutex` 只用于极短临界区。
- **日志**：`tracing`，target 形如 `agentbridge::<crate>`；不得输出 Token、API Key、配对码明文。
- **注释/文档**：公开 API 用 `///` 文档注释；模块级 `//!` 说明职责；中文注释与英文注释均可，同行内保持一致。
- **提交信息**：建议 Conventional Commits（`feat:`、`fix:`、`docs:`、`test:`、`refactor:`、`chore:`），正文说明动机与影响。
- **不复制第三方代码**：只通过公开协议/公开 crate 集成；如确需引用代码片段，必须是许可证兼容且注明出处与许可证。

## 目录归属速查

| 想改的地方 | 文件 |
| --- | --- |
| REST 路由/handler | `crates/api/src/rest.rs`、`crates/api/src/lib.rs` |
| WS 协议/事件泵 | `crates/protocol/src/lib.rs`、`crates/api/src/ws.rs`、`crates/transport/src/lib.rs` |
| 会话状态机/supervisor | `crates/session/src/lib.rs` |
| 适配器 trait 与 JSON-RPC | `crates/agent-adapter/src/{lib,jsonrpc}.rs` |
| 某个 Agent 适配器 | `adapters/<name>/src/lib.rs` + `tests/fixtures/` |
| 数据库表/查询 | `crates/storage/` |
| 加密/Token | `crates/security/src/lib.rs` |
| Web 页面 | `apps/web/src/pages/*.rs`、`apps/web/src/{store,ws,api}.rs` |
| Relay | `relay/src/main.rs` |
| 集成测试 harness | `tests/src/lib.rs`、`tests/tests/*.rs` |

## PR 审查与合并

- 至少 1 位维护者 Approve；CI（fmt / clippy / test / web build）必须全绿。
- 合并方式：Squash merge；PR 标题会作为最终提交标题。
- 较大的功能请先拆成「接口/协议 → 实现 → Web/文档」几个 PR，便于审查。

## 行为准则

参与本项目即表示你同意遵守 [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md)。

## 许可证

向本项目提交的贡献将按 MIT + NO CLAUDE License（MITNC-1.0）发布（见 `LICENSE`）。提交 PR 即表示你同意你的贡献以 MITNC-1.0 许可授权（源码可用协议，明确排除 Anthropic / Claude 及相关主体）。