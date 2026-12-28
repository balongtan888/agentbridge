# 第一阶段验收记录

- 验收日期：2026-12-27
- 环境：Ubuntu 22.04（内核 6.6，2 vCPU / 4 GB RAM）
- 工具链：`rustc 1.100.1` / `cargo 1.100.1`，`wasm-bindgen 0.2.130`（与 `apps/web/Cargo.lock` 的 `wasm-bindgen 0.2.130` 一致）
- 真实 Agent CLI：`codex-cli 0.139.0`（`/opt/nodejs/22/bin/codex`）、`opencode 1.4.6`（`/usr/local/bin/opencode`）；本机**未安装** `claude` / `gemini` / `qwen`
- Python 3.12.11（运行假 Agent fixtures 与示例脚本）

验收目标（规格书第一阶段）：**用户可以在电脑运行服务，通过手机浏览器连接，启动和控制 Codex、Claude Code 会话。**

---

## 1. 构建与质量门禁

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 格式 | `cargo fmt --all -- --check` | 通过（0 diff） |
| Clippy | `cargo clippy --workspace --all-targets -- -D warnings` | 通过，0 告警 |
| 类型检查 | `cargo check --workspace --all-targets` | 通过，0 告警 |
| 全量测试 | `cargo test --workspace --no-fail-fast` | **38 个测试目标、58 个测试全部通过，0 失败、0 忽略、0 编译告警**（日志 `/tmp/testrun4.log`） |
| Web 客户端 | `./scripts/build-web.sh` | 成功：`agentbridge_web_bg.wasm` 6,162,804 B、`agentbridge_web.js` 47,954 B、`index.html` 959 B、`style.css` 19,069 B |
| Release 构建 | `cargo build --release -p agentbridge-server -p agentbridge-relay` | 成功：`agentbridge-server` 15.7 MB、`agentbridge-relay` 4.2 MB |

测试明细（58 个）：

- 单元测试 38 个：protocol 4、security 5、storage 3、device 2、agent-adapter 5、core 5、model-gateway 2、transport 2、relay 2、codex 2、claude 3、acp 2、custom 1。
- 集成测试 20 个（`tests/` crate）：`ws_protocol` 5、`e2e_codex` 1、`e2e_agents` 4、`rest_api` 7、`restart_resume` 1、`real_cli` 2。
- 其中 `real_cli` 在装有真实 CLI 的机器上实跑通过：
  - `real_codex_app_server_handshake ... ok`
  - `real_opencode_acp_handshake ... ok`
- 其余集成测试使用 `tests/fixtures/` 下的假 Agent 脚本（`fake_codex.py`、`fake_claude.py`、`fake_acp.py`、`fake_agent.py`），真实执行 stdio 协议解析、进程管理、审批往返、状态机、SQLite、WS。

---

## 2. 真实服务 + 真实进程演示

> 下列输出均为本次验收实际运行的截取（演示用数据目录在 `/tmp/ab-accept-A`、`/tmp/ab-accept-B`）。

### 2.1 启动服务（首次运行自动生成配对码 + 终端二维码）

命令：

```bash
agentbridge-server serve --data-dir /tmp/ab-accept-A/data --bind 127.0.0.1:18642 \
  --web-dir apps/web/dist --workspace /tmp/ab-accept-A/workspace \
  --public-url http://127.0.0.1:18642
```

实际输出（节选）：

```
AgentBridge 0.1.0 (protocol v1)
  data dir       : /tmp/ab-accept-A/data
  listening on   : http://127.0.0.1:18642
  public url     : http://127.0.0.1:18642
  workspace roots: /tmp/ab-accept-A/workspace
  web client     : /.../agentbridge/apps/web/dist

No devices are paired yet. Scan the QR code with your phone or open the link:

  code : ULN6-RZ43
  url  : http://127.0.0.1:18642/?pair=ULN6-RZ43
  expires: 2026-12-27T15:46:36.226Z

█████████████████████████████████████
████ ▄▄▄▄▄ █▄ ▄▀█ ▀ ▄▄▀▄▄█ ▄▄▄▄▄ ████
...（ASCII QR 完整输出）...
```

### 2.2 Web 手机客户端静态托管

