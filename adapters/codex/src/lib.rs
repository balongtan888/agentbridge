//! OpenAI Codex CLI adapter.
//!
//! Drives the official `codex app-server` JSON-RPC protocol (newline-delimited
//! JSON-RPC 2.0 over stdio, protocol v2) shipped with Codex CLI ≥ 0.100.
//! No third-party code is modified: we only spawn `codex` and speak its
//! documented app-server protocol.
//!
//! Handshake: `initialize` → `initialized` → `thread/start` (or `thread/resume`).
//! Turns: `turn/start` → stream of `item/*` notifications → `turn/completed`.
//! Approvals arrive as server-initiated requests
//! (`item/commandExecution/requestApproval`, `item/fileChange/requestApproval`)
//! and are answered with `{"decision": "accept" | "decline" | "cancel"}`.
//! Interrupt: `turn/interrupt`.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agentbridge_agent_adapter::jsonrpc::{Incoming, StdioRpc};
use agentbridge_agent_adapter::{
    find_executable, probe_version, probe_view, AdapterError, AdapterResult, AgentAdapter, AgentSession,
    OpenRequest,
};
use agentbridge_protocol::{
    AgentCapabilities, AgentProbeView, ApprovalDecision, ApprovalKind, PlanStep, SessionEvent, ToolKind,
    ToolStatus,
};
use async_trait::async_trait;
use serde_json::{json, Value};

pub const ADAPTER_KIND: &str = "codex";

#[derive(Debug, Clone)]
pub struct CodexAdapter {
    bin: String,
    /// Codex sandbox policy for new threads (`read-only` | `workspace-write` | `danger-full-access`).
    sandbox: String,
    /// Approval policy (`untrusted` | `on-failure` | `on-request` | `never`).
    approval_policy: String,
}

impl CodexAdapter {
    pub fn new(bin: impl Into<String>) -> Self {
        Self {
            bin: bin.into(),
            sandbox: "workspace-write".to_string(),
            approval_policy: "on-request".to_string(),
        }
    }

    pub fn with_policy(mut self, sandbox: impl Into<String>, approval_policy: impl Into<String>) -> Self {
        self.sandbox = sandbox.into();
        self.approval_policy = approval_policy.into();
        self
    }

    pub fn bin(&self) -> &str {
        &self.bin
    }
}

#[async_trait]
impl AgentAdapter for CodexAdapter {
    fn kind(&self) -> &str {
        ADAPTER_KIND
    }

