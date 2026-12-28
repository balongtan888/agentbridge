# AgentBridge API 参考（v0.1.0，协议版本 1）

- Base URL：`http://<host>:8642`
- 除「公开端点」外，所有请求需带 `Authorization: Bearer <device token>`（WebSocket 用 `?token=<device token>`）。
- 请求/响应均为 JSON（`Content-Type: application/json`）。
- 资源均使用字符串 `id`。

## 错误格式

```json
{ "error": { "code": "forbidden", "message": "path `/etc` is outside the configured workspace roots" } }
```

| HTTP 状态 | `code` | 触发场景 |
| --- | --- | --- |
| 400 | `bad_request` | 参数缺失/非法、非法配对码格式、二进制文件预览、未知 WS 方法、非法审批决定等 |
| 401 | `unauthorized` | 缺少/无效/已撤销的设备 Token；配对码错误或过期 |
| 403 | `forbidden` | 路径越出工作空间根目录（文件/CWD/项目） |
| 404 | `not_found` | 会话 / 设备 / 项目 / 供应商不存在，或未知路由 |
| 409 | `conflict` | 状态冲突 |
| 429 | `rate_limited` | 触发限流（敏感端点 / 高频请求），响应带 `Retry-After` 秒数 |
| 502 | `bad_gateway` | Agent 启动/握手失败，或上游模型供应商不可达 |
| 500 | `internal_error` | 未预期的内部错误 |

---

## 1. 公开端点（无需 Token）

### `GET /api/v1/health`

```json
{ "ok": true, "status": "ok", "service": "AgentBridge", "version": "0.1.0", "protocol_version": 1, "uptime_secs": 12 }
```

### `GET /api/v1/server/info`

```json
{
  "name": "AgentBridge", "version": "0.1.0", "protocol_version": 1,
  "paired": false,          // 本次请求是否带了有效 Token
  "has_devices": true,      // 服务器是否已有配对设备
  "server_time": "2026-12-27T15:00:00Z",
  "relay_url": null
}
```

### `POST /api/v1/pair`

用一次性配对码交换设备 Token（**Token 只返回这一次**）。

请求：

```json
{ "code": "ABCD-EFGH", "device_name": "我的手机", "device_kind": "web" }
```

- `code`：不区分大小写，容忍首尾/中间空格；单次使用；过期或错误返回 401。
- `device_name`：必填且非空（400）。
- `device_kind`：可选，默认 `web`。

响应 `200`：

```json
{
  "token": "<43 位 URL-safe Base64 随机设备 Token（32 字节随机数）>",
  "device": { "id": "…", "name": "我的手机", "kind": "web", "created_at": "…", "last_seen_at": null, "revoked": false, "is_current": true },
  "server": { "name": "AgentBridge", "version": "0.1.0", "protocol_version": 1, "paired": true, "has_devices": true, "server_time": "…", "relay_url": null }
}
```

---

## 2. 设备与自身

### `GET /api/v1/me`

```json
{ "device": DeviceView, "server": ServerInfo }
```

### `GET /api/v1/devices`

返回所有设备的 `DeviceView[]`（含已撤销设备，`revoked: true`；`is_current` 标记当前请求所用设备）。

### `DELETE /api/v1/devices/{id}`

撤销指定设备（写 `revoked_at`）。成功：`{ "revoked": true, "id": "…" }`；不存在 404。被撤销设备的 Token 立即失效（后续请求 401）。

### `POST /api/v1/devices/pairing-code`

在已配对的设备上生成新的配对码（受敏感接口限流）。

```json
{
  "code": "WXYZ-1234",
  "expires_at": "2026-12-27T15:10:00Z",
  "url": "http://127.0.0.1:8642/?pair=WXYZ-1234",
  "qr_svg": "<svg …>…</svg>"
}
```

`qr_svg` 为配对链接的 SVG 二维码（可能为 `null`）。

---

## 3. Agent 与项目

### `GET /api/v1/agents`

返回 `AgentProbeView[]`（数组，顶层）：

```json
[
  {
    "kind": "codex", "name": "OpenAI Codex CLI",
    "available": true, "version": "codex-cli 0.139.0",
    "executable": "/usr/local/bin/codex", "note": null,
    "capabilities": { "streaming": true, "resume": true, "interrupt": true, "approvals": true, "model_selection": true }
  },
  {
    "kind": "claude-code", "name": "Anthropic Claude Code", "available": false, "version": null,
    "executable": null, "note": "`claude` CLI not found on PATH", "capabilities": { … }
  },
  { "kind": "acp:opencode", "name": "OpenCode (ACP)", … },
  { "kind": "acp:gemini", "name": "Gemini CLI (ACP)", … },
  { "kind": "acp:qwen", "name": "Qwen Code (ACP)", … },
  { "kind": "custom:fake", "name": "fake", … }
]
```