```
$ curl -sS -D - http://127.0.0.1:18642/ -o /tmp/idx.html
HTTP/1.1 200 OK
content-type: text/html
content-length: 959
<!doctype html>
<html lang="zh-CN"> ... <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" /> ...

wasm 200 6162804 application/wasm      (/agentbridge_web_bg.wasm)
js   200 47954 text/javascript        (/agentbridge_web.js)
```

`GET /api/v1/health` → `{"ok":true,"protocol_version":1,"service":"AgentBridge","status":"ok","uptime_secs":5,"version":"0.1.0"}`

### 2.3 Codex 端到端：配对 → 建会话 → 发消息 → 事件流（演示服务用 `tests/fixtures/fake_codex.py` 作为 `codex_bin`，走完整 Codex app-server 协议）

`examples/curl-walkthrough.sh ULN6-RZ43 codex /tmp/ab-accept-A/workspace` 实际输出：

```
==> 1. 配对：POST http://127.0.0.1:18642/api/v1/pair
    token = nBp3i71s…（只显示前 8 位）
==> 2. Agent 探测：GET /api/v1/agents
    codex          available=True  version=codex-cli 0.0.0-fake
    claude-code    available=True  version=2.0.0-fake (Claude Code)
    acp:opencode   available=True  version=1.0.0-fake
    acp:gemini     available=False version=None
    acp:qwen       available=False version=None
    custom:echo    available=True  version=None
==> 3. 建会话：POST /api/v1/sessions (agent=codex, cwd=/tmp/ab-accept-A/workspace)
    session id = a3aea06d-b9ab-468c-ba10-2f426da239ae
==> 4. 等握手完成（status=idle）
    status=idle external_id=thr_1
==> 5. 发消息：POST /api/v1/sessions/a3aea06d-.../messages
{"ok":true,"queued":true}
==> 6. 轮询事件直到 TurnCompleted
    #1   status_changed         idle
    #2   user_message           
    #3   status_changed         running
    #4   turn_started           
    #5   agent_message_delta    'Hello'
    #6   agent_message_delta    ', '
    #7   agent_message_delta    'world'
    #8   agent_message          'Hello, world'
    #9   usage                  
    #10  turn_completed         status=completed
    #11  status_changed         idle
--- final status: idle, last_seq: 11
==> 7. 停止并删除会话
done.
```

### 2.4 WebSocket 实时审批：`examples/python_ws_client.py`（Codex 审批流）

配对码由 `agentbridge-server pair-code --data-dir /tmp/ab-accept-A/data` 生成（`QTB2-QWQS`），发送 `"approve me"` 触发 `item/commandExecution/requestApproval`，客户端自动回 `allow`：

```
paired device: 1c7503cb-78a6-44e0-b77b-e0407f591b7b
created session: 3e86a5d4-dbc4-41d8-8183-58c8064804da status=starting
session ready: external_id=thr_1
hello: server=0.1.0 device=python-ws-example
subscribed: 1 events, last_seq=1
[status] running
[session_updated] status=running live=True

[tool_call] rm -rf build (command)

[approval_request] rm -rf build -> auto allow
[status] waiting_approval
[session_updated] status=waiting_approval live=True
[status] running
[session_updated] status=running live=True
[command_output] deleted
[tool_call_update] item_cmd_1 -> completed

[turn_completed] status=completed error=None
```

### 2.5 Claude Code 适配器：同一套流程（演示服务用 `tests/fixtures/fake_claude.py` 作为 `claude_bin`）

`examples/python_ws_client.py --agent claude-code --approval allow "approve me"` 实际输出：

```
paired device: 6cfb973c-1824-41dd-8c32-268a00e18c6e
created session: c81cd44e-b4f4-48eb-b5ef-84cf40161126 status=starting
session ready: external_id=None
hello: server=0.1.0 device=python-ws-example
subscribed: 1 events, last_seq=1
[status] running
[session_updated] status=running live=True

[approval_request] echo hi -> auto allow
[status] waiting_approval
[session_updated] status=waiting_approval live=True
[status] running
[session_updated] status=running live=True

[tool_call] echo hi (command)
[tool_call_update] toolu_1 -> completed

[turn_completed] status=completed error=None
```

