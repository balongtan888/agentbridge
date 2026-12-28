# 开发者指南

面向想读懂代码、跑通测试或给 AgentBridge 提交改动的开发者。

## 1. 环境要求

- Rust ≥ 1.85（stable；根 `Cargo.toml` 的 `rust-version`）。
- 仅构建 Web 客户端时需要：`rustup target add wasm32-unknown-unknown` 与 `wasm-bindgen-cli 0.2.130`（与 `Cargo.lock` 中的 `wasm-bindgen` 版本严格一致，见 `scripts/build-web.sh` 头部注释的安装命令）。
- 运行集成测试需要 `python3`（假 Agent 脚本是 Python），无需任何第三方 Python 包。
- 可选：本机装有真实 `codex` / `opencode` 时，`real_cli` 测试会额外做真实协议握手；没有则自动跳过。

## 2. 目录结构

```
agentbridge/
├── Cargo.toml                  # workspace（17 个成员，exclude apps/web）
├── crates/
│   ├── protocol/               # 共享类型：SessionEvent、WS 帧、REST DTO、错误码
│   ├── security/               # master.key、AES-256-GCM SecretBox、SHA-256、随机 token/配对码
│   ├── storage/                # sqlx + SQLite：表结构、迁移、CRUD
│   ├── device/                 # 配对码签发/兑换、设备 token 鉴权、撤销
│   ├── agent-adapter/          # AgentAdapter/AgentSession trait、JSON-RPC stdio 客户端、注册表、二进制探测
│   ├── session/                # 会话状态机、supervisor、事件日志、恢复(resume)、审批
│   ├── model-gateway/          # 模型供应商 CRUD、加密存储、连通性测试、/models
│   ├── transport/              # WS Hub、订阅/广播、会话事件泵、RateLimiter
│   ├── core/                   # Config + 各子系统装配（Core）、Workspace 沙箱
│   └── api/                    # axum Router：REST + /ws + 静态托管 + 限流中间件
├── adapters/
│   ├── codex/                  # codex app-server 适配器
│   ├── claude/                 # claude -p stream-json 适配器
│   ├── acp/                    # ACP 通用适配器（opencode / gemini / qwen）
│   └── custom/                 # 自定义 CLI 模板适配器
├── apps/
│   ├── server/                 # agentbridge-server 二进制（serve/pair-code/doctor/version）
│   └── web/                    # Leptos 0.8 CSR Web 客户端（wasm32 专用，不进 workspace）
├── relay/                      # agentbridge-relay 二进制（房间式 WS 中转）
├── tests/                      # 集成测试 crate + fixtures/ 假 Agent 脚本
├── scripts/build-web.sh
├── docs/                       # API.md / DEPLOYMENT.md / DEVELOPMENT.md / ADAPTERS.md
└── deploy/                     # systemd / Docker / Caddy / nginx
```

依赖方向：`protocol`、`security`、`storage` 为底座；`agent-adapter` 依赖 `protocol`；`session` 依赖 `agent-adapter`/`storage`/`security`；`transport` 依赖 `session`/`protocol`；`core` 装配全部并依赖各 `adapters/*`；`api` 依赖 `core` + `transport`；`apps/server` 只做 CLI 与启动。

## 3. 构建与本地运行

```bash
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"

# 类型检查（含测试目标）
cargo check --workspace --all-targets

# 构建 Web 客户端 → apps/web/dist（修改 apps/web/src 后必须重新执行）
./scripts/build-web.sh

# 启动服务端（用假 Agent 或真实 CLI 均可）
cargo run -p agentbridge-server -- serve \
  --data-dir /tmp/ab-dev \
  --bind 127.0.0.1:8642 \
  --web-dir apps/web/dist \
  --workspace /tmp/ab-dev/workspace
```

首次启动终端会打印配对码；打开 `http://127.0.0.1:8642/?pair=XXXX-XXXX` 即可在桌面浏览器里调试手机端 UI（窄窗口或 DevTools 手机模式）。