    fn name(&self) -> &str {
        "OpenAI Codex CLI"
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
            Some("`codex` CLI not found on PATH".to_string())
        } else if version.is_none() {
            Some("`codex --version` produced no output".to_string())
        } else {
            None
        };
        probe_view(
            ADAPTER_KIND,
            "OpenAI Codex CLI",
            self.capabilities(),
            exe,
            version,
            note,
        )
    }

    async fn open(&self, req: OpenRequest) -> AdapterResult<Box<dyn AgentSession>> {
        let cwd = req.cwd.clone();
        let args = vec![
            "app-server".to_string(),
            "--listen".to_string(),
            "stdio://".to_string(),
        ];
        let rpc = StdioRpc::spawn(&self.bin, &args, Some(&cwd), &[])?;

        // 1. initialize
        rpc.request(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "agentbridge",
                    "title": "AgentBridge",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
            Duration::from_secs(30),
        )
        .await?;
        rpc.notify("initialized", json!({}))?;

        // 2. thread/start or thread/resume
        let thread_id = match &req.resume {
            Some(thread_id) if !thread_id.is_empty() => {
                let mut params = json!({ "threadId": thread_id });
                if let Some(model) = &req.model {
                    params["model"] = json!(model);
                }
                let res = rpc
                    .request("thread/resume", params, Duration::from_secs(60))
                    .await
                    .map_err(|e| {
                        AdapterError::Session(format!("could not resume codex thread {thread_id}: {e}"))
                    })?;
                res.pointer("/thread/id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(thread_id.as_str())
                    .to_string()
            }
            _ => {
                let mut params = json!({
                    "cwd": cwd.to_string_lossy(),
                    "approvalPolicy": self.approval_policy,
                    "sandbox": self.sandbox,
                });
                if let Some(model) = &req.model {
                    params["model"] = json!(model);
                }
                let res = rpc
                    .request("thread/start", params, Duration::from_secs(60))
                    .await?;
                res.pointer("/thread/id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| AdapterError::Protocol("thread/start response missing thread.id".into()))?
                    .to_string()
            }
        };

        Ok(Box::new(CodexSession {
            rpc,
            thread_id,
            current_turn_id: None,
            pending_approvals: HashMap::new(),
            pending_events: VecDeque::new(),
            alive: Arc::new(AtomicBool::new(true)),
            exit_reported: false,
        }))
    }
}

struct CodexSession {
    rpc: StdioRpc,
    thread_id: String,
    current_turn_id: Option<String>,
    /// request_id exposed to clients -> JSON-RPC id to answer.
    pending_approvals: HashMap<String, Value>,
    pending_events: VecDeque<SessionEvent>,
    alive: Arc<AtomicBool>,
    exit_reported: bool,
}

impl CodexSession {
    fn map_notification(&mut self, method: &str, params: &Value, out: &mut Vec<SessionEvent>) {
        match method {
            "item/agentMessage/delta" => {
                if let Some(delta) = params.get("delta").and_then(|v| v.as_str()) {
                    if !delta.is_empty() {
                        out.push(SessionEvent::AgentMessageDelta {
                            text: delta.to_string(),
                        });
                    }
                }
            }
            "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
                if let Some(delta) = params.get("delta").and_then(|v| v.as_str()) {
                    if !delta.is_empty() {
                        out.push(SessionEvent::ReasoningDelta {
                            text: delta.to_string(),
                        });
                    }
                }
            }
            "item/commandExecution/outputDelta" => {
                if let Some(delta) = params.get("delta").and_then(|v| v.as_str()) {
                    out.push(SessionEvent::CommandOutput {
                        tool_call_id: params.get("itemId").and_then(|v| v.as_str()).map(String::from),
                        text: delta.to_string(),
                    });
                }
            }
            "item/started" => {
                if let Some(item) = params.get("item") {
                    if let Some(ev) = item_started_event(item) {
                        out.push(ev);
                    }
                }
            }
            "item/completed" => {
                if let Some(item) = params.get("item") {
                    map_item_completed(item, out);
                }
            }
            "turn/started" => {
                let turn_id = params
                    .pointer("/turn/id")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                self.current_turn_id = turn_id.clone();
                out.push(SessionEvent::TurnStarted { turn_id });
            }
            "turn/completed" => {
                let turn = params.get("turn");
                let turn_id = turn
                    .and_then(|t| t.get("id"))
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let status = turn
                    .and_then(|t| t.get("status"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("completed")
                    .to_string();
                let error = turn
                    .and_then(|t| t.get("error"))
                    .and_then(|e| e.get("message"))
                    .and_then(|v| v.as_str())
                    .map(String::from);
                self.current_turn_id = None;
                out.push(SessionEvent::TurnCompleted {
                    turn_id,
                    status,
                    error,
                });
            }
            "turn/plan/updated" => {
                let steps: Vec<PlanStep> = params
                    .get("plan")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .map(|s| PlanStep {
                                step: s.get("step").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                status: s.get("status").and_then(|v| v.as_str()).map(String::from),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                out.push(SessionEvent::Plan { steps });
            }
            "thread/tokenUsage/updated" => {
                let usage = params
                    .get("tokenUsage")
                    .and_then(|u| u.get("last"))
                    .or_else(|| params.get("tokenUsage").and_then(|u| u.get("total")));
                if let Some(u) = usage {
                    let get = |k: &str| u.get(k).and_then(|v| v.as_u64());
                    out.push(SessionEvent::Usage {
                        input_tokens: get("inputTokens"),
                        output_tokens: get("outputTokens"),
                        total_tokens: get("totalTokens"),
                        cost_usd: None,
                    });
                }
            }
            "error" => {
                let message = params
                    .pointer("/error/message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("codex error")
                    .to_string();
                let will_retry = params.get("willRetry").and_then(|v| v.as_bool()).unwrap_or(false);
                let message = if will_retry {
                    format!("{message} (will retry)")
                } else {
                    message
                };
                out.push(SessionEvent::Error { message });
            }
            "warning" => {
                if let Some(msg) = params
                    .get("message")
                    .or_else(|| params.get("summary"))
                    .and_then(|v| v.as_str())
                {
                    out.push(SessionEvent::Notice {
                        message: msg.to_string(),
                    });
                }
            }
            _ => {}
        }
    }

    fn handle_server_request(&mut self, id: Value, method: &str, params: &Value) -> Option<SessionEvent> {
        match method {
            "item/commandExecution/requestApproval" => {
                let request_id = rpc_id_key(&id);
                self.pending_approvals.insert(request_id.clone(), id);
                let command = params
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("(command)");
                let mut detail_parts: Vec<String> = Vec::new();
                if let Some(cwd) = params.get("cwd").and_then(|v| v.as_str()) {
                    detail_parts.push(format!("cwd: {cwd}"));
                }
                if let Some(reason) = params.get("reason").and_then(|v| v.as_str()) {
                    detail_parts.push(reason.to_string());
                }
                Some(SessionEvent::ApprovalRequest {
                    request_id,
                    tool_call_id: params.get("itemId").and_then(|v| v.as_str()).map(String::from),
                    kind: ApprovalKind::Command,
                    title: truncate(command, 240),
                    detail: if detail_parts.is_empty() {
                        None
                    } else {
                        Some(detail_parts.join("\n"))
                    },
                })
            }
            "item/fileChange/requestApproval" => {
                let request_id = rpc_id_key(&id);
                self.pending_approvals.insert(request_id.clone(), id);
                let detail = params.get("reason").and_then(|v| v.as_str()).map(String::from);
                Some(SessionEvent::ApprovalRequest {
                    request_id,
                    tool_call_id: params.get("itemId").and_then(|v| v.as_str()).map(String::from),
                    kind: ApprovalKind::FileEdit,
                    title: "Apply file changes".to_string(),
                    detail,
                })
            }
            other => {
                // Unknown server-initiated request: fail it explicitly instead of hanging the agent.
                let _ =
                    self.rpc
                        .respond_error(&id, -32601, &format!("AgentBridge does not support `{other}`"));
                tracing::debug!(target: "agentbridge::codex", "rejected unsupported server request: {other}");
                None
            }
        }
    }
}

#[async_trait]
impl AgentSession for CodexSession {
    fn external_id(&self) -> Option<String> {
        Some(self.thread_id.clone())
    }

    async fn send(&mut self, text: String) -> AdapterResult<()> {
        let params = json!({
            "threadId": self.thread_id,
            "input": [{ "type": "text", "text": text }],
        });
        let res = self
            .rpc
            .request("turn/start", params, Duration::from_secs(60))
            .await?;
        if let Some(turn_id) = res.pointer("/turn/id").and_then(|v| v.as_str()) {
            self.current_turn_id = Some(turn_id.to_string());
        }
        Ok(())
    }

    async fn interrupt(&mut self) -> AdapterResult<()> {
        let Some(turn_id) = self.current_turn_id.clone() else {
            return Ok(()); // nothing running
        };
        let params = json!({ "threadId": self.thread_id, "turnId": turn_id });
        self.rpc
            .request("turn/interrupt", params, Duration::from_secs(15))
            .await?;
        Ok(())
    }

    async fn respond_approval(&mut self, request_id: &str, decision: ApprovalDecision) -> AdapterResult<()> {
        let rpc_id = self
            .pending_approvals
            .remove(request_id)
            .ok_or_else(|| AdapterError::Session(format!("unknown approval request `{request_id}`")))?;
        let decision_str = match decision {
            ApprovalDecision::Allow => "accept",
            ApprovalDecision::Deny => "decline",
            ApprovalDecision::Cancel => "cancel",
        };
        self.rpc.respond(&rpc_id, json!({ "decision": decision_str }))?;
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
                        "codex app-server exited".to_string()
                    } else {
                        format!("codex app-server exited: {}", last_line(&tail))
                    };
                    return Some(SessionEvent::Error { message });
                }
                Some(Incoming::Notification { method, params }) => {
                    let mut out = Vec::new();
                    self.map_notification(&method, &params, &mut out);
                    self.pending_events.extend(out);
                }
                Some(Incoming::Request { id, method, params }) => {
                    if let Some(ev) = self.handle_server_request(id, &method, &params) {
                        return Some(ev);
                    }
                }
                Some(Incoming::Raw(_)) => {}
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
// Mapping helpers
// ---------------------------------------------------------------------------

fn item_started_event(item: &Value) -> Option<SessionEvent> {
    let ty = item.get("type").and_then(|v| v.as_str())?;
    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    match ty {
        "commandExecution" => {
            let command = item
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let cwd = item.get("cwd").and_then(|v| v.as_str()).map(String::from);
            Some(SessionEvent::ToolCall {
                tool_call_id: id,
                name: "command".into(),
                kind: ToolKind::Command,
                title: truncate(&command, 240),
                detail: cwd,
                status: ToolStatus::InProgress,
            })
        }
        "fileChange" => {
            let paths: Vec<String> = item
                .get("changes")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| c.get("path").and_then(|p| p.as_str()).map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            Some(SessionEvent::ToolCall {
                tool_call_id: id,
                name: "file_change".into(),
                kind: ToolKind::FileEdit,
                title: format!("Apply file changes ({})", paths.len()),
                detail: if paths.is_empty() {
                    None
                } else {
                    Some(paths.join("\n"))
                },
                status: ToolStatus::InProgress,
            })
        }
        "mcpToolCall" => {
            let server = item.get("server").and_then(|v| v.as_str()).unwrap_or("mcp");
            let tool = item.get("tool").and_then(|v| v.as_str()).unwrap_or("call");
            let input = item.get("arguments").map(|a| a.to_string());
            Some(SessionEvent::ToolCall {
                tool_call_id: id,
                name: format!("{server}.{tool}"),
                kind: ToolKind::Mcp,
                title: format!("{server}.{tool}"),
                detail: input,
                status: ToolStatus::InProgress,
            })
        }
        "webSearch" => {
            let query = item
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("web search")
                .to_string();
            Some(SessionEvent::ToolCall {
                tool_call_id: id,
                name: "web_search".into(),
                kind: ToolKind::Web,
                title: truncate(&query, 240),
                detail: None,
                status: ToolStatus::InProgress,
            })
        }
        _ => None,
    }
}

fn map_item_completed(item: &Value, out: &mut Vec<SessionEvent>) {
    let ty = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    match ty {
        "agentMessage" => {
            if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                out.push(SessionEvent::AgentMessage {
                    text: text.to_string(),
                });
            }
        }
        "plan" => {
            if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                out.push(SessionEvent::AgentMessage {
                    text: text.to_string(),
                });
            }
        }
        "reasoning" => {
            let mut parts: Vec<String> = Vec::new();
            for key in ["summary", "content"] {
                if let Some(arr) = item.get(key).and_then(|v| v.as_array()) {
                    for v in arr {
                        if let Some(s) = v.as_str() {
                            if !s.is_empty() {
                                parts.push(s.to_string());
                            }
                        }
                    }
                }
            }
            if !parts.is_empty() {
                out.push(SessionEvent::ReasoningDelta {
                    text: parts.join("\n"),
                });
            }
        }
        "commandExecution" => {
            let status = match item.get("status").and_then(|v| v.as_str()).unwrap_or("completed") {
                "completed" => ToolStatus::Completed,
                "failed" | "declined" => ToolStatus::Failed,
                _ => ToolStatus::Completed,
            };
            out.push(SessionEvent::ToolCallUpdate {
                tool_call_id: id,
                status,
                output: item
                    .get("aggregatedOutput")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                exit_code: item.get("exitCode").and_then(|v| v.as_i64()),
            });
        }
        "fileChange" => {
            let status = match item.get("status").and_then(|v| v.as_str()).unwrap_or("completed") {
                "failed" => ToolStatus::Failed,
                _ => ToolStatus::Completed,
            };
            out.push(SessionEvent::ToolCallUpdate {
                tool_call_id: id,
                status,
                output: None,
                exit_code: None,
            });
            if let Some(changes) = item.get("changes").and_then(|v| v.as_array()) {
                for c in changes {
                    let path = c.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let change = c
                        .get("kind")
                        .and_then(|k| k.get("type"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("update")
                        .to_string();
                    let diff = c.get("diff").and_then(|v| v.as_str()).map(String::from);
                    out.push(SessionEvent::FileChange { path, change, diff });
                }
            }
        }
        "mcpToolCall" => {
            let status = match item.get("status").and_then(|v| v.as_str()).unwrap_or("completed") {
                "failed" => ToolStatus::Failed,
                _ => ToolStatus::Completed,
            };
            let output = item
                .get("result")
                .map(|r| truncate(&r.to_string(), 4000))
                .or_else(|| {
                    item.pointer("/error/message")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                });
            out.push(SessionEvent::ToolCallUpdate {
                tool_call_id: id,
                status,
                output,
                exit_code: None,
            });
        }
        _ => {}
    }
}

fn rpc_id_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{cut}…")
    }
}

fn last_line(s: &str) -> &str {
    s.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny fake `codex app-server` speaking the subset of the v2 protocol we use.
    const FAKE_CODEX: &str = r#"
import sys, json, os

state = {"thread_seq": 0, "approvals": {}}

def send(obj):
    print(json.dumps(obj), flush=True)

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        send({"id": mid, "result": {"userAgent": "fake-codex/0.0.1"}})
        continue
    if method == "initialized":
        continue
    if method == "thread/start":
        state["thread_seq"] += 1
        tid = "thr_" + str(state["thread_seq"])
        send({"id": mid, "result": {"thread": {"id": tid, "cwd": params.get("cwd"), "status": {"type": "idle"}}}})
        continue
    if method == "thread/resume":
        send({"id": mid, "result": {"thread": {"id": params.get("threadId"), "status": {"type": "idle"}}}})
        continue
    if method == "turn/start":
        tid = params.get("threadId")
        text = params["input"][0]["text"]
        turn = "turn_1"
        send({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": turn, "status": "inProgress", "items": []}}})
        # Respond to turn/start right away like the real app-server does; approval
        # requests and item events are streamed afterwards.
        send({"id": mid, "result": {"turn": {"id": turn, "status": "inProgress", "items": []}}})
        if "approve me" in text:
            # emit a command item + approval request, wait for the decision synchronously
            item_id = "item_cmd_1"
            send({"method": "item/started", "params": {"threadId": tid, "turnId": turn, "item": {
                "id": item_id, "type": "commandExecution", "command": "rm -rf build", "cwd": "/tmp", "status": "inProgress"}}})
            send({"id": 9001, "method": "item/commandExecution/requestApproval",
                  "params": {"threadId": tid, "turnId": turn, "itemId": item_id, "command": "rm -rf build", "cwd": "/tmp"}})
            # block until the response arrives on stdin
            for l2 in sys.stdin:
                m2 = json.loads(l2)
                if m2.get("id") == 9001:
                    decision = m2.get("result", {}).get("decision", "decline")
                    break
            send({"method": "item/commandExecution/outputDelta", "params": {"threadId": tid, "turnId": turn, "itemId": item_id, "delta": "deleted\n"}})
            send({"method": "item/completed", "params": {"threadId": tid, "turnId": turn, "item": {
                "id": item_id, "type": "commandExecution", "command": "rm -rf build", "status": "completed" if decision == "accept" else "declined",
                "aggregatedOutput": "deleted\n", "exitCode": 0 if decision == "accept" else 1}}})
            send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn, "status": "completed", "items": []}}})
            continue
        if "interrupt me" in text:
            # wait for turn/interrupt then complete as interrupted
            for l2 in sys.stdin:
                m2 = json.loads(l2)
                if m2.get("method") == "turn/interrupt":
                    send({"id": m2.get("id"), "result": {}})
                    send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn, "status": "interrupted", "items": []}}})
                    break
            continue
        # normal streaming turn
        for chunk in ["Hello", ", ", "world"]:
            send({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": turn, "itemId": "item_msg_1", "delta": chunk}})
        send({"method": "item/completed", "params": {"threadId": tid, "turnId": turn, "item": {
            "id": "item_msg_1", "type": "agentMessage", "text": "Hello, world"}}})
        send({"method": "thread/tokenUsage/updated", "params": {"threadId": tid, "turnId": turn,
              "tokenUsage": {"last": {"inputTokens": 10, "outputTokens": 5, "totalTokens": 15, "cachedInputTokens": 0, "reasoningOutputTokens": 0},
                             "total": {"inputTokens": 10, "outputTokens": 5, "totalTokens": 15, "cachedInputTokens": 0, "reasoningOutputTokens": 0}}}})
        send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn, "status": "completed", "items": []}}})
        continue