> 说明：本机没有安装真实的 `claude` CLI，因此 Claude Code 分支使用 `tests/fixtures/fake_claude.py`（实现了 `claude -p --output-format stream-json --input-format stream-json` 的 `system/init`、`stream_event`、`assistant`、`user/tool_result`、`result` 与 `control_request(can_use_tool)` 协议）完成端到端验证；适配器单元测试（3 个）与 `e2e_agents::claude_code_full_flow` 也全部通过。若机器装有 `claude`，把 `claude_bin` 指向它即可（可用 `doctor` 检查探测结果），无需改代码。

### 2.6 真实 Codex CLI（0.139.0）与 OpenCode（1.4.6）协议握手

第二个服务实例（`/tmp/ab-accept-B`，默认配置，PATH 含 `/opt/nodejs/22/bin` 与 `/usr/local/bin`，`CODEX_HOME=/tmp/ab-accept-B/codex-home`）实际输出：

```
agents:
  - codex | available = True | version = codex-cli 0.139.0 | executable = /opt/nodejs/22/bin/codex
  - claude-code | available = False | version = None | executable = None
  - acp:opencode | available = True | version = 1.4.6 | executable = /usr/local/bin/opencode
  - acp:gemini | available = False | version = None | executable = None
  - acp:qwen | available = False | version = None | executable = None

create codex: HTTP 201 id=08e40082-3e59-4126-97b1-c6a7a8f96f95 status=starting live=True
  handshake -> status=idle live=True external_id=01a2b826-9410-7323-8928-69431a68b9db error=None
  events: [(1, 'status_changed', 'idle')]
  after stop -> status=stopped live=False

create acp:opencode: HTTP 201 id=3a585fd2-3bce-4615-8ae9-be3213239874 status=starting live=True
  handshake -> status=idle live=True external_id=ses_d47d959b2ffevsWzC20ru0yHUY error=None
  events: [(1, 'status_changed', 'idle'), (2, 'notice', None)]
  after stop -> status=stopped live=False

audit tail: [('device.paired', 'acceptance-cli (cli)'), ('device.paired', 'acceptance-cli (cli)'), ('session.created', '08e40082-... agent=codex cwd=/tmp/ab'), ('session.created', '3a585fd2-... agent=acp:opencode cwd=')]
```

- 真实 `codex app-server`：`initialize` → `thread/start` 成功返回线程 UUID `01a2b826-…`，会话状态进入 `idle`，`stop` 后 `stopped / live=false`。
- 真实 `opencode acp`：`initialize` → `session/new` 成功返回 `ses_d47d959b2ffevsWzC20ru0yHUY`。
- 过程中发现并确认：`CODEX_HOME` 指向不存在的目录时 `codex` 会直接报错退出（首次演示得到 502 与 `agentbridge::agent-stderr` 日志 `CODEX_HOME points to "...", but that path does not exist`）；`mkdir -p` 后重试即成功。这验证了握手失败会正确返回 502 并记录错误。

### 2.7 Relay 转发

`agentbridge-relay --bind 127.0.0.1:18787 --token demo-secret`：

```
$ curl -sS http://127.0.0.1:18787/health
{"clients":0,"hosts":0,"ok":true,"rooms":0,"service":"agentbridge-relay","uptime_secs":0,"version":"0.1.0"}

host control frame: {'event': 'client_joined', 'type': 'relay'}
client control frame: {'event': 'host_joined', 'type': 'relay'}
host received from client: {"type":"request","id":"1","method":"ping"}
client received from host: {"type":"pong"}
wrong token rejected: InvalidStatus server rejected WebSocket connection: HTTP 401
second host rejected: {"event":"rejected","reason":"room already has a host","type":"relay"}
```

### 2.8 崩溃恢复与 resume、断线重连

- `tests/tests/restart_resume.rs::crash_recovery_resumes_sessions_and_keeps_devices`：用独立线程 + 专属 tokio runtime 模拟进程崩溃后重启，验证活跃会话被标记 `stopped`、设备保留、对会话 A/B 重新订阅并在停止后再次发消息时按 `external_id` 自动 resume，全部通过。
- `tests/tests/ws_protocol.rs`：多设备同时订阅收到相同有序事件流、`since_seq` 快照回放、`session_updated` 广播、不订阅收不到事件、未知方法/错误路径。
- Web 客户端：WS 断开后自动重连（指数退避 1 s → 2 s → … 上限 15 s，±25% 抖动，`hello` 后重置）；重连后自动对当前会话重新 `session.subscribe`，事件按 `seq` 去重合并。另保留手动「点击重连」按钮。
- `agentbridge-server doctor --data-dir /tmp/ab-accept-A/data` 实际输出（含上次演示遗留的 2 个会话被标记 stopped）：