> 开发时建议使用独立的 `--data-dir`（如 `/tmp/ab-dev`），避免污染 `~/.agentbridge`。

## 4. 测试

### 4.1 全量

```bash
cargo test --workspace --no-fail-fast
```

包含：各 crate 单元测试（`--lib`）、`tests` crate 的 6 个集成测试文件、`relay` 的单元测试。全量约几十秒；`real_cli` 检测到本机 CLI 时会多花约 6 秒。

### 4.2 集成测试说明（`tests/`）

`tests/src/lib.rs` 是测试 harness：

- `TestServer::start()`：在临时目录起一个完整服务端（随机端口、SQLite 落盘、假 Agent 脚本、`rate_limit: false`，限流逻辑由 `crates/transport` 的单元测试覆盖），返回 `base`、`http`（reqwest）、`pair()`、`connect_ws()` 等。
- `TestServer::start_with(TestOptions)`：可替换 Agent 二进制、注入 `custom_agents`、指定 `web_dir`/`public_url`、开关限流。
- `Ws`：异步 WebSocket 客户端（`request/call/wait_event/collect_turn` 等），所有事件等待超时 20 秒。

| 文件 | 覆盖点 |
| --- | --- |
| `tests/tests/ws_protocol.rs` | WS hello/ping、会话订阅快照 + `since_seq` 回放、事件 `seq` 单调、两设备收到相同有序事件流、未知方法/未订阅错误 |
| `tests/tests/e2e_codex.rs` | 假 codex 完整回合：建会话 → 发消息 → 文本/工具事件 → 审批 → 批准 → 完成 |
| `tests/tests/e2e_agents.rs` | Claude、ACP（opencode）、Custom 三个适配器的端到端流（文本、工具、审批、打断） |
| `tests/tests/rest_api.rs` | 公开端点与配对、鉴权、多设备与配对码、项目/工作区文件/路径穿越防护/Diff、会话校验错误、模型供应商 CRUD + 连通性测试 + `/models`、审计日志 |
| `tests/tests/restart_resume.rs` | 独立线程 runtime 模拟进程崩溃重启：活跃会话标记 stopped、按 `external_id` 恢复（resume）后继续对话 |
| `tests/tests/real_cli.rs` | 真实 codex / opencode 探测 + 握手（`AGENTBRIDGE_REAL_TURN=1` 时 opencode 额外发一条真实消息等 `TurnCompleted`） |

假 Agent 脚本在 `tests/fixtures/`（`fake_codex.py`、`fake_claude.py`、`fake_acp.py`、`fake_agent.py`），协议细节与「特殊提示词」约定（`approve me` 触发审批、`interrupt me` 触发打断）见各脚本头部注释。各适配器的单元测试里还有内嵌的迷你假脚本（`spawn_fake` 用 `OnceLock` 每进程只写一次文件，避免并行 fork 时出现 `ETXTBSY`）。

只跑某一组：

```bash
cargo test -p agentbridge-integration-tests --test e2e_codex
cargo test -p agentbridge-agent-adapter
cargo test -p agentbridge-relay relay
```

真实 CLI 冒烟：

```bash
cargo test -p agentbridge-integration-tests --test real_cli -- --nocapture
# 仅用指定二进制：
AGENTBRIDGE_REAL_CODEX=/opt/nodejs/22/bin/codex AGENTBRIDGE_REAL_OPENCODE=/usr/local/bin/opencode \
  cargo test -p agentbridge-integration-tests --test real_cli -- --nocapture
```

### 4.3 代码风格与静态检查

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

`rustfmt.toml` 设置 `max_width = 110`。提交前请确保 `cargo check --workspace --all-targets` 无告警（CI 会以 `-D warnings` 运行 clippy/fmt 检查）。

## 5. 常见开发任务

### 5.1 改 REST 接口