`available` 为 `true` 当且仅当可执行文件存在且 `--version`/探测有输出。

### `GET /api/v1/projects`

返回 `Project[]`：`{ "id", "name", "path", "created_at" }`。

### `POST /api/v1/projects`

```json
{ "name": "我的项目", "path": "/home/me/projects/demo" }
```

- `name` 非空；`path` 必须存在、是目录、位于工作空间根目录内（否则 400/403）。
- 成功 `201` 返回 `Project`。

### `DELETE /api/v1/projects/{id}`

`{ "deleted": true, "id": "…" }`；不存在 404。

---

## 4. 会话

`SessionStatus`：`starting | idle | running | waiting_approval | stopped | error`。

`SessionView`：

```json
{
  "id": "…", "title": "Codex 端到端", "agent": "codex", "agent_name": "OpenAI Codex CLI",
  "cwd": "/abs/path", "project_id": null, "model": null,
  "status": "idle",
  "external_id": "thr_1",      // Agent 原生会话 ID（Codex thread / Claude session / ACP session），用于恢复
  "last_seq": 11,
  "live": true,                // 当前是否有 Agent 进程挂接
  "error": null,
  "created_at": "…", "updated_at": "…"
}
```

### `GET /api/v1/sessions`

返回 `SessionView[]`（包含已停止的历史会话，`live: false`）。

### `POST /api/v1/sessions`

创建会话并**同步完成 Agent 握手**（Codex `initialize`+`thread/start`，Claude 启动进程，ACP `initialize`+`session/new`，custom 探测）。

请求：

```json
{ "agent": "codex", "cwd": "/abs/path", "model": null, "title": "可选标题", "project_id": null }
```

- `agent`：来自 `/api/v1/agents` 的 `kind`；不存在 → 400 `adapter not found`。
- `cwd` 与 `project_id` 二选一（给 `project_id` 时用项目路径作为 cwd）。`cwd` 必须是存在目录且在允许的工作空间内，否则 400 / 403。
- 成功 `201` 返回 `SessionView`（此时 `live: true`，`status` 可能为 `starting` 或 `idle`；supervisor 会在毫秒级内发出 `StatusChanged(idle)`，`seq=1`）。
- 握手失败：会话记录以 `status: "error"` 保存并返回 502。

> 建会话后 `GET /sessions/{id}` 直到 `status == "idle"` 且 `external_id != null` 即表示 Agent 已完成握手。

### `GET /api/v1/sessions/{id}`

返回 `SessionView`；不存在 404。

### `DELETE /api/v1/sessions/{id}`

停止（若在运行）并删除会话及其事件。`{ "deleted": true, "id": "…" }`。

### `POST /api/v1/sessions/{id}/stop`

停止 Agent 进程（会话保留，历史保留，之后发消息会自动 resume）。返回 `SessionView`（`status: "stopped"`, `live: false`）。

### `POST /api/v1/sessions/{id}/interrupt`

请求 Agent 中断当前回合。`{ "ok": true }`；会话不 live 时 400。

### `POST /api/v1/sessions/{id}/messages`

```json
{ "text": "hello" }
```

- 空文本 400。
- 会话不 live（已停止 / 崩溃恢复）时自动 `ensure_live`（用 `external_id` 恢复 Agent 会话）后再入队。
- 立即返回 `200`：`{ "ok": true, "queued": true }`；输出通过 WS `event` 或 `GET …/events` 获取。

### `POST /api/v1/sessions/{id}/approvals/{request_id}`

```json
{ "decision": "allow" }
```

`decision`：`allow` | `deny` | `cancel`（不区分大小写）。成功 `{ "ok": true }`。决定会写回 Agent、产生 `ApprovalResolved`（带 `by_device`）并写审计。

### `GET /api/v1/sessions/{id}/events?since_seq=0&limit=200`

返回严格 `seq > since_seq` 的事件（按 `seq` 升序，`limit` 1–2000，默认 200）：

```json
{
  "session_id": "…",
  "events": [ { "session_id": "…", "seq": 1, "ts": "…", "event": { "type": "status_changed", "status": "idle" } } ],
  "last_seq": 11
}
```

