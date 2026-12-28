# AgentBridge 架构设计

本文档描述 v0.1.0 的实际实现：模块划分、关键数据流、协议、会话状态机、安全边界与扩展点。全部为 Rust。

## 1. 总览

```
┌──────────────────────────── 手机 / 平板 / 电脑浏览器 ────────────────────────────┐
│  apps/web  (Leptos 0.8 CSR · WebAssembly, 静态托管)                                │
│  ── REST (fetch via gloo-net)  ── WebSocket (gloo-net)  ── localStorage 存 Token    │
└───────────────────────────────────┬──────────────────────────────────────────────┘
                                    │ HTTP(S) / WS(S)   （局域网直连 / 反向代理 TLS / Relay）
┌───────────────────────────────────▼──────────────────────────────────────────────┐
│  apps/server  ·  agentbridge-server                                               │
│                                                                                   │
│  crates/api  (Axum 0.8)                                                           │
│   ├─ REST  /api/v1/*  ──►  crates/core  (Core：config / workspace / 各 service)     │
│   ├─ /ws  ──►  crates/transport::Hub  ◄── spawn_event_pump（广播会话事件/视图）     │
│   └─ 静态托管 apps/web/dist（SPA fallback）                                        │
│                                                                                   │
│  crates/session  ── 每会话一个 supervisor 任务                                      │
│   │  命令：Send / Interrupt / Stop / Approval                                      │
│   │  事件：AgentSession::next_event() ──► 持久化(seq) ──► 广播                       │
│   └─ 调用 crates/agent-adapter 的 AgentAdapter / AgentSession trait                 │
│                                                                                   │
│  adapters/codex  adapters/claude  adapters/acp  adapters/custom                    │
│   └─ 通过 stdio 子进程与真实 Agent 通信（JSON-RPC / stream-json / JSONL）            │
│                                                                                   │
│  crates/device  · 配对码 / 设备 Token      crates/security · 主密钥 / AES-256-GCM   │
│  crates/model-gateway · 供应商 / 模型列表   crates/storage · SQLite (sqlx)          │
│  crates/protocol · 前后端共用 DTO 与 SessionEvent                                   │
└───────────────────────────────────────────────────────────────────────────────────┘
                 │ Host 主动外连（可选，双方 NAT 时）
                 ▼
          agentbridge-relay  (relay/)  ── 内容不可见 WS 房间中转（1 host + ≤16 clients）
```

设计原则：

- **单一事实源**：`crates/protocol` 定义 REST DTO、WebSocket 帧与归一化的 `SessionEvent`，服务端、Web（WASM）与测试共用同一份类型。
- **低耦合**：每个 crate 只依赖协议与下层基础设施；适配器实现 `AgentAdapter` trait 即插即用，会话层、API 层不感知具体 Agent 协议。
- **持久优先**：会话与事件全部落 SQLite；WebSocket 只是可断可续的推送通道，任何断线都能通过 `since_seq` 补齐。
- **默认最小暴露**：默认仅监听 `127.0.0.1`；所有能力都要过设备 Token 认证与工作空间边界校验。

## 2. Crate 一览

