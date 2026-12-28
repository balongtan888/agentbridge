# AgentBridge 开源智能体桥接

[![CI](https://github.com/balongtan888/agentbridge/actions/workflows/ci.yml/badge.svg)](https://github.com/balongtan888/agentbridge/actions/workflows/ci.yml)
[![License: MITNC-1.0](https://img.shields.io/badge/License-MITNC--1.0-red.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.85%2B-orange.svg)](https://www.rust-lang.org/)

一站式把本机或服务器上的 AI Agent（Codex CLI、Claude Code、OpenCode / Gemini / Qwen 等 ACP Agent、自定义 CLI）安全地接到手机浏览器上：浏览器扫码配对后即可新开会话、实时看输出、审批工具调用、中断任务、浏览文件与 Git Diff。服务端、Web 客户端、Relay、测试**全部使用 Rust 实现**。

> 自托管 · 多 Agent · 多设备 · 设备级认证 · 可离线内网使用

---

## 功能总览（v0.2.0 已实现）

- **Agent Adapter 统一接口**（`crates/agent-adapter`）：探测、打开会话、流式事件、审批、打断、恢复、关闭。
- **内置适配器**（`adapters/`）：
  - `codex` — 通过 `codex app-server` JSON-RPC 协议接入 OpenAI Codex CLI（已在真实 `codex 0.139.0` 上通过握手测试）。
  - `claude-code` — 通过 `claude -p --output-format stream-json` 双向控制协议接入 Anthropic Claude Code。
  - `acp:*` — 通用 Agent Client Protocol 客户端：`acp:opencode`（真实 `opencode 1.4.6` 握手已验证）、`acp:gemini`、`acp:qwen`。
  - `custom:<name>` — 用任意命令行程序作为 Agent（JSONL 迷你协议，见 `docs/ADAPTERS.md`）。
- **会话管理**（`crates/session`）：常驻 supervisor 进程内任务，**手机断开不会杀掉 Agent**；事件逐条持久化（单调 `seq`），断线后用 `since_seq` 精准补齐；会话停止后可凭 Agent 原生会话 ID 自动恢复；服务崩溃重启后自动把残留会话标记为 `stopped` 并保留全部历史，下次发消息自动 resume。
- **设备配对**：一次性配对码（`XXXX-XXXX`，默认 10 分钟有效）+ 终端二维码（ASCII QR）；每个设备有独立 Token，服务端只存哈希；可追加设备、撤销设备（在「设备」页撤销其他设备即可把某台手机踢下线）；被撤销设备的 Token 立即失效。
- **实时通道**：`/ws?token=…` WebSocket，`hello / request / response / event / session_updated / pong`；支持多设备同时订阅同一会话、按 `seq` 去重、快照回放。
- **审批流**：Codex `item/commandExecution/requestApproval`、Claude `can_use_tool`、ACP `session/request_permission` 统一映射为 `ApprovalRequest`，手机端点允许 / 拒绝 / 取消，决定写回 Agent 并记录审计。
- **工作空间与文件**：所有 `cwd` / 文件访问都被限制在配置的工作空间根目录内（路径穿越返回 403）；支持文件列表、文本预览（大小截断，二进制拒绝）、`git status` / `git diff`。
- **模型供应商管理**（与 Agent CLI 账号**严格分离**）：OpenAI 兼容 / Anthropic / OpenRouter / DeepSeek / 自定义，API Key 使用 AES-256-GCM + 主密钥加密落库，只回显 `前4…后4` 脱敏提示；支持连通性测试、拉取模型列表。
- **观测**：Token 用量汇总（`/api/v1/usage`）、安全审计日志（`/api/v1/audit`）、限流（令牌桶）。
- **Web 手机客户端**（`apps/web`，Rust + Leptos 0.8 CSR / WebAssembly）：响应式单页应用，手机浏览器即用，无需安装任何 App。
- **PWA 离线壳**（`manifest.webmanifest` + `sw.js`）：可添加到主屏幕独立窗口打开；Service Worker 预缓存静态壳并按网络优先回退缓存，`/api/*` 与 `/ws` 永不缓存。
- **Relay**（`relay/`）：可独立部署的房间式 WebSocket 中转（每房间 1 host + 最多 16 client，逐帧透传不解析，可选共享 token），面向双方都在 NAT 后时的中继方案。
- **CLI**：`agentbridge-server serve | pair-code | doctor | version`，`agentbridge-relay`。

### 第一阶段验收：已达成

规格书第一阶段验收标准为「用户可以在电脑运行服务，通过手机浏览器连接，启动和控制 Codex、Claude Code 会话」。当前版本已满足：

| 验收项 | 状态 | 证据 |
| --- | --- | --- |
| Rust Workspace 真实可编译 | 通过 | `cargo check --workspace --all-targets` 0 warning |
| 核心服务 / WebSocket / 会话管理 | 通过 | 单元测试 + 集成测试（见下） |
| Codex 接入 | 通过 | 假 App-Server 全流程（流式、使用量、审批、打断、恢复）+ 真实 `codex app-server` 握手测试 |
| Claude Code 接入 | 通过 | 假 `claude` stream-json 全流程（delta、审批、工具调用、打断、恢复） |
| Web 手机界面 | 通过 | Leptos WASM 已构建到 `apps/web/dist/`，服务端静态托管并可完成配对→建会话→发消息→审批全流程 |
| 多设备、崩溃恢复 | 通过 | `ws_protocol` 双设备同序事件流测试；`tests/tests/restart_resume.rs` 用独立线程 + 独立 tokio runtime 模拟进程崩溃后重启验证恢复 |

> 说明：真实模型回合需要 Agent CLI 自身已登录/有额度（Codex 的 ChatGPT 登录或 API Key、Claude Code 的订阅或 API Key），项目不伪造任何模型输出。`AGENTBRIDGE_REAL_TURN=1` 可在装有 `opencode` 的机器上额外跑一次真实模型回合。

---

## 快速开始

### 1. 环境

- Rust ≥ 1.85（`rustup`），`wasm32-unknown-unknown` target（仅构建 Web 端需要）
- `wasm-bindgen-cli` 0.2.130（仅构建 Web 端需要：`cargo install -f wasm-bindgen-cli --version 0.2.130`）
- 至少安装一个 Agent CLI：`codex` / `claude` / `opencode`（可选）

### 2. 构建

```bash
# 服务端 + Relay
cargo build --release -p agentbridge-server -p agentbridge-relay

# Web 手机客户端（Leptos WASM → apps/web/dist）
./scripts/build-web.sh
```

### 3. 启动并配对

```bash
./target/release/agentbridge-server serve \
  --web-dir apps/web/dist \
  --workspace ~/projects
```

首次启动（尚无已配对设备）会自动生成一次性配对码并在终端打印配对链接与二维码：

```
No devices are paired yet. Scan the QR code with your phone or open the link:

  code : ABCD-EFGH
  url  : http://127.0.0.1:8642/?pair=ABCD-EFGH
  ...
```

- 同一局域网：把 `--bind 0.0.0.0:8642` 并把 `--public-url http://<电脑局域网IP>:8642` 传给服务（或用反向代理 / 内网穿透）。
- 手机浏览器打开链接（扫码自动带上 `?pair=CODE`）→ 填设备名 → 配对成功拿到设备 Token（存在浏览器 `localStorage`）。
- 之后：**会话** 标签新建会话（选择 Agent、工作目录、可选模型）→ 进入会话页实时对话、审批、打断；**设备** 标签生成新配对码 / 撤销设备；**模型** 标签配置供应商；**用量** 查看统计。

> 再次生成配对码：在已配对设备的「设备」页，或在服务器执行 `agentbridge-server pair-code`。

### 4. 用 curl 走一遍 API

```bash
BASE=http://127.0.0.1:8642
CODE=ABCD-EFGH            # 终端打印的配对码
TOKEN=$(curl -s $BASE/api/v1/pair -H 'content-type: application/json' \
  -d "{\"code\":\"$CODE\",\"device_name\":\"手机\"}" | jq -r .token)

curl -s $BASE/api/v1/agents -H "authorization: Bearer $TOKEN" | jq
curl -s $BASE/api/v1/sessions -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' \
  -d '{"agent":"codex","cwd":"'"$PWD"'","title":"第一次会话"}' | jq
curl -s $BASE/api/v1/sessions/<id>/messages -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '{"text":"hello"}' | jq
```

完整 REST / WebSocket 协议见 [`docs/API.md`](docs/API.md)。

---

## 仓库结构

```
agentbridge/
├── Cargo.toml                 # Rust Workspace（17 个成员 + exclude apps/web）
├── apps/
│   ├── server/                # agentbridge-server 守护进程与 CLI
│   └── web/                   # Leptos 0.8 CSR (WASM) 手机端 Web 客户端 + 构建产物 dist/
├── crates/
│   ├── protocol/              # REST DTO、WS 消息、统一的 SessionEvent（前后端共用）
│   ├── security/              # 主密钥、AES-256-GCM 加解密、Token 哈希
│   ├── storage/               # SQLite (sqlx)：设备/配对/项目/会话/事件/供应商/用量/审计
│   ├── device/                # 配对码、设备认证、撤销
│   ├── agent-adapter/         # AgentAdapter / AgentSession trait、JSON-RPC over stdio、探测工具
│   ├── session/               # 会话管理器 + 每会话 supervisor + 事件发布
│   ├── model-gateway/         # 模型供应商 CRUD、加密存储、连通性测试、模型列表
│   ├── transport/             # WebSocket Hub（订阅/广播）与令牌桶限流
│   ├── core/                  # 配置、工作空间安全路径、Core 装配
│   └── api/                   # Axum Router：REST + /ws + Web 静态托管 + 事件泵
├── adapters/
│   ├── codex/                 # codex app-server 适配器
│   ├── claude/                # Claude Code stream-json 适配器
│   ├── acp/                   # Agent Client Protocol 通用适配器（opencode / gemini / qwen）
│   └── custom/                # 自定义 CLI 适配器（JSONL 协议）
├── relay/                     # agentbridge-relay 内容不可见 WS 中转
├── tests/                     # 集成测试 harness + 4 个假 Agent 协议模拟器 + 6 个端到端测试目标
├── scripts/build-web.sh       # wasm 构建 + wasm-bindgen + 静态资源拷贝
├── deploy/                    # systemd / Docker / docker-compose / Caddy / Nginx
├── examples/                  # 配置样例、自定义 Agent 示例、curl / Python WS 客户端
├── docs/                      # API、适配器、部署、开发、验收文档
└── .github/workflows/         # CI（fmt/clippy/test/web）+ Release 多平台构建
```

各 crate 的职责、数据流、状态机与安全边界详见 [`ARCHITECTURE.md`](ARCHITECTURE.md)。

---

## 测试

```bash
cargo test --workspace            # 单元测试 + 集成测试（默认用假 Agent，秒级完成，不联网）
cargo test --workspace --no-fail-fast
```

测试目标（全部真实走 HTTP / WebSocket / 子进程协议，不 mock 内部函数）：

| 测试文件 | 覆盖内容 |
| --- | --- |
| `tests/tests/e2e_codex.rs` | Codex 全流程：配对→WS hello→建会话→订阅→普通回合→审批→打断→WS stop→REST 发消息自动恢复同 thread→事件回放→第二设备配对并撤销第一设备→401 |
| `tests/tests/e2e_agents.rs` | Claude Code 全流程、ACP（opencode 协议）全流程、custom CLI 全流程、`/agents` 列出全部适配器与可用性探测 |
| `tests/tests/rest_api.rs` | 公开/私有端点鉴权、配对码容错与单次使用、设备管理、项目 CRUD 与越权、文件浏览/截断/二进制/路径穿越、Git Diff、供应商 CRUD + 模拟上游校验 Anthropic/Bearer 请求头 + 模型拉取、审计 |
| `tests/tests/ws_protocol.rs` | ping/pong、错误响应、双设备同序事件流、deny 审批、快照回放与 `since_seq`、取消订阅、WS 发空文本错误、WS stop 后恢复、SessionUpdated 广播 |
| `tests/tests/restart_resume.rs` | 模拟守护进程崩溃（销毁运行时+杀死子进程）后重启：旧 Token 仍有效、残留会话标记 stopped、历史不变、发消息自动 resume 同一 Agent 会话、序号连续 |
| `tests/tests/real_cli.rs` | 若机器装有真实 `codex` / `opencode`：探测版本 + 真实协议握手（不调用模型，不花钱）；缺失则跳过 |
| 各 crate `--lib` | 协议序列化、加密、存储、设备、JSON-RPC、四个适配器（含 4 个假 Agent 脚本）、会话、模型网关、Hub/限流、工作空间路径安全等 |

---

## 安全模型（摘要）

- 默认只监听 `127.0.0.1`；远程访问请放在反向代理 TLS 之后。
- 设备 Token 仅在配对时返回一次，数据库只保存 SHA-256 哈希；所有私有 API 与 `/ws` 都需 Bearer Token / `?token=`。
- 配对码单次使用、限时过期；对敏感接口有内存级令牌桶限流（可 `--no-rate-limit` 关闭，不建议）。
- 所有文件与 `cwd` 访问强制收敛在工作空间根目录内（canonicalize 后校验，防符号链接/`..` 穿越）。
- 供应商 API Key 使用 AES-256-GCM 加密存储，主密钥独立于数据库放在 `data_dir/master.key`（Unix 权限 600）。
- 详细威胁模型、已实现的防护与已知边界见 [`SECURITY.md`](SECURITY.md)。

---

## 当前限制与后续路线

- 本版本为第一阶段核心可运行版：**Web 手机端（移动端优先响应式单页应用）是唯一内置客户端**；原生 iOS/Android（Tauri 2）与桌面端（Tauri 2）在路线图第二阶段/第四阶段。
- `codex`、`claude-code` 适配器的真实**模型回合**需要对应 CLI 已完成登录或配置了 API Key；未登录时握手/会话创建正常，发送消息会收到 Agent 的错误事件。
- `acp:gemini`、`acp:qwen` 适配器按 ACP 协议实现并可通过配置指向任意 ACP 兼容程序，但本机未安装对应 CLI，真实握手未验证。
- 模型网关目前提供供应商管理与连通性测试；**代理转发（由网关代发模型请求）** 属于第三阶段。
- Relay 可独立运行并做房间级透传；**服务端与 Web 客户端尚未内置自动经 Relay 建连的 host/client 桥接**（`relay_url` 目前仅在 `server/info` 中通告），该集成列在 ROADMAP 第二阶段；应用层端到端加密亦未启用，Relay 必须跑在 TLS / 可信网络之上。

详见 [`ROADMAP.md`](ROADMAP.md) 与 [`CHANGELOG.md`](CHANGELOG.md)。

---

## 开源与致谢

- 许可证：[MIT + NO CLAUDE License（MITNC-1.0）](LICENSE)（源码可用协议，非 OSI 标准开源，非 Non-Commercial；明确排除 Anthropic / Claude 及相关主体）
- 参与贡献：[CONTRIBUTING.md](CONTRIBUTING.md) · [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)
- 第一阶段验收记录：[docs/ACCEPTANCE.md](docs/ACCEPTANCE.md)
- 第三方依赖与许可证核查：[THIRD_PARTY_DEPENDENCIES.md](THIRD_PARTY_DEPENDENCIES.md)
- 安全漏洞报告：见 [SECURITY.md](SECURITY.md)