//! Anthropic Claude Code adapter.
//!
//! Drives the official `claude` CLI in headless streaming mode:
//!
//! ```text
//! claude -p --input-format stream-json --output-format stream-json --verbose \
//!        --include-partial-messages --permission-prompt-tool stdio [--model M] [--resume ID]
//! ```
//!
//! * User prompts are written to stdin as `{"type":"user","message":{...}}` lines.
//! * stdout carries `system` / `stream_event` / `assistant` / `user` / `result`
//!   events which are normalized into `SessionEvent`s.
//! * Tool approvals arrive as `{"type":"control_request","request":{"subtype":"can_use_tool"}}`
//!   and are answered with `{"type":"control_response", ...}` (allow / deny).
//! * Interrupt sends a `control_request` with `{"subtype":"interrupt"}`.
//! * `--resume <session_id>` restores a previous conversation (the session id is
//!   taken from the `system/init` event's `session_id`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use agentbridge_agent_adapter::jsonrpc::{Incoming, StdioRpc};
use agentbridge_agent_adapter::{
    find_executable, probe_version, probe_view, AdapterError, AdapterResult, AgentAdapter, AgentSession,
    OpenRequest,
};
use agentbridge_protocol::{
    AgentCapabilities, AgentProbeView, ApprovalDecision, ApprovalKind, SessionEvent, ToolKind, ToolStatus,
};
use async_trait::async_trait;
use serde_json::{json, Value};

pub const ADAPTER_KIND: &str = "claude-code";

#[derive(Debug, Clone)]
pub struct ClaudeAdapter {
    bin: String,
}

impl ClaudeAdapter {
    pub fn new(bin: impl Into<String>) -> Self {
        Self { bin: bin.into() }
    }
    pub fn bin(&self) -> &str {
        &self.bin
    }
}

#[async_trait]
impl AgentAdapter for ClaudeAdapter {
    fn kind(&self) -> &str {
        ADAPTER_KIND
    }

    fn name(&self) -> &str {
        "Anthropic Claude Code"
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            streaming: true,
            resume: true,
            interrupt: true,
            approvals: true,
            model_selection: true,
        }
    }

    async fn probe(&self) -> AgentProbeView {
        let exe = find_executable(&self.bin);
        let version = if exe.is_some() {
            probe_version(&self.bin, &["--version"]).await
        } else {
            None
        };
        let note = if exe.is_none() {
            Some("`claude` CLI not found on PATH".to_string())
        } else if version.is_none() {
            Some("`claude --version` produced no output".to_string())
        } else {
            None
        };
        probe_view(
            ADAPTER_KIND,
            "Anthropic Claude Code",
            self.capabilities(),
            exe,
            version,
            note,
        )
    }

    async fn open(&self, req: OpenRequest) -> AdapterResult<Box<dyn AgentSession>> {
        let mut args: Vec<String> = vec![
            "-p".into(),
            "--input-format".into(),
            "stream-json".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
            "--include-partial-messages".into(),
            "--permission-prompt-tool".into(),
            "stdio".into(),
        ];
        if let Some(model) = &req.model {
            if !model.is_empty() {
                args.push("--model".into());
                args.push(model.clone());
            }
        }
        if let Some(resume) = &req.resume {
            if !resume.is_empty() {
                args.push("--resume".into());
                args.push(resume.clone());
            }
        }
        let rpc = StdioRpc::spawn(&self.bin, &args, Some(&req.cwd), &[])?;

        Ok(Box::new(ClaudeSession {
            rpc,
            external_id: req.resume.clone().filter(|s| !s.is_empty()),
            pending_approvals: HashMap::new(),
            pending_events: VecDeque::new(),
            turn_queue: VecDeque::new(),
            control_counter: 0,
            interrupt_requests: HashSet::new(),
            alive: Arc::new(AtomicBool::new(true)),
            exit_reported: false,
        }))
    }
}

struct PendingApproval {
    tool_input: Value,
}

struct ClaudeSession {
    rpc: StdioRpc,
    external_id: Option<String>,
    pending_approvals: HashMap<String, PendingApproval>,
    pending_events: VecDeque<SessionEvent>,
    /// Turn ids we generated for each user message, in order.
    turn_queue: VecDeque<String>,
    control_counter: u64,
    interrupt_requests: HashSet<String>,
    alive: Arc<AtomicBool>,
    exit_reported: bool,
}