| Crate | 职责 | 关键类型 / 入口 |
| --- | --- | --- |
| `agentbridge-protocol` | 共用线协议：`PairRequest/PairResponse`、`SessionView`、`SessionEvent`、`EventEnvelope`、`ClientMessage`/`ServerMessage`、`AgentProbeView`、`ProviderView` … | `SessionEvent`, `SessionStatus`, `ApprovalDecision` |
| `agentbridge-security` | 主密钥加载/生成（`master.key`，Unix 600）、AES-256-GCM 加解密、SHA-256 Token 哈希、常量时间比较 | `KeyStore`, `encrypt_secret/decrypt_secret`, `hash_token` |
| `agentbridge-storage` | SQLite（sqlx，WAL）：devices / pairing_codes / projects / sessions / events / providers / usage / audit | `Store::open`, `append_event`, `list_events(since_seq)` |
| `agentbridge-device` | 配对码（`XXXX-XXXX`，单次、TTL）、配对换 Token、认证、触摸、撤销 | `DeviceService::create_pairing_code / pair / authenticate / revoke` |
| `agentbridge-agent-adapter` | `AgentAdapter`、`AgentSession` trait；`StdioRpc`（JSON-RPC over stdio：请求/通知/服务端请求/退出）；`probe_version/find_executable/probe_view` | `OpenRequest`, `AdapterError`, `Incoming` |
| `agentbridge-session` | 会话 CRUD、`ensure_live` 自动恢复、每会话 supervisor、事件持久化与 `broadcast` 通道、`recover_stale` | `SessionManager`, `SupervisorCmd`, `StatusWriter` |
| `agentbridge-model-gateway` | 供应商 CRUD、API Key 加密封装、`GET {base_url}/models` 连通性测试与模型发现 | `ModelGateway::test / fetch_models / route` |
| `agentbridge-transport` | `Hub`：连接注册、按会话订阅、定向/广播；`RateLimiter` 令牌桶 | `Hub::broadcast_session`, `Quota` |
| `agentbridge-core` | 配置加载（`config.json` + 环境变量）、工作空间路径安全、`Core::init` 装配所有服务并调用 `recover_stale` | `Config`, `Workspace`, `Core` |
| `agentbridge-api` | Axum Router（REST + `/ws`）、错误映射、事件泵、Web 静态托管 | `build_router`, `spawn_event_pump`, `AppState` |
| `agentbridge-adapter-codex` | `codex app-server` 适配器 | `CodexAdapter` |
| `agentbridge-adapter-claude` | `claude -p --output-format stream-json --input-format stream-json` 适配器 | `ClaudeAdapter` |
| `agentbridge-adapter-acp` | Agent Client Protocol 通用客户端（`acp:*`） | `AcpAdapter` |
| `agentbridge-adapter-custom` | 命令行 JSONL 迷你协议适配器（`custom:*`） | `CustomAdapter` |
| `agentbridge-server` | 守护进程 + CLI（serve / pair-code / doctor / version） | `main.rs` |
| `agentbridge-relay` | 内容不可见 WS 中转 | `relay/src/main.rs` |
| `agentbridge-web` | Leptos 0.8 CSR 手机端（wasm32，workspace exclude） | `apps/web/src/*` |
| `agentbridge-integration-tests` | 真实 HTTP/WS 集成测试 harness + 假 Agent 脚本 | `tests/src/lib.rs`, `tests/tests/*.rs` |

## 3. 会话生命周期与状态机

`SessionStatus`：`starting → idle ⇄ running ⇄ waiting_approval`，以及 `stopped` / `error`。

```
create_session
  ├─ 校验 cwd 存在且在工作空间内（canonicalize）
  ├─ 写 sessions 行 (status=starting, last_seq=0)
  ├─ adapter.open(OpenRequest{cwd, model, resume: None})     ← 握手（可能耗时数秒）
  │    └─ 失败：status=error，返回 502
  └─ attach_supervisor → 立即返回 201（此时 live=true）

supervisor 主循环（run_supervisor）
  启动： sync_external_id(agent.external_id())；apply_status(idle) → seq=1 StatusChanged(idle)
  │
  ├─ SupervisorCmd::Send{text}
  │    publish UserMessage → apply_status(running) → agent.send(text)
  │      └─ 失败：publish Error → apply_status(idle)
  ├─ SupervisorCmd::Interrupt → agent.interrupt()
  ├─ SupervisorCmd::Approval{request_id, decision, by_device}
  │    → agent.respond_approval(...)
  │    → publish ApprovalResolved → 若 status==waiting_approval 则 apply_status(running)
  ├─ SupervisorCmd::Stop / 通道关闭 → agent.shutdown() → apply_status(stopped) → 退出
  └─ agent.next_event()
       ├─ ApprovalRequest → publish → apply_status(waiting_approval)
       ├─ TurnCompleted   → publish → apply_status(idle)
       ├─ Usage           → 记账（add_usage）+ 广播 session_updated → publish
       ├─ 其它            → publish（每次 publish 之前先 sync_external_id）
       └─ None（子进程退出）→ publish Notice("agent process exited") → apply_status(stopped)

发送消息时若会话不在 live 表（stopped / 崩溃恢复后）：
  ensure_live() → adapter.open(resume = row.external_id)（支持 resume 的适配器）
              → 新 supervisor 启动 → apply_status(idle) → 继续处理 Send
```

要点：

