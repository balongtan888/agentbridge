# Agent 适配器开发指南

AgentBridge 用两个 trait 把「任意能跑在电脑上的 AI Agent」接到统一事件模型上：`AgentAdapter`（工厂 + 探测）与 `AgentSession`（一次会话）。代码在 `crates/agent-adapter/src/lib.rs`，内置实现在 `adapters/*`。

## 1. 接口

```rust
#[async_trait]
pub trait AgentAdapter: Send + Sync {
    fn kind(&self) -> &str;                 // 稳定标识：codex / claude-code / acp:opencode / custom:foo
    fn name(&self) -> &str;                 // 展示名称
    fn capabilities(&self) -> AgentCapabilities; // streaming / resume / interrupt / approvals / model_selection
    async fn probe(&self) -> AgentProbeView;     // available / version / executable / note / capabilities
    async fn open(&self, req: OpenRequest) -> AdapterResult<Box<dyn AgentSession>>;
}

pub struct OpenRequest {
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub resume: Option<String>,             // Agent 原生会话 ID（上次 external_id）
}

#[async_trait]
pub trait AgentSession: Send {
    fn external_id(&self) -> Option<String>;       // 原生会话/线程 ID，用于 resume
    async fn send(&mut self, text: String) -> AdapterResult<()>;     // 接受 prompt 即返回，输出走 next_event
    async fn interrupt(&mut self) -> AdapterResult<()>;
    async fn respond_approval(&mut self, request_id: &str, decision: ApprovalDecision) -> AdapterResult<()>;
    async fn next_event(&mut self) -> Option<SessionEvent>;          // None = 进程结束
    fn is_alive(&self) -> bool;
    async fn shutdown(&mut self) -> AdapterResult<()>;
}
```

约定：

- `send()` **不得**阻塞等待整个回合结束（Codex 的 `turn/start`、ACP 的 `session/prompt` 都是一次请求，但只等「已接受」级别的响应；如果协议像 Claude/ACP 那样在回合结束时才回响应，请在后台任务里等，`send()` 立即返回）。
- `next_event()` 返回**归一化**的 `SessionEvent`；审批请求必须返回 `ApprovalRequest { request_id, kind, title, detail, tool_call_id }`，并在 `respond_approval` 里用同一个 `request_id` 找回协议原始 id。
- 进程退出（EOF）时 `next_event()` 最终返回 `None`；会话层会发 `Notice("agent process exited")` 并把状态置 `stopped`。
- `probe()` 用 `find_executable(bin, extra_paths)` + `probe_version(bin, &["--version"])` + `probe_view(...)`；`available = executable.is_some() && version.is_some()`。