"#;

    fn spawn_fake() -> std::path::PathBuf {
        // Written once per test process: re-writing while another test forks would
        // expose the script's write fd to the child and cause ETXTBSY on exec.
        static FAKE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        FAKE.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("ab-codex-fake-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("fake_codex.py");
            std::fs::write(&path, format!("#!/usr/bin/env python3\n{FAKE_CODEX}")).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        })
        .clone()
    }

    async fn next_non_delta(
        sess: &mut Box<dyn AgentSession>,
        want: fn(&SessionEvent) -> bool,
    ) -> SessionEvent {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let ev = tokio::time::timeout_at(deadline, sess.next_event())
                .await
                .expect("timed out waiting for event")
                .expect("session ended");
            if want(&ev) {
                return ev;
            }
        }
    }

    #[tokio::test]
    async fn fake_codex_end_to_end_flow() {
        let fake = spawn_fake();
        let adapter = CodexAdapter::new(fake.to_string_lossy().to_string());
        let cap = adapter.capabilities();
        assert!(cap.approvals && cap.streaming);

        let cwd = std::env::temp_dir();
        let mut sess = adapter
            .open(OpenRequest {
                cwd,
                model: None,
                resume: None,
            })
            .await
            .expect("open fake codex");
        let ext = sess.external_id().unwrap();
        assert!(ext.starts_with("thr_"));

        // 1. normal turn: deltas → message → usage → turn completed
        sess.send("hi".into()).await.unwrap();
        let mut deltas = String::new();
        let mut got_msg = false;
        let mut got_usage = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let ev = tokio::time::timeout_at(deadline, sess.next_event())
                .await
                .unwrap()
                .unwrap();
            match ev {
                SessionEvent::TurnStarted { .. } => {}
                SessionEvent::AgentMessageDelta { text } => deltas.push_str(&text),
                SessionEvent::AgentMessage { text } => {
                    assert_eq!(text, "Hello, world");
                    got_msg = true;
                }
                SessionEvent::Usage { total_tokens, .. } => {
                    assert_eq!(total_tokens, Some(15));
                    got_usage = true;
                }
                SessionEvent::TurnCompleted { status, .. } => {
                    assert_eq!(status, "completed");
                    break;
                }
                other => panic!("unexpected event {other:?}"),
            }
        }
        assert_eq!(deltas, "Hello, world");
        assert!(got_msg && got_usage);

        // 2. approval flow
        sess.send("please approve me".into()).await.unwrap();
        let req = next_non_delta(&mut sess, |e| matches!(e, SessionEvent::ApprovalRequest { .. })).await;
        let (req_id, kind) = match req {
            SessionEvent::ApprovalRequest { request_id, kind, .. } => (request_id, kind),
            _ => unreachable!(),
        };
        assert_eq!(kind, ApprovalKind::Command);
        sess.respond_approval(&req_id, ApprovalDecision::Allow)
            .await
            .unwrap();
        let mut saw_update = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let ev = tokio::time::timeout_at(deadline, sess.next_event())
                .await
                .unwrap()
                .unwrap();
            match ev {
                SessionEvent::ToolCallUpdate { status, .. } => {
                    assert_eq!(status, ToolStatus::Completed);
                    saw_update = true;
                }
                SessionEvent::TurnCompleted { .. } => break,
                _ => {}
            }
        }
        assert!(saw_update);

        // 3. interrupt flow
        sess.send("interrupt me".into()).await.unwrap();
        let _ = next_non_delta(&mut sess, |e| matches!(e, SessionEvent::TurnStarted { .. })).await;
        let int_handle = tokio::spawn(async {});
        int_handle.await.unwrap();
        // Need &mut for interrupt while next_event borrows &mut: do sequential (fake waits for interrupt before sending anything else)
        sess.interrupt().await.unwrap();
        let done = next_non_delta(&mut sess, |e| matches!(e, SessionEvent::TurnCompleted { .. })).await;
        match done {
            SessionEvent::TurnCompleted { status, .. } => assert_eq!(status, "interrupted"),
            _ => unreachable!(),
        }

        assert!(sess.is_alive());
        sess.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn resume_uses_thread_resume() {
        let fake = spawn_fake();
        let adapter = CodexAdapter::new(fake.to_string_lossy().to_string());
        let sess = adapter
            .open(OpenRequest {
                cwd: std::env::temp_dir(),
                model: None,
                resume: Some("thr_existing".into()),
            })
            .await
            .unwrap();
        assert_eq!(sess.external_id().as_deref(), Some("thr_existing"));
    }
}