1. 在 `crates/protocol/src/lib.rs` 加请求/响应 DTO（`serde` derive）。
2. 在 `crates/api/src/rest.rs` 加 handler，并在 `crates/api/src/lib.rs::build_router` 注册路由（公开路由在 `public` 分支，需要设备鉴权的在私有 `Router` 上）。
3. 错误统一用 `ApiError`（`crates/api/src/error.rs`），映射到 `{"error":{"code","message"}}`。
4. 更新 `docs/API.md` 与 `tests/tests/rest_api.rs`。

### 5.2 改 WS 协议

帧定义在 `crates/protocol/src/lib.rs`（`ClientFrame` / `ServerFrame`），连接处理在 `crates/api/src/ws.rs`，会话事件泵在 `crates/transport/src/lib.rs`。改完同步更新 `docs/API.md §7`、`tests/tests/ws_protocol.rs`，以及 `apps/web/src/ws.rs` + `apps/web/src/store.rs` 里的客户端处理。

### 5.3 改会话状态机

`crates/session/src/lib.rs`（`SessionManager`、`supervisor`）是唯一状态来源；所有状态变化都经 `apply_status` 落库并广播 `session_updated`。事件编码用 `encode_event`，`seq` 在会话内单调递增。改动后重点跑 `e2e_codex`、`e2e_agents`、`restart_resume`。

### 5.4 改 Web 客户端

源码在 `apps/web/src/`：`store.rs` 全局状态（signal）、`api.rs` REST 封装、`ws.rs` WS 连接与重连、`pages/*.rs` 七个页面（pair/sessions/new_session/session_detail/devices/providers/usage）。改完执行 `./scripts/build-web.sh` 重新生成 `apps/web/dist/`（构建产物已提交，服务端直接托管）。浏览器端调试可直接在桌面浏览器看 console；WASM panic 会通过 `console_error_panic_hook` 打印。

### 5.5 加依赖

- 工作区 crate：在根 `Cargo.toml` 的 `[workspace.dependencies]` 加版本，成员 crate 用 `xxx.workspace = true`。
- Web crate（`apps/web/Cargo.toml`）不在 workspace 内：需要注意 `wasm-bindgen` / `web-sys` / `js-sys` / `wasm-bindgen-futures` 的版本必须与 `wasm-bindgen-cli` 0.2.130 兼容。

## 6. 调试

- 日志：`RUST_LOG=agentbridge=debug,agentbridge_api=debug,agentbridge_session=debug`（tracing 输出到 stderr）。
- 适配器 stderr 前 400 字节会打到 `agentbridge::agent-stderr`。
- `agentbridge-server doctor --data-dir …` 快速查看配置、DB、工作区与各 Agent 探测结果。
- 手工调 API：先 `curl -s -X POST $BASE/api/v1/pair -H 'content-type: application/json' -d '{"code":"XXXX-XXXX","device_name":"curl"}'` 拿 token，再带 `-H "authorization: Bearer $TOKEN"`。

## 7. 发布流程

1. 更新版本号（根 `Cargo.toml [workspace.package] version`、`apps/web/Cargo.toml`、`CHANGELOG.md`）。
2. `cargo test --workspace` 全绿；`./scripts/build-web.sh` 重新生成 `apps/web/dist`。
3. 打 tag `vX.Y.Z` 并推送：`.github/workflows/release.yml` 会在 Linux / macOS / Windows 上构建 `agentbridge-server`、`agentbridge-relay` 并上传 Release 资产（二进制 + 对应平台的 `web-dist` 压缩包 + SHA-256 校验值），同时构建 Docker 镜像（如启用）。
4. 具体 workflow 步骤见 `.github/workflows/`。

## 8. 贡献约定

- 提交前跑：`cargo fmt --all`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`。
- 不引入未声明许可证的第三方代码；新增 crate 依赖要更新 `THIRD_PARTY_DEPENDENCIES.md`。
- 行为变更同步更新 `docs/API.md`、`ARCHITECTURE.md` 或 `docs/ADAPTERS.md`。
- 详见 `CONTRIBUTING.md` 与 `CODE_OF_CONDUCT.md`。