- `StatusWriter::publish` 是唯一的事件出口：`seq = row.last_seq + 1`，先写 `events` 表再发内存广播（`tokio::broadcast`），保证持久化顺序与广播顺序一致。
- 事件在 `publish` 之前 `sync_external_id`，因此 `SessionView.external_id` 在第一条事件出现时就是 Agent 原生会话 ID（可据此恢复）。
- 手机 WebSocket 断开不会发送任何命令给 supervisor，Agent 进程继续运行；重连后 `session.subscribe` 返回完整快照。
- 进程启动时 `Core::init` 调用 `recover_stale()`：把所有仍标记为活跃（starting/running/waiting_approval）的会话改成 `stopped`（不追加事件），历史事件与 `external_id` 完整保留。

## 4. 事件模型（`SessionEvent`）

| 事件 | 含义 |
| --- | --- |
| `UserMessage { text }` | 用户指令已入队 |
| `TurnStarted { turn_id? }` | 一个回合开始 |
| `AgentMessageDelta { text }` | 流式文本增量 |
| `AgentMessage { text }` | 完整助手消息（权威文本） |
| `ReasoningDelta { text }` | 思考/推理增量 |
| `Plan { steps }` | 计划步骤（含可选状态） |
| `ToolCall { tool_call_id, name, kind, title, detail?, status }` | 工具调用开始 |
| `ToolCallUpdate { tool_call_id, status, output?, exit_code? }` | 工具进度/结束 |
| `CommandOutput { tool_call_id?, text }` | 命令增量输出 |
| `ApprovalRequest { request_id, tool_call_id?, kind, title, detail? }` | 请求审批（客户端用 `approval.respond` 回答） |
| `ApprovalResolved { request_id, decision, by_device? }` | 审批已处理 |
| `FileChange { path, change, diff? }` | 文件被修改（`add/modify/delete`） |
| `Usage { input_tokens?, output_tokens?, total_tokens?, cost_usd? }` | 用量 |
| `TurnCompleted { turn_id?, status, error? }` | 回合结束（`completed/interrupted/failed/...`） |
| `StatusChanged { status }` | 会话状态变化 |
| `Notice { message }` | 提示（如「agent process exited」「resumed」） |
| `Error { message }` | 非致命错误 |

`ToolKind`：`command / file_edit / file_read / search / web / mcp / other`；`ToolStatus`：`pending / in_progress / completed / failed`；`ApprovalKind`：`command / file_edit / other`。

## 5. 适配器协议（详见 `docs/ADAPTERS.md`）

| 适配器 | 子进程 | 协议 | 会话 ID 恢复 |
| --- | --- | --- | --- |
| `codex` | `codex app-server --listen stdio://` | JSON-RPC 2.0：`initialize → initialized → thread/start(resume: thread/resume) → turn/start / turn/interrupt`；通知 `item/*`、`turn/*`、`thread/tokenUsage/updated`；服务端请求 `item/commandExecution/requestApproval`、`item/fileChange/requestApproval` | `thread/resume { threadId }` |
| `claude-code` | `claude -p --output-format stream-json --input-format stream-json --verbose`（恢复时 `--resume <id>`） | 流式 JSON 行：`system/init`、`stream_event`（`text_delta`）、`assistant`、`result`（usage/cost）、`control_request`（`can_use_tool` 审批）↔ `control_response`；`interrupt` 控制消息 | `--resume` |
| `acp:*` | `<bin> acp`（gemini/qwen 为 `--experimental-acp`，opencode 为 `acp`） | 标准 ACP JSON-RPC：`initialize → session/new(session/load) → session/prompt`；通知 `session/update`（`agent_message_chunk`、`tool_call`、`tool_call_update` 等）；服务端请求 `session/request_permission`；`session/cancel` | `resume`（`session/load`） |
| `custom:*` | 模板命令，含 `{prompt}` 占位符，环境变量 `AGENTBRIDGE_PROMPT` / `AGENTBRIDGE_RESUME_ID` | JSONL：`session_id`、`text`、`message`、`tool_call`、`tool_result`、`error`、`done`；纯文本行作为流式输出 | 读取 `session_id` 并回传环境变量 |

`StdioRpc`（`crates/agent-adapter/src/jsonrpc.rs`）是 Codex 与 ACP 共用的底层：写入走独立任务（顺序、非阻塞），读取在后台任务按行解析并路由：响应 → `pending` oneshot；有 `method` 且有 `id` → `Incoming::Request`；仅有 `method` → `Incoming::Notification`；其它 JSON → `Incoming::Raw`（Claude 使用）。子进程退出（EOF）时会先置 `closed` 标志再清空 `pending`，新请求立即返回 `Exited`，避免挂死。