事件 `type` 与字段见 [ARCHITECTURE.md §4](../ARCHITECTURE.md#4-事件模型sessionevent)。

### `GET /api/v1/sessions/{id}/diff`

```json
{ "branch": "main", "status": [ { "status": " M", "path": "src/lib.rs" } ], "diff": "diff --git …", "truncated": false }
```

基于会话 `cwd` 执行 `git status --porcelain` 与 `git diff`（不是 git 仓库时返回空结果/说明）。

### `GET /api/v1/sessions/{id}/files?path=<相对路径>`

列出会话 `cwd` 下某个目录（默认根目录）：

```json
{ "path": "", "entries": [ { "name": "src", "path": "src", "is_dir": true, "size": 0 }, { "name": "Cargo.toml", "path": "Cargo.toml", "is_dir": false, "size": 1234 } ] }
```

越界路径 → 403。

### `GET /api/v1/sessions/{id}/files/content?path=<相对路径>&max_bytes=<整数>`

```json
{ "path": "Cargo.toml", "size": 1234, "truncated": false, "content": "[package]…" }
```

- `path` 必填（400）；不存在 404；越界 403。
- 含 NUL 字节的二进制文件 → 400。
- 截断阈值 = `min(config.max_file_bytes, max_bytes)`（默认 512 KiB）。

---

## 5. 模型供应商（Model Gateway）

与 Agent CLI 账号无关，仅用于配置模型 API 供应商。

`ProviderKind`：`open_ai | anthropic | gemini | deep_seek | qwen | open_ai_compatible | custom`（`serde snake_case`）。

`ProviderView`：

```json
{
  "id": "…", "name": "OpenAI 代理", "kind": "open_ai", "base_url": "https://api.openai.com/v1",
  "has_api_key": true, "api_key_hint": "sk-…abcd",
  "models": ["gpt-4o-mini"], "enabled": true, "created_at": "…", "updated_at": "…"
}
```

### `GET /api/v1/providers` → `ProviderView[]`

### `POST /api/v1/providers`

```json
{ "name": "OpenAI", "kind": "open_ai", "base_url": "https://api.openai.com/v1", "api_key": "sk-…", "models": [], "enabled": true }
```

成功 `201` 返回 `ProviderView`。`name` 为空或 `base_url` 缺失（对需要地址的 kind）→ 400。

### `PATCH /api/v1/providers/{id}`

同 `POST` 字段（全部可选）。`api_key`：`null`/缺省 = 保留旧 Key；空字符串 = 清除 Key；非空 = 更新。成功返回 `ProviderView`。

### `DELETE /api/v1/providers/{id}`

`{ "deleted": true, "id": "…" }`；不存在 404。

### `POST /api/v1/providers/{id}/test`

请求 `GET {base_url}/models`（Anthropic 使用 `x-api-key` + `anthropic-version: 2023-06-01`，其余 `Authorization: Bearer`）：

```json
{ "ok": true, "message": "Connected — 2 models available", "latency_ms": 143, "models": ["gpt-4o", "gpt-4o-mini"] }
```

- 供应商不存在 → 404；连通失败 → `200` 且 `ok: false`（`message` 说明原因）。
- 成功时会把拉到的模型列表持久化到该供应商。

### `GET /api/v1/providers/{id}/models`

实时拉取并返回 `{ "provider_id": "…", "models": [...] }`；不存在 404；上游失败 502。

---

## 6. 观测

### `GET /api/v1/usage`

```json
{ "total_requests": 1, "input_tokens": 10, "output_tokens": 5, "total_tokens": 15, "cost_usd": 0.0,
  "rows": [ { "agent": "codex", "model": null, "requests": 1, "input_tokens": 10, "output_tokens": 5, "total_tokens": 15, "cost_usd": 0.0 } ] }
```

### `GET /api/v1/audit?limit=100`

返回最近 `limit`（1–1000，默认 100）条审计：`{ "id": 1, "ts": "…", "actor": "<device_id|null>", "action": "device.paired", "detail": "…" }`。

常见 `action`：`device.paired`、`device.revoked`、`pairing.created`、`project.created`、`project.deleted`、`session.created`、`session.deleted`、`message.sent`、`approval.responded`、`provider.created`、`provider.updated`、`provider.deleted`、`provider.tested`。

---

## 7. WebSocket 协议：`GET /ws?token=<device token>`

- 文本帧 JSON。Token 缺失/无效 → 握手阶段 401。
- 最大帧 512 KiB。连接建立后服务端**首先**推送 `hello`。
- 所有帧都有 `type` 字段（`snake_case`）。

### 服务端 → 客户端

```json
{ "type": "hello", "device": DeviceView, "server": ServerInfo }
{ "type": "response", "id": "r1", "ok": true, "result": { … } }            // 失败时 ok=false 且带 "error": "…"
{ "type": "event", "session_id": "…", "seq": 12, "ts": "…", "event": { "type": "agent_message_delta", "text": "Hi" } }
{ "type": "session_updated", "session": SessionView }
{ "type": "pong", "ts": "…" }
{ "type": "error", "message": "invalid message: …" }
```

### 客户端 → 服务端

```json
{ "type": "ping" }
{ "type": "request", "id": "r1", "method": "session.send", "params": { … } }
```

### 方法

| method | params | result |
| --- | --- | --- |
| `ping` | `{}` | `{ "ts": "…" }` |
| `session.subscribe` | `{ "session_id": "…", "since_seq": 0 }`（`since_seq` 可省，默认 0） | `{ "session": SessionView, "events": EventEnvelope[], "last_seq": 11 }` |
| `session.unsubscribe` | `{ "session_id": "…" }` | `{ "ok": true }` |
| `session.send` | `{ "session_id": "…", "text": "hello" }` | `{ "ok": true }` |
| `session.interrupt` | `{ "session_id": "…" }` | `{ "ok": true }` |
| `session.stop` | `{ "session_id": "…" }` | `{ "ok": true, "session": SessionView }` |
| `approval.respond` | `{ "session_id": "…", "request_id": "…", "decision": "allow|deny|cancel" }` | `{ "ok": true }` |

错误示例（响应仍为 `type:"response"`，`ok:false`）：

- 未知方法：`error: "unknown method: does.not.exist"`
- 缺参数：`error: "missing parameter: session_id"`
- 未知会话：`error: "session not found: nope"`
- 非法决定：`error: "invalid approval decision: maybe"`
- 空文本：`error: "message text is empty"`

### 订阅语义（重要）

1. `session.subscribe` 先在 Hub 注册订阅，再读取 `seq > since_seq` 的事件快照并随响应返回。
2. 因此客户端可能在收到快照响应**之前**（或之后）在实时流里看到与快照重复的事件；**客户端必须按 `seq` 去重（`seq <= last_seen` 丢弃）**，并保持 `seq` 严格递增。
3. 每个设备可同时保持多个 WebSocket 连接、订阅多个会话；同一会话的多个设备会收到完全相同的有序事件流。
4. `session_updated` 广播给所有连接（含未订阅该会话的），用于刷新会话列表状态。

### 最小示例（Python，依赖 `websockets`）

```python
import asyncio, json, websockets

async def main(token, session_id):
    async with websockets.connect(f"ws://127.0.0.1:8642/ws?token={token}", max_size=2**20) as ws:
        print("hello:", json.loads(await ws.recv())["type"])
        await ws.send(json.dumps({"type": "request", "id": "r1", "method": "session.subscribe",
                                  "params": {"session_id": session_id}}))
        await ws.send(json.dumps({"type": "request", "id": "r2", "method": "session.send",
                                  "params": {"session_id": session_id, "text": "hello"}}))
        async for raw in ws:
            msg = json.loads(raw)
            if msg["type"] == "event":
                ev = msg["event"]
                print(msg["seq"], ev["type"], ev.get("text", ""))
                if ev["type"] == "turn_completed":
                    break
            elif msg["type"] == "response":
                print("response", msg["id"], msg.get("ok"))

asyncio.run(main("<token>", "<session_id>"))
```

---

## 8. Relay 协议（`agentbridge-relay`）

- `GET /ws?room=<房间名>&role=host|client[&token=<secret>]`
  - 房间名：`[A-Za-z0-9._-]{1,64}`；不合法 → 400。
  - 若 relay 启动时传了 `--token` / `AGENTBRIDGE_RELAY_TOKEN`，缺少或错误的 `token` → 401。
  - 每房间最多 1 个 host、16 个 client；超出 → 连接被接受后立刻收到 `{"type":"relay","event":"rejected","reason":"…"}` 并关闭。
- 控制帧（JSON 文本，由 relay 生成）：`{"type":"relay","event":"host_joined|host_left|client_joined|client_left|waiting_for_host"}`。
- 其余文本/二进制帧被原样转发给对端（host ↔ 所有 client）。Relay 不解析、不存储内容。
- `GET /health` → `{ "ok": true, "service": "agentbridge-relay", "version": "0.1.0", "uptime_secs": 42, "rooms": 1, "hosts": 1, "clients": 2 }`。