`SessionEvent` 的完整列表见 [`ARCHITECTURE.md §4`](../ARCHITECTURE.md#4-事件模型sessionevent)。`ToolKind` 映射约定：执行命令 → `command`；改文件 → `file_edit`；读文件 → `file_read`；搜索 → `search`；联网 → `web`；MCP 工具 → `mcp`；其它 → `other`。

## 2. 内置实现

### 2.1 `codex` — OpenAI Codex CLI（`adapters/codex`）

- 进程：`codex app-server --listen stdio://`（工作目录 = 会话 `cwd`）。
- 握手：`initialize { clientInfo:{name:"agentbridge",title,version} }` → `initialized` → 新会话 `thread/start { cwd, approvalPolicy, sandbox, model? }` / 恢复 `thread/resume { threadId, model? }`。`thread.id` 作为 `external_id`。
- 回合：`turn/start { threadId, input:[{type:"text",text}] }`（`turn.id` 记为当前回合 id）；`interrupt` → `turn/interrupt { threadId, turnId }`。
- 通知映射：
  - `item/agentMessage/delta` → `AgentMessageDelta`
  - `item/reasoning/textDelta` / `item/reasoning/summaryTextDelta` → `ReasoningDelta`
  - `item/started`（`commandExecution` / `fileChange` / `mcpToolCall` / `webSearch`）→ `ToolCall`
  - `item/completed`：`agentMessage` → `AgentMessage`；`commandExecution` → `ToolCallUpdate{status, output, exit_code}` + `CommandOutput`；`fileChange` → `FileChange{path, change, diff}`；`todoList` / `plan` → `Plan`
  - `item/commandExecution/outputDelta` → `CommandOutput`
  - `thread/tokenUsage/updated`（优先 `tokenUsage.last`）→ `Usage`
  - `turn/started` → `TurnStarted`；`turn/completed` → `TurnCompleted{status,error}`
  - `error` → `Error`；`warning` → `Notice`
- 服务端请求（带 `id` 的方法）：
  - `item/commandExecution/requestApproval` → `ApprovalRequest{kind: Command, title: command, detail: cwd/reason}`，回 `{ "decision": "accept" | "decline" | "cancel" }`
  - `item/fileChange/requestApproval` → `ApprovalRequest{kind: FileEdit}`
  - 其它未知服务端请求立即回 JSON-RPC `-32601` 错误，避免 Agent 挂起。
- 真实 CLI 验证（0.139.0）：`initialize` 返回 `userAgent`，`thread/start` 返回 UUID 线程 id；握手测试见 `tests/tests/real_cli.rs`。

### 2.2 `claude-code` — Anthropic Claude Code（`adapters/claude`）

- 进程：`claude -p --verbose --output-format stream-json --input-format stream-json [--model M] [--resume ID]`（新会话直接启动；恢复使用 `--resume`）。首条 `system/init` 的 `session_id` 作为 `external_id`（恢复时立即用传入的 `resume`）。
- 发送：向 stdin 写一行 `{ "type":"user", "message": { "role":"user", "content":[{"type":"text","text":prompt}] } }`。
- 接收（流式 JSON 行）：
  - `stream_event` → `event.type == "content_block_delta"`：`delta.type == "text_delta"` → `AgentMessageDelta`；`thinking_delta` → `ReasoningDelta`
  - `assistant`（完整消息）→ 取文本块 `AgentMessage`；`tool_use` 内容块 → `ToolCall`（工具名 → `ToolKind`：`Bash` → Command、`Edit/Write/MultiEdit` → FileEdit、`Read` → FileRead、`Glob/Grep` → Search、`WebFetch/WebSearch` → Web、`mcp__*` → Mcp、其它 Other）
  - `user` 中的 `tool_result` → `ToolCallUpdate`
  - `result` → `Usage{input_tokens: usage.input_tokens, output_tokens: usage.output_tokens, cost_usd: total_cost_usd}` + `TurnCompleted{status: subtype, error?}`
  - `control_request`（`subtype: can_use_tool`，字段 `request_id` / `tool_name` / `input`）→ `ApprovalRequest`；`respond_approval` 写回 `{ "type":"control_response", "response": { "subtype":"success", "request_id":…, "response": { "behavior":"allow"|"deny", "updatedInput": …, "message": … } } }`
  - `interrupt()`：写 `{ "type":"control_request", "request_id":"ab-int-N", "request": { "subtype":"interrupt" } }`；若 Agent 不识别该控制请求则回退为结束 stdin / 终止回合进程。
- 说明：不同 Claude Code 版本对 `control_request` 的支持程度不同；测试用 `tests/fixtures/fake_claude.py` 实现了上述协议以覆盖全部路径。

### 2.3 `acp:*` — Agent Client Protocol（`adapters/acp`）

通用 ACP 客户端，内置三个实例：

| kind | 程序 | 参数 |
| --- | --- | --- |
| `acp:opencode` | `opencode` | `acp` |
| `acp:gemini` | `gemini` | `--experimental-acp` |
| `acp:qwen` | `qwen` | `--experimental-acp` |

- 握手：`initialize { protocolVersion: 1, clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false }, clientInfo }` → `session/new { cwd, mcpServers: [] }`（恢复时先 `initialize` 再 `session/load { sessionId, cwd, mcpServers: [] }`，不支持 `session/load` 时回退 `session/new` 并提示 Notice）。
- 回合：`session/prompt { sessionId, prompt: [{type:"text", text}] }`。响应 `{stopReason}` 到达即视为回合结束（`end_turn` → completed，`cancelled` → interrupted，其它原样）。
- 通知 `session/update`（`params.update.sessionUpdate`）：
  - `agent_message_chunk` → `AgentMessageDelta`；`agent_thought_chunk` → `ReasoningDelta`
  - `tool_call` → `ToolCall{title, kind, status}`；`tool_call_update` → `ToolCallUpdate{status, output}`
  - `plan` → `Plan`
- 服务端请求：`session/request_permission { sessionId, toolCall: {…}, options: [{optionId, name, kind}] }` → `ApprovalRequest`；`respond_approval` 回 `{ outcome: { outcome: "selected", optionId } }`，其中 allow 选 `allow_once`/`allow_always` 风格的选项（找不到则取第一个 `allow*`），deny 选 `reject_once`/`reject_always`，cancel 回 `{ outcome: "cancelled" }`。
- 中断：`session/cancel` 通知（无响应）。
- 顺序保证：ACP 的 prompt 响应可能先于最后一个 `session/update` 到达 reader；`AcpSession::next_event` 在收到 prompt 响应时会先用 `StdioRpc::try_recv()` **排空已入队的通知**再产生 `TurnCompleted`，保证 delta 不丢（见 `crates/agent-adapter/src/jsonrpc.rs` 与 `adapters/acp/src/lib.rs`）。
- 真实 CLI 验证：`opencode 1.4.6`（`opencode acp`）的 `initialize` + `session/new` 已由 `tests/tests/real_cli.rs` 验证通过。

### 2.4 `custom:<name>` — 任意命令行 Agent（`adapters/custom`）

配置（`config.json` 中 `custom_agents` 或 `Core` 注册）：

```json
{ "name": "my-agent", "template": "my-agent --prompt {prompt} --resume {resume_id}" }
```

- `template` 通过系统 shell 执行（Unix `sh -c`，Windows `cmd /C`），**每回合一个进程**，工作目录 = 会话 `cwd`。
- 占位符（替换前做 shell 转义）：`{prompt}`、`{cwd}`、`{resume_id}`；同时导出环境变量 `AGENTBRIDGE_PROMPT`、`AGENTBRIDGE_CWD`、`AGENTBRIDGE_RESUME_ID`。
- stdout 迷你协议（每行）：非 JSON 行作为 `AgentMessageDelta`（自动保证另起一行）；JSON 行支持：

| JSON | 映射 |
| --- | --- |
| `{"type":"session_id","id":"…"}` | 设置 `external_id`（后续回合经 `AGENTBRIDGE_RESUME_ID` 传回） |
| `{"type":"text","text":"…"}` | `AgentMessageDelta` |
| `{"type":"message","text":"…"}` | `AgentMessage` |
| `{"type":"tool_call","id","name","title","kind","detail"}` | `ToolCall`（`kind`: command/file_edit/file_read/search/web/mcp/other） |
| `{"type":"tool_result","id","status","output","exit_code"}` | `ToolCallUpdate` |
| `{"type":"error","message":"…"}` | `Error` |
| `{"type":"done","status":"completed|failed|interrupted","error"?}` | 覆盖回合结束状态 |

- 进程退出即 `TurnCompleted`（未收到 `done` 时：退出码 0 → completed，否则 failed 并附带 stderr 尾部）。
- 不支持审批（`respond_approval` 返回 `Unsupported`）；`interrupt()` 直接杀掉当前回合子进程并产生 `TurnCompleted{status:"interrupted"}`。

## 3. 编写一个新适配器

1. 新建 `adapters/<name>` crate，依赖 `agentbridge-agent-adapter`、`agentbridge-protocol`、`async-trait`、`serde_json`、`tokio`，加入根 `Cargo.toml` 的 `members` 与 `workspace.dependencies`。
2. 实现 `AgentAdapter`：
   - `probe()`：`find_executable("mytool", &[])`、`probe_version("mytool", &["--version"])`、`probe_view(kind, name, caps, exe, version, note)`。
   - `open()`：用 `StdioRpc::spawn(program, args, Some(&cwd), &[])` 启动 JSON-RPC 风格子进程（或自行用 `tokio::process::Command` + 行读取，参考 `adapters/claude`）；完成握手后返回 `Box<dyn AgentSession>`。
3. 实现 `AgentSession` 的状态机：`send` / `interrupt` / `respond_approval` / `next_event` / `is_alive` / `shutdown`。
4. 在 `crates/core/src/lib.rs` 的 `build_registry(config)` 里 `registry.register(Arc::new(MyAdapter::new(...)))`（`AdapterRegistry`，与内置适配器并列，`kind()` 即 `/api/v1/agents` 中显示的 kind）。
5. 在 `tests/fixtures/` 写一个假的 CLI 脚本（参考 `fake_codex.py`），并在 `tests/tests/` 增加端到端用例：建会话 → 普通回合 → 审批 → 打断 → 停止后恢复。
6. 如协议与 JSON-RPC 2.0 类似，优先复用 `StdioRpc`（`crates/agent-adapter/src/jsonrpc.rs`）：它已处理写入排队、响应超时、服务端请求、子进程退出（`closed` 快速失败）、stderr 尾部。

## 4. 调试技巧

- `RUST_LOG=info,agentbridge=debug` 启动服务可看到适配器协议关键日志（stderr 前 400 字节会打到 `agentbridge::agent-stderr`）。
- `agentbridge-server doctor --data-dir …` 会打印每个适配器的探测结果（可用性、版本、提示）。
- 假 Agent 脚本都在 `tests/fixtures/`，可单独运行手动喂 JSON 行调试协议。
- 真实 CLI 冒烟测试：`cargo test -p agentbridge-integration-tests --test real_cli -- --nocapture`（没有安装对应 CLI 时会打印 `[skip]` 并直接通过）。