impl ClaudeSession {
    fn translate(&mut self, msg: &Value, out: &mut Vec<SessionEvent>) {
        match msg.get("type").and_then(|v| v.as_str()).unwrap_or("") {
            "system" => {
                if msg.get("subtype").and_then(|v| v.as_str()) == Some("init") {
                    if let Some(sid) = msg.get("session_id").and_then(|v| v.as_str()) {
                        if !sid.is_empty() {
                            self.external_id = Some(sid.to_string());
                        }
                    }
                }
            }
            "stream_event" => {
                let event = msg.get("event").cloned().unwrap_or(Value::Null);
                if event.get("type").and_then(|v| v.as_str()).unwrap_or("") == "content_block_delta" {
                    if let Some(delta) = event.get("delta") {
                        match delta.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                            "text_delta" => {
                                if let Some(text) = delta.get("text").and_then(|v| v.as_str()) {
                                    if !text.is_empty() {
                                        out.push(SessionEvent::AgentMessageDelta {
                                            text: text.to_string(),
                                        });
                                    }
                                }
                            }
                            "thinking_delta" => {
                                if let Some(text) = delta.get("thinking").and_then(|v| v.as_str()) {
                                    if !text.is_empty() {
                                        out.push(SessionEvent::ReasoningDelta {
                                            text: text.to_string(),
                                        });
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            "assistant" => {
                let content = msg
                    .pointer("/message/content")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                for block in content {
                    match block.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                        "text" => {
                            if let Some(text) = block.get("text").and_then(|v| v.as_str()) {
                                if !text.is_empty() {
                                    out.push(SessionEvent::AgentMessage {
                                        text: text.to_string(),
                                    });
                                }
                            }
                        }
                        "thinking" => {
                            if let Some(text) = block.get("thinking").and_then(|v| v.as_str()) {
                                if !text.is_empty() {
                                    out.push(SessionEvent::ReasoningDelta {
                                        text: text.to_string(),
                                    });
                                }
                            }
                        }
                        "tool_use" => {
                            let id = block.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let name = block
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("tool")
                                .to_string();
                            let input = block.get("input").cloned().unwrap_or(Value::Null);
                            out.push(SessionEvent::ToolCall {
                                tool_call_id: id,
                                kind: tool_kind(&name),
                                title: tool_title(&name, &input),
                                detail: Some(truncate(&pretty(&input), 4000)),
                                name,
                                status: ToolStatus::InProgress,
                            });
                        }
                        _ => {}
                    }
                }
            }
            "user" => {
                let content = msg
                    .pointer("/message/content")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                for block in content {
                    if block.get("type").and_then(|v| v.as_str()) == Some("tool_result") {
                        let tool_use_id = block
                            .get("tool_use_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let is_error = block.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false);
                        let output = content_to_text(block.get("content"));
                        out.push(SessionEvent::ToolCallUpdate {
                            tool_call_id: tool_use_id,
                            status: if is_error {
                                ToolStatus::Failed
                            } else {
                                ToolStatus::Completed
                            },
                            output: if output.is_empty() {
                                None
                            } else {
                                Some(truncate(&output, 8000))
                            },
                            exit_code: None,
                        });
                    }
                }
            }
            "result" => {
                let is_error = msg.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false);
                let subtype = msg.get("subtype").and_then(|v| v.as_str()).unwrap_or("success");
                if let Some(sid) = msg.get("session_id").and_then(|v| v.as_str()) {
                    if !sid.is_empty() {
                        self.external_id = Some(sid.to_string());
                    }
                }
                let usage = msg.get("usage");
                if let Some(u) = usage {
                    let input_tokens = u.get("input_tokens").and_then(|v| v.as_u64());
                    let output_tokens = u.get("output_tokens").and_then(|v| v.as_u64());
                    let total_tokens = match (input_tokens, output_tokens) {
                        (Some(i), Some(o)) => Some(i + o),
                        _ => None,
                    };
                    out.push(SessionEvent::Usage {
                        input_tokens,
                        output_tokens,
                        total_tokens,
                        cost_usd: msg.get("total_cost_usd").and_then(|v| v.as_f64()),
                    });
                }
                let status = if is_error {
                    "failed".to_string()
                } else {
                    match subtype {
                        "success" => "completed".to_string(),
                        other => other.to_string(),
                    }
                };
                let error = if is_error {
                    msg.get("result").and_then(|v| v.as_str()).map(String::from)
                } else {
                    None
                };
                let turn_id = self.turn_queue.pop_front();
                out.push(SessionEvent::TurnCompleted {
                    turn_id,
                    status,
                    error,
                });
            }
            "control_request" => {
                let request_id = msg
                    .get("request_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let request = msg.get("request").cloned().unwrap_or(Value::Null);
                match request.get("subtype").and_then(|v| v.as_str()).unwrap_or("") {
                    "can_use_tool" => {
                        let tool_name = request
                            .get("tool_name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("tool")
                            .to_string();
                        let input = request.get("input").cloned().unwrap_or(Value::Null);
                        let tool_use_id = request
                            .get("tool_use_id")
                            .and_then(|v| v.as_str())
                            .map(String::from);
                        let reason = request
                            .get("decision_reason")
                            .and_then(|v| v.as_str())
                            .map(String::from);
                        let mut detail = pretty(&input);
                        if let Some(r) = &reason {
                            detail = format!("{r}\n{detail}");
                        }
                        self.pending_approvals.insert(
                            request_id.clone(),
                            PendingApproval {
                                tool_input: input.clone(),
                            },
                        );
                        out.push(SessionEvent::ApprovalRequest {
                            request_id,
                            tool_call_id: tool_use_id,
                            kind: approval_kind(&tool_name),
                            title: tool_title(&tool_name, &input),
                            detail: Some(truncate(&detail, 4000)),
                        });
                    }
                    other => {
                        // Answer unsupported control requests with an error so the CLI does not hang.
                        let _ = self.rpc.send_value(&json!({
                            "type": "control_response",
                            "response": {
                                "subtype": "error",
                                "request_id": request_id,
                                "error": format!("AgentBridge does not support control request `{other}`"),
                            }
                        }));
                    }
                }
            }
            "control_response" => {
                if let Some(rid) = msg.pointer("/response/request_id").and_then(|v| v.as_str()) {
                    self.interrupt_requests.remove(rid);
                }
            }
            _ => {}
        }
    }
}

#[async_trait]
impl AgentSession for ClaudeSession {
    fn external_id(&self) -> Option<String> {
        self.external_id.clone()
    }

    async fn send(&mut self, text: String) -> AdapterResult<()> {
        self.control_counter += 1;
        let turn_id = format!("claude-turn-{}", self.control_counter);
        self.turn_queue.push_back(turn_id.clone());

        let mut msg = json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{ "type": "text", "text": text }]
            }
        });
        if let Some(sid) = &self.external_id {
            msg["session_id"] = json!(sid);
        }
        self.rpc.send_value(&msg)?;
        self.pending_events.push_back(SessionEvent::TurnStarted {
            turn_id: Some(turn_id),
        });
        Ok(())
    }

    async fn interrupt(&mut self) -> AdapterResult<()> {
        self.control_counter += 1;
        let request_id = format!("ab-interrupt-{}", self.control_counter);
        self.interrupt_requests.insert(request_id.clone());
        self.rpc.send_value(&json!({
            "type": "control_request",
            "request_id": request_id,
            "request": { "subtype": "interrupt" }
        }))?;
        Ok(())
    }

    async fn respond_approval(&mut self, request_id: &str, decision: ApprovalDecision) -> AdapterResult<()> {
        let pending = self
            .pending_approvals
            .remove(request_id)
            .ok_or_else(|| AdapterError::Session(format!("unknown approval request `{request_id}`")))?;
        let response_payload = match decision {
            ApprovalDecision::Allow => json!({
                "behavior": "allow",
                "updatedInput": pending.tool_input,
            }),
            ApprovalDecision::Deny => json!({
                "behavior": "deny",
                "message": "Denied by user from AgentBridge",
            }),
            ApprovalDecision::Cancel => json!({
                "behavior": "deny",
                "message": "Cancelled by user from AgentBridge",
            }),
        };
        self.rpc.send_value(&json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": response_payload,
            }
        }))?;
        Ok(())
    }