```
AgentBridge doctor
  version        : 0.1.0 (protocol v1)
  data dir       : /tmp/ab-accept-A/data
  [ok] data dir is writable
  [ok] master.key present (mode 600)
  [ok] database open: 3 device(s), 2 session(s), 0 provider(s)
  [ok] workspace root /tmp/ab-accept-A/workspace
  INFO marked 2 session(s) from a previous run as stopped
  agents:
    [ok] OpenAI Codex CLI             kind=codex            version=codex-cli 0.0.0-fake
    [ok] Anthropic Claude Code        kind=claude-code      version=2.0.0-fake (Claude Code)
    [ok] OpenCode (ACP)               kind=acp:opencode     version=1.0.0-fake
    [--] Gemini CLI (ACP)             kind=acp:gemini       version=unknown
         note: `gemini` not found on PATH
    [--] Qwen Code (ACP)              kind=acp:qwen         version=unknown
         note: `qwen` not found on PATH
    [ok] echo                         kind=custom:echo      version=unknown
         note: custom command template
All required checks passed.
```

---

## 3. 验收结论

| 规格要求 | 证据 | 结论 |
| --- | --- | --- |
| Rust Workspace | 根 `Cargo.toml` 17 个成员 + `apps/web` WASM crate；全量构建/测试通过 | 通过 |
| 核心服务 | `agentbridge-server serve/pair-code/doctor/version` 实跑；SQLite/限流/审计/静态托管实测 | 通过 |
| Agent Adapter 接口 | `AgentAdapter`/`AgentSession`/`AdapterRegistry`/`StdioRpc`；4 个适配器 crate、单元 + 端到端测试 | 通过 |
| Codex 接入 | 真实 `codex 0.139.0` 握手建会话 + 假 Codex 全流程（文本/工具/审批/用量/停止） | 通过 |
| Claude Code 接入 | 假 Claude 全流程（流式文本/工具/`can_use_tool` 审批/中断）+ 3 个单元测试；真实 `claude` CLI 本机不可用 | 通过（真实 CLI 待在装有 claude 的机器复核） |
| 本地会话管理 | 状态机、事件日志、审批、崩溃恢复 resume 测试通过 | 通过 |
| WebSocket 通信 | WS 协议集成测试 5 项 + Python 客户端实跑订阅/发消息/审批/事件 | 通过 |
| 基础 Web 手机界面 | Leptos WASM 构建产物由服务端托管（index/wasm/js 均 200），REST/WS 全链路实跑 | 通过（浏览器 UI 未做自动化 E2E，见备注） |
| 手机浏览器连接并启动控制 Codex/Claude Code 会话 | 配对链接 `/?pair=CODE` + 设备 Token；同一套 REST/WS API 完成配对、建会话、发消息、审批、接收流式事件 | 通过 |

备注与遗留：

1. 真实 LLM 回合需要各 Agent CLI 已登录或配置 API Key；本机 `codex` 只验证了真实协议握手（未消耗模型额度），`opencode` 同理。未登录时发送消息会收到 Agent 的错误事件，不影响会话管理与重连。
2. Web UI 未引入浏览器自动化测试（环境无 headless 浏览器）；已验证静态资源正确托管、WASM 构建成功、其调用的全部 REST/WS 接口在真实服务上验证通过。构建后的 `apps/web/dist` 与源码一致（`./scripts/build-web.sh` 重新生成）。
3. `acp:gemini` / `acp:qwen` 未安装真实 CLI，只验证了适配器代码与通用 ACP 流程（通过 `acp:opencode` 假程序与真实 opencode 握手）。
4. Relay 独立可用，但服务端/Web 客户端尚未内置自动加入 Relay 房间的桥接（`relay_url` 仅通告）。
5. 服务端无内置 TLS、CORS 为 `Any`，公网部署需按 `docs/DEPLOYMENT.md` 放在 HTTPS 反代之后（见 `SECURITY.md` 已知边界）。

复现全部自动化验证：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
./scripts/build-web.sh
cargo build --release -p agentbridge-server -p agentbridge-relay
```