## 6. 传输层

### 6.1 WebSocket（`crates/api/src/ws.rs`）

- 连接：`GET /ws?token=<device token>`（或 `Authorization: Bearer`）。连接后第一条消息是 `hello`（`device` + `server`）。
- 请求/响应：客户端发 `{type:"request", id, method, params}`，服务端回 `{type:"response", id, ok, result?, error?}`；支持方法：`ping`、`session.subscribe`、`session.unsubscribe`、`session.send`、`session.interrupt`、`session.stop`、`approval.respond`。
- 推送：`event`（带 `session_id`、`seq`、`ts`、`event`）、`session_updated`（`SessionView`）、`pong`。
- **回放与实时不丢不重**：`session.subscribe` 先注册订阅（Hub），再读取 `events where seq > since_seq` 作为快照随响应返回；之后到达的实时事件与新快照可能重叠，客户端按 `seq` 去重并保持严格递增。
- 事件泵（`spawn_event_pump`）：一个后台任务同时消费 `events` 与 `sessions` 两个 `broadcast` 通道，分别 `Hub::broadcast_session` 与 `Hub::broadcast_all(SessionUpdated)`；慢消费者被 `Lagged` 时只告警，客户端可用 `since_seq` 重同步。

### 6.2 静态托管

`--web-dir apps/web/dist`（或 `AGENTBRIDGE_WEB_DIR`）存在 `index.html` 时，Router 以 `ServeDir` + `index.html` fallback 提供 SPA；`/api/*` 与 `/ws` 优先匹配。

### 6.3 Relay

`agentbridge-relay`：`GET /ws?room=<name>&role=host|client[&token=答案]`。每房间最多 1 个 host、16 个 client；权限/房间名校验在升级前完成（HTTP 400/401）。转发逻辑逐帧透传 `text`/`binary`，只额外发送 `{"type":"relay","event":"host_joined|host_left|client_joined|client_left|waiting_for_host"}` 控制提示。`GET /health` 返回 `{ok, service, version, uptime_secs, rooms, hosts, clients}` 统计。Relay 不看内容、不落盘，必须运行在 TLS 之后。当前服务端/Web 客户端只在 `server/info` 中通告 `relay_url`，尚未内置自动加入房间的 host/client 桥接（见 ROADMAP 第二阶段）。

## 7. 存储模型（SQLite）

`crates/storage` 使用 sqlx + SQLite WAL，表：

| 表 | 关键列 |
| --- | --- |
| `devices` | `id, name, kind(hash), token_hash UNIQUE, created_at, last_seen_at, revoked_at` |
| `pairing_codes` | `code_hash, expires_at, used_at, device_name?` |
| `projects` | `id, name, path, created_at` |
| `sessions` | `id, title, agent(kind), agent_name, cwd, project_id?, model?, status, external_id?, last_seq, error?, created_at, updated_at` |
| `events` | `(session_id, seq) PRIMARY KEY, ts, payload(JSON)` |
| `providers` | `id, name, kind, base_url, api_key_enc?, api_key_hint?, enabled, models(JSON), created_at, updated_at` |
| `usage` | `ts, agent, model?, input_tokens, output_tokens, cost_usd` |
| `audit` | `ts, device_id?, action, detail` |

数据目录（默认 `~/.agentbridge`，可用 `AGENTBRIDGE_DATA_DIR` 或 `--data-dir`）：`agentbridge.db`、`master.key`、`config.json`。

## 8. 安全边界