    async fn next_event(&mut self) -> Option<SessionEvent> {
        loop {
            if let Some(ev) = self.pending_events.pop_front() {
                return Some(ev);
            }
            match self.rpc.recv().await {
                None => return None,
                Some(Incoming::Exit) => {
                    self.alive.store(false, Ordering::SeqCst);
                    if self.exit_reported {
                        return None;
                    }
                    self.exit_reported = true;
                    let tail = self.rpc.stderr_tail();
                    let message = if tail.is_empty() {
                        "claude process exited".to_string()
                    } else {
                        format!(
                            "claude process exited: {}",
                            tail.lines().last().unwrap_or("").trim()
                        )
                    };
                    return Some(SessionEvent::Error { message });
                }
                Some(Incoming::Raw(v)) => {
                    let mut out = Vec::new();
                    self.translate(&v, &mut out);
                    self.pending_events.extend(out);
                }
                Some(Incoming::Notification { .. }) | Some(Incoming::Request { .. }) => {
                    // Claude Code does not speak JSON-RPC; ignore stray envelopes.
                }
            }
        }
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn shutdown(&mut self) -> AdapterResult<()> {
        self.alive.store(false, Ordering::SeqCst);
        self.rpc.kill().await;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn tool_kind(name: &str) -> ToolKind {
    match name {
        "Bash" | "BashOutput" | "KillShell" | "KillBash" => ToolKind::Command,
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => ToolKind::FileEdit,
        "Read" | "NotebookRead" => ToolKind::FileRead,
        "Glob" | "Grep" | "LS" => ToolKind::Search,
        "WebFetch" | "WebSearch" => ToolKind::Web,
        other if other.starts_with("mcp__") => ToolKind::Mcp,
        _ => ToolKind::Other,
    }
}

fn approval_kind(tool_name: &str) -> ApprovalKind {
    match tool_kind(tool_name) {
        ToolKind::Command => ApprovalKind::Command,
        ToolKind::FileEdit => ApprovalKind::FileEdit,
        _ => ApprovalKind::Permissions,
    }
}

fn tool_title(name: &str, input: &Value) -> String {
    let s = |key: &str| input.get(key).and_then(|v| v.as_str()).map(String::from);
    let title = match name {
        "Bash" => s("command").map(|c| truncate(&c, 200)),
        "Edit" | "Write" | "Read" | "MultiEdit" | "NotebookEdit" => s("file_path"),
        "Glob" | "Grep" => s("pattern").map(|p| format!("{name}: {p}")),
        "WebFetch" => s("url"),
        "WebSearch" => s("query").map(|q| format!("WebSearch: {q}")),
        _ => None,
    };
    title.unwrap_or_else(|| name.to_string())
}

fn content_to_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|it| {
                it.get("text")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .or_else(|| it.as_str().map(String::from))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{cut}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const FAKE_CLAUDE: &str = r#"
import sys, json

state = {"session": "sess_fake_1", "turn": 0}

def send(obj):
    print(json.dumps(obj), flush=True)

def wait_control(subtype):
    for line in sys.stdin:
        line = line.strip()
        if not line: continue
        m = json.loads(line)
        if m.get("type") == "control_request" and m.get("request", {}).get("subtype") == subtype:
            return m
        if m.get("type") == "control_response":
            return m
    return None

for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    if msg.get("type") == "user":
        text = msg["message"]["content"][0]["text"]
        state["turn"] += 1
        send({"type": "system", "subtype": "init", "session_id": state["session"], "model": "claude-fake", "cwd": "/tmp"})
        if "approve me" in text:
            send({"type": "control_request", "request_id": "req_1", "request": {
                "subtype": "can_use_tool", "tool_name": "Bash",
                "input": {"command": "echo hi", "description": "say hi"},
                "tool_use_id": "toolu_1", "decision_reason": "requires approval"}})
            resp = wait_control("can_use_tool")
            behavior = "unknown"
            if resp and resp.get("type") == "control_response":
                behavior = resp["response"]["response"].get("behavior", "unknown")
            send({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "echo hi"}}]}})
            send({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": "hi", "is_error": False}]}})
            send({"type": "result", "subtype": "success", "is_error": False, "result": "done " + behavior,
                  "session_id": state["session"], "total_cost_usd": 0.001,
                  "usage": {"input_tokens": 20, "output_tokens": 5}})
            continue
        if "interrupt me" in text:
            send({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "working..."}}})
            wait_control("interrupt")
            send({"type": "result", "subtype": "success", "is_error": False, "result": "interrupted",
                  "session_id": state["session"], "total_cost_usd": 0.0,
                  "usage": {"input_tokens": 3, "output_tokens": 1}})
            continue
        send({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "Hello"}}})
        send({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": ", world"}}})
        send({"type": "assistant", "message": {"content": [{"type": "text", "text": "Hello, world"}]}})
        send({"type": "result", "subtype": "success", "is_error": False, "result": "Hello, world",
              "session_id": state["session"], "total_cost_usd": 0.002,
              "usage": {"input_tokens": 12, "output_tokens": 4}})
"#;

    fn spawn_fake() -> std::path::PathBuf {
        // Written once per test process: re-writing while another test forks would
        // expose the script's write fd to the child and cause ETXTBSY on exec.
        static FAKE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        FAKE.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("ab-claude-fake-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("fake_claude.py");
            std::fs::write(&path, format!("#!/usr/bin/env python3\n{FAKE_CLAUDE}")).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        })
        .clone()
    }

    async fn wait_for(sess: &mut Box<dyn AgentSession>, want: fn(&SessionEvent) -> bool) -> SessionEvent {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let ev = tokio::time::timeout_at(deadline, sess.next_event())
                .await
                .expect("timed out")
                .expect("session ended");
            if want(&ev) {
                return ev;
            }
        }
    }

    #[tokio::test]
    async fn fake_claude_end_to_end() {
        let fake = spawn_fake();
        let adapter = ClaudeAdapter::new(fake.to_string_lossy().to_string());
        let mut sess = adapter
            .open(OpenRequest {
                cwd: std::env::temp_dir(),
                model: Some("claude-fake".into()),
                resume: None,
            })
            .await
            .unwrap();

        // normal turn
        sess.send("hello".into()).await.unwrap();
        let mut deltas = String::new();
        let mut msg = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let ev = tokio::time::timeout_at(deadline, sess.next_event())
                .await
                .unwrap()
                .unwrap();
            match ev {
                SessionEvent::TurnStarted { .. } => {}
                SessionEvent::AgentMessageDelta { text } => deltas.push_str(&text),
                SessionEvent::AgentMessage { text } => msg = text,
                SessionEvent::Usage {
                    cost_usd,
                    input_tokens,
                    ..
                } => {
                    assert_eq!(input_tokens, Some(12));
                    assert!((cost_usd.unwrap() - 0.002).abs() < 1e-9);
                }
                SessionEvent::TurnCompleted { status, .. } => {
                    assert_eq!(status, "completed");
                    break;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(deltas, "Hello, world");
        assert_eq!(msg, "Hello, world");
        assert_eq!(sess.external_id().as_deref(), Some("sess_fake_1"));

        // approval flow
        sess.send("approve me".into()).await.unwrap();
        let req = wait_for(&mut sess, |e| matches!(e, SessionEvent::ApprovalRequest { .. })).await;
        let req_id = match req {
            SessionEvent::ApprovalRequest { request_id, kind, .. } => {
                assert_eq!(kind, ApprovalKind::Command);
                request_id
            }
            _ => unreachable!(),
        };
        sess.respond_approval(&req_id, ApprovalDecision::Allow)
            .await
            .unwrap();
        let tc = wait_for(&mut sess, |e| matches!(e, SessionEvent::ToolCall { .. })).await;
        match tc {
            SessionEvent::ToolCall { name, kind, .. } => {
                assert_eq!(name, "Bash");
                assert_eq!(kind, ToolKind::Command);
            }
            _ => unreachable!(),
        }
        let upd = wait_for(&mut sess, |e| matches!(e, SessionEvent::ToolCallUpdate { .. })).await;
        match upd {
            SessionEvent::ToolCallUpdate { status, output, .. } => {
                assert_eq!(status, ToolStatus::Completed);
                assert_eq!(output.as_deref(), Some("hi"));
            }
            _ => unreachable!(),
        }
        wait_for(&mut sess, |e| matches!(e, SessionEvent::TurnCompleted { .. })).await;

        // interrupt flow
        sess.send("please interrupt me".into()).await.unwrap();
        wait_for(&mut sess, |e| matches!(e, SessionEvent::AgentMessageDelta { .. })).await;
        sess.interrupt().await.unwrap();
        let done = wait_for(&mut sess, |e| matches!(e, SessionEvent::TurnCompleted { .. })).await;
        match done {
            SessionEvent::TurnCompleted { status, .. } => assert_eq!(status, "completed"),
            _ => unreachable!(),
        }

        assert!(sess.is_alive());
        sess.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn resume_sets_external_id() {
        let fake = spawn_fake();
        let adapter = ClaudeAdapter::new(fake.to_string_lossy().to_string());
        let sess = adapter
            .open(OpenRequest {
                cwd: std::env::temp_dir(),
                model: None,
                resume: Some("sess_old".into()),
            })
            .await
            .unwrap();
        assert_eq!(sess.external_id().as_deref(), Some("sess_old"));
    }

    #[test]
    fn tool_mapping() {
        assert_eq!(tool_kind("Bash"), ToolKind::Command);
        assert_eq!(tool_kind("Edit"), ToolKind::FileEdit);
        assert_eq!(tool_kind("mcp__fs__read"), ToolKind::Mcp);
        assert_eq!(tool_kind("Whatever"), ToolKind::Other);
        assert_eq!(tool_title("Bash", &json!({"command":"ls -la"})), "ls -la");
        assert_eq!(tool_title("Read", &json!({"file_path":"/a/b"})), "/a/b");
    }
}