- **认证**：除 `GET /api/v1/health`、`GET /api/v1/server/info`、`POST /api/v1/pair`、`/ws`（需 token 参数）与静态资源外，所有 `/api/v1/*` 都要求 `Authorization: Bearer <device token>`；Token 只存 SHA-256 哈希。
- **配对**：配对码格式 `XXXX-XXXX`（输入不区分大小写、容忍空格），单次使用、默认 600 秒过期；`POST /api/v1/pair` 与 `approval.respond` 等敏感动作受令牌桶限流。
- **设备撤销**：`DELETE /api/v1/devices/{id}` 写入 `revoked_at`，该设备的 Token 后续请求立即返回 401；任意设备都可被撤销（包括当前设备——多设备下在另一台设备上撤销它即可把某台手机踢下线）。
- **工作空间隔离**：`crates/core/src/workspace.rs` 的 `resolve()` 对候选路径做 `canonicalize` 后判断是否位于任一 `workspace_roots` 之下；会话 `cwd`、文件列表、文件读取、diff 等全部经过它，越界返回 403。文件读取有 `max_file_bytes`（默认 512 KiB）截断，二进制（NUL 字节）返回 400。
- **密钥管理**：供应商 API Key 以 AES-256-GCM 加密落库；主密钥独立文件、权限 600；`ProviderView` 只暴露 `has_api_key` 与 `api_key_hint`（`前4…后4` 脱敏提示）。
- **子进程**：适配器子进程使用 `kill_on_drop(true)`；stdin 以管道写入，stdout/stderr 后台消费，stderr 仅保留尾部 ~4 KiB 作为诊断。
- **审计**：配对、撤销设备、创建/删除会话、发送消息、审批响应、供应商新增/更新/删除/测试等写入 `audit` 表，可通过 `GET /api/v1/audit` 查询。

## 9. Web 客户端（`apps/web`）

- 技术栈：Leptos 0.8 CSR + `gloo-net`（fetch & WebSocket）+ `wasm-bindgen`；`apps/web/Cargo.toml` 独立构建（workspace exclude），`scripts/build-web.sh` 负责 `cargo build --target wasm32-unknown-unknown --release` → `wasm-bindgen --target web` → 复制 `index.html`/`style.css` 到 `dist/`。
- 状态：`store.rs` 中一个 `AppStore`（signals）：`token`（localStorage）、`route`、会话列表/当前会话事件、`agents`、`devices`、`providers`、`usage`、WS 连接状态；`api.rs` 负责 REST 调用与 401 自动回登录；`ws.rs` 负责连接、断线指数退避重连（带 jitter）、按 `seq` 去重合并事件并触发对应 REST 刷新。
- 路由（hash-free 内部状态机）：`Sessions` / `NewSession` / `Session(id)` / `Devices` / `Providers` / `Usage`，底部 Tab 导航，移动优先布局（`style.css` 单文件样式，约 19 KB）。
- 页面能力：
  - **配对页**：服务器信息、`?pair=` 自动填充、设备名、Token 直接粘贴登录。
  - **会话列表**：状态徽标、Agent 名称、更新时间；新建入口。
  - **新建会话**：从 `/agents` 读取可用适配器（不可用时置灰并显示原因）、工作目录、可选模型、标题。
  - **会话详情**：实时时间线（用户消息、助手文本流、思考、计划、工具调用及输出、文件变更 diff、审批卡片允许/拒绝/取消、错误/提示）；输入框（Enter 发送）；中断 / 停止按钮；**文件**标签（目录浏览 + 文本预览）；**Diff**标签（`git status` + `git diff`）。
  - **设备**：设备列表、生成新配对码（含配对链接/二维码文本）、撤销设备。
  - **模型**：供应商增删改、测试连通性、拉取模型列表、Key 只写（留空即保留旧 Key）。
  - **用量**：Token/费用汇总与按 Agent 明细。

## 10. 为什么没有复制的开源代码

按要求先做了开源项目调研（Happy、Yep Anywhere、CC Pocket、Termopus、Sozoro 等），只借鉴公开的**架构思路与协议**（例如「设备配对 + 端到端转发的远程 Agent 客户端」形态、ACP 与 Codex app-server 公开协议），**没有复制任何第三方源代码**，因此不存在许可证兼容问题；许可证核查记录见 `THIRD_PARTY_DEPENDENCIES.md`。

## 11. 已知边界

- Relay 目前是独立的房间式 WS 透传服务，未做应用层端到端加密，服务端/Web 客户端也尚未接入自动经 Relay 建连；生产远程访问优先使用反向代理 TLS（见 `deploy/`）。
- 模型网关仅做供应商管理与连通性/模型探测，尚未提供「客户端 → 网关 → 供应商」的代理转发。
- `acp:gemini`、`acp:qwen` 未经真实安装验证（按 ACP 协议实现，可在装有对应 CLI 的机器上直接使用或调整 `*_bin`/参数）。
- 原生移动 App（Tauri 2）与桌面端尚未开始（路线图阶段 2/4）。