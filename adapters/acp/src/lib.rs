//! Agent Client Protocol (ACP) adapter.
//!
//! ACP is the open JSON-RPC 2.0 protocol over stdio used by editors to drive
//! coding agents (`agentclientprotocol.com`). One adapter implementation covers
//! every compatible CLI:
//!
//! * `opencode acp` (OpenCode)
//! * `gemini --experimental-acp` (Google Gemini CLI)
//! * `qwen --experimental-acp` (Qwen Code)
//! * `claude-code-acp`, `agy acp`, `zeroclaw acp`, … and custom commands.
//!
//! Flow: `initialize` → `session/new` (or `session/resume` / `session/load`) →
//! `session/prompt` (long-running response) with `session/update` notifications
//! and `session/request_permission` server requests in between → `session/cancel`
//! to interrupt.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agentbridge_agent_adapter::jsonrpc::{Incoming, RpcOutcome, StdioRpc};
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
use tokio::sync::oneshot;

#[derive(Debug, Clone)]
pub struct AcpAdapter {
    kind: String,
    name: String,
    program: String,
    args: Vec<String>,
}

impl AcpAdapter {
    pub fn new(kind: impl Into<String>, name: impl Into<String>, program: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            name: name.into(),
            program: program.into(),
            args: Vec::new(),
        }
    }

    pub fn with_args(mut self, args: &[&str]) -> Self {
        self.args = args.iter().map(|s| s.to_string()).collect();
        self
    }

    pub fn opencode() -> Self {
        Self::new("acp:opencode", "OpenCode (ACP)", "opencode").with_args(&["acp"])
    }

    pub fn gemini() -> Self {
        Self::new("acp:gemini", "Gemini CLI (ACP)", "gemini").with_args(&["--experimental-acp"])
    }

    pub fn qwen() -> Self {
        Self::new("acp:qwen", "Qwen Code (ACP)", "qwen").with_args(&["--experimental-acp"])
    }
}

#[async_trait]
impl AgentAdapter for AcpAdapter {
    fn kind(&self) -> &str {
        &self.kind
    }

    fn name(&self) -> &str {
        &self.name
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
        let exe = find_executable(&self.program);
        let version = if exe.is_some() {
            probe_version(&self.program, &["--version"]).await
        } else {
            None
        };
        let note = if exe.is_none() {
            Some(format!("`{}` not found on PATH", self.program))
        } else if version.is_none() {
            Some("version probe returned no output".to_string())
        } else {
            None
        };
        probe_view(&self.kind, &self.name, self.capabilities(), exe, version, note)
    }

    async fn open(&self, req: OpenRequest) -> AdapterResult<Box<dyn AgentSession>> {
        let rpc = StdioRpc::spawn(&self.program, &self.args, Some(&req.cwd), &[])?;

        // 1. initialize
        let init = rpc
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {
                        "fs": { "readTextFile": false, "writeTextFile": false },
                        "terminal": false
                    },
                    "clientInfo": { "name": "agentbridge", "version": env!("CARGO_PKG_VERSION") }
                }),
                Duration::from_secs(30),
            )
            .await?;

        let load_session = init
            .pointer("/agentCapabilities/loadSession")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let resume_supported = init
            .pointer("/agentCapabilities/sessionCapabilities/resume")
            .map(|v| !v.is_null())
            .unwrap_or(false);
        let agent_name = init
            .pointer("/agentInfo/name")
            .and_then(|v| v.as_str())
            .unwrap_or(&self.name)
            .to_string();
        let agent_version = init
            .pointer("/agentInfo/version")
            .and_then(|v| v.as_str())
            .map(String::from);

        let cwd_str = req.cwd.to_string_lossy().to_string();
        let mcp_servers = json!([]);

        // 2. session/new | session/resume | session/load
        let (session_id, is_resumed) = match &req.resume {
            Some(existing) if !existing.is_empty() => {
                if resume_supported {
                    match rpc
                        .request(
                            "session/resume",
                            json!({ "sessionId": existing, "cwd": cwd_str, "mcpServers": mcp_servers }),
                            Duration::from_secs(30),
                        )
                        .await
                    {
                        Ok(_) => (existing.clone(), true),
                        Err(e) if load_session => {
                            tracing::debug!(target: "agentbridge::acp", "session/resume failed ({e}); trying session/load");
                            rpc.request(
                                "session/load",
                                json!({ "sessionId": existing, "cwd": cwd_str, "mcpServers": mcp_servers }),
                                Duration::from_secs(30),
                            )
                            .await
                            .map_err(|e2| {
                                AdapterError::Session(format!("could not resume ACP session: {e2}"))
                            })?;
                            (existing.clone(), true)
                        }
                        Err(e) => {
                            return Err(AdapterError::Session(format!(
                                "could not resume ACP session: {e}"
                            )))
                        }
                    }
                } else if load_session {
                    rpc.request(
                        "session/load",
                        json!({ "sessionId": existing, "cwd": cwd_str, "mcpServers": mcp_servers }),
                        Duration::from_secs(30),
                    )
                    .await
                    .map_err(|e| AdapterError::Session(format!("could not load ACP session: {e}")))?;
                    (existing.clone(), true)
                } else {
                    return Err(AdapterError::Unsupported(
                        "this ACP agent does not support session/resume or session/load".into(),
                    ));
                }
            }
            _ => {
                let res = rpc
                    .request(
                        "session/new",
                        json!({ "cwd": cwd_str, "mcpServers": mcp_servers }),
                        Duration::from_secs(60),
                    )
                    .await?;
                let sid = res
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| AdapterError::Protocol("session/new response missing sessionId".into()))?
                    .to_string();
                (sid, false)
            }
        };

        // Best-effort model selection through ACP config options (`session/set_config_option`).
        let mut notice = None;
        if !is_resumed {
            if let Some(model) = &req.model {
                if !model.is_empty() {
                    match rpc
                        .request(
                            "session/set_config_option",
                            json!({ "sessionId": session_id, "configId": "model", "value": model }),
                            Duration::from_secs(15),
                        )
                        .await
                    {
                        Ok(_) => {}
                        Err(e) => notice = Some(format!("could not set model `{model}`: {e}")),
                    }
                }
            }
        }

        let mut pending_events = VecDeque::new();
        if is_resumed {
            pending_events.push_back(SessionEvent::Notice {
                message: format!("Resumed ACP session {session_id}"),
            });
        }
        if let Some(n) = notice {
            pending_events.push_back(SessionEvent::Notice { message: n });
        }
        pending_events.push_back(SessionEvent::Notice {
            message: format!(
                "Connected to {} {}",
                agent_name,
                agent_version.unwrap_or_default()
            )
            .trim()
            .to_string(),
        });

        Ok(Box::new(AcpSession {
            rpc,
            session_id,
            pending_approvals: HashMap::new(),
            pending_events,
            pending_prompt: None,
            alive: Arc::new(AtomicBool::new(true)),
            exit_reported: false,
        }))
    }
}

#[derive(Debug, Clone)]
struct ApprovalOptions {
    allow: Option<String>,
    reject: Option<String>,
}

struct AcpSession {
    rpc: StdioRpc,
    session_id: String,
    pending_approvals: HashMap<String, ApprovalOptions>,
    pending_events: VecDeque<SessionEvent>,
    /// In-flight `session/prompt` response (resolves when the turn ends).
    pending_prompt: Option<oneshot::Receiver<RpcOutcome>>,
    alive: Arc<AtomicBool>,
    exit_reported: bool,
}

enum Wake {
    Msg(Option<Incoming>),
    Prompt(Result<RpcOutcome, oneshot::error::RecvError>),
}

impl AcpSession {
    fn handle_update(&mut self, params: &Value, out: &mut Vec<SessionEvent>) {
        let Some(update) = params.get("update") else {
            return;
        };
        let kind = update.get("sessionUpdate").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "agent_message_chunk" => {
                if let Some(text) = chunk_text(update.get("content")) {
                    if !text.is_empty() {
                        out.push(SessionEvent::AgentMessageDelta { text });
                    }
                }
            }
            "agent_thought_chunk" => {
                if let Some(text) = chunk_text(update.get("content")) {
                    if !text.is_empty() {
                        out.push(SessionEvent::ReasoningDelta { text });
                    }
                }
            }
            "tool_call" => {
                let id = update
                    .get("toolCallId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let title = update
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let raw_kind = update
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("other")
                    .to_string();
                let status = map_status(update.get("status").and_then(|v| v.as_str()));
                let detail = update
                    .get("rawInput")
                    .filter(|v| !v.is_null())
                    .map(|v| truncate(&pretty(v), 4000));
                out.push(SessionEvent::ToolCall {
                    tool_call_id: id,
                    name: raw_kind.clone(),
                    kind: map_kind(&raw_kind),
                    title: truncate(&title, 240),
                    detail,
                    status,
                });
            }
            "tool_call_update" => {
                let id = update
                    .get("toolCallId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let status = map_status(update.get("status").and_then(|v| v.as_str()));
                let output = tool_update_output(update);
                out.push(SessionEvent::ToolCallUpdate {
                    tool_call_id: id,
                    status,
                    output,
                    exit_code: None,
                });
            }
            "plan" => {
                let steps: Vec<PlanStep> = update
                    .get("entries")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .map(|e| PlanStep {
                                step: e
                                    .get("content")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                status: e.get("status").and_then(|v| v.as_str()).map(String::from),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                out.push(SessionEvent::Plan { steps });
            }
            _ => {}
        }
    }

    fn handle_server_request(&mut self, id: Value, method: &str, params: &Value) -> Option<SessionEvent> {
        if method == "session/request_permission" {
            let request_id = rpc_id_key(&id);
            let options = params
                .get("options")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let mut allow = None;
            let mut reject = None;
            for opt in &options {
                let option_id = opt.get("optionId").and_then(|v| v.as_str()).map(String::from);
                let kind = opt.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                if kind.starts_with("allow") && allow.is_none() {
                    allow = option_id;
                } else if kind.starts_with("reject") && reject.is_none() {
                    reject = option_id;
                }
            }
            if reject.is_none() {
                reject = options
                    .last()
                    .and_then(|o| o.get("optionId"))
                    .and_then(|v| v.as_str())
                    .map(String::from);
            }
            self.pending_approvals
                .insert(request_id.clone(), ApprovalOptions { allow, reject });
            let tool_call = params.get("toolCall").cloned().unwrap_or(Value::Null);
            let raw_kind = tool_call.get("kind").and_then(|v| v.as_str()).unwrap_or("other");
            let title = tool_call
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Permission request")
                .to_string();
            return Some(SessionEvent::ApprovalRequest {
                request_id,
                tool_call_id: tool_call
                    .get("toolCallId")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                kind: map_approval_kind(raw_kind),
                title: truncate(&title, 240),
                detail: Some(format!(
                    "options: {}",
                    options
                        .iter()
                        .filter_map(|o| o.get("name").and_then(|v| v.as_str()))
                        .collect::<Vec<_>>()
                        .join(" / ")
                )),
            });
        }
        let _ = self
            .rpc
            .respond_error(&id, -32601, &format!("AgentBridge does not support `{method}`"));
        None
    }

    fn finish_prompt(&mut self, outcome: Result<RpcOutcome, oneshot::error::RecvError>) {
        match outcome {
            Ok(RpcOutcome::Ok(v)) => {
                let stop = v.get("stopReason").and_then(|s| s.as_str()).unwrap_or("end_turn");
                let status = match stop {
                    "cancelled" => "interrupted",
                    "refusal" => "failed",
                    _ => "completed",
                };
                self.pending_events.push_back(SessionEvent::TurnCompleted {
                    turn_id: None,
                    status: status.to_string(),
                    error: None,
                });
            }
            Ok(RpcOutcome::Err { code, message }) => {
                self.pending_events.push_back(SessionEvent::TurnCompleted {
                    turn_id: None,
                    status: "failed".to_string(),
                    error: Some(format!("{message} (rpc {code})")),
                });
            }
            Err(_) => { /* process exited; Exit branch handles it */ }
        }
    }
}

#[async_trait]
impl AgentSession for AcpSession {
    fn external_id(&self) -> Option<String> {
        Some(self.session_id.clone())
    }

    async fn send(&mut self, text: String) -> AdapterResult<()> {
        if self.pending_prompt.is_some() {
            return Err(AdapterError::Session(
                "a prompt is already running; interrupt it before sending another message".into(),
            ));
        }
        let call = self.rpc.start_request(
            "session/prompt",
            json!({
                "sessionId": self.session_id,
                "prompt": [{ "type": "text", "text": text }],
            }),
        )?;
        self.pending_prompt = Some(call.rx);
        self.pending_events
            .push_back(SessionEvent::TurnStarted { turn_id: None });
        Ok(())
    }

    async fn interrupt(&mut self) -> AdapterResult<()> {
        self.rpc
            .notify("session/cancel", json!({ "sessionId": self.session_id }))
    }

    async fn respond_approval(&mut self, request_id: &str, decision: ApprovalDecision) -> AdapterResult<()> {
        let opts = self
            .pending_approvals
            .remove(request_id)
            .ok_or_else(|| AdapterError::Session(format!("unknown approval request `{request_id}`")))?;
        // JSON-RPC ids we issued to the agent are integers; request_id is their string form.
        let rpc_id: Value = request_id
            .parse::<u64>()
            .map(Value::from)
            .unwrap_or_else(|_| Value::String(request_id.to_string()));
        let result = match decision {
            ApprovalDecision::Allow => match opts.allow {
                Some(option_id) => json!({ "outcome": { "outcome": "selected", "optionId": option_id } }),
                None => json!({ "outcome": { "outcome": "cancelled" } }),
            },
            ApprovalDecision::Deny => match opts.reject {
                Some(option_id) => json!({ "outcome": { "outcome": "selected", "optionId": option_id } }),
                None => json!({ "outcome": { "outcome": "cancelled" } }),
            },
            ApprovalDecision::Cancel => json!({ "outcome": { "outcome": "cancelled" } }),
        };
        self.rpc.respond(&rpc_id, result)?;
        Ok(())
    }

    async fn next_event(&mut self) -> Option<SessionEvent> {
        loop {
            if let Some(ev) = self.pending_events.pop_front() {
                return Some(ev);
            }
            let wake = if let Some(rx) = self.pending_prompt.as_mut() {
                tokio::select! {
                    msg = self.rpc.recv() => Wake::Msg(msg),
                    out = rx => Wake::Prompt(out),
                }
            } else {
                Wake::Msg(self.rpc.recv().await)
            };

            match wake {
                Wake::Prompt(out) => {
                    self.pending_prompt = None;
                    // Notifications emitted before the `session/prompt` response are already
                    // queued in the transport (the reader task routes messages in order).
                    // Drain them first so deltas/tool updates are emitted before TurnCompleted
                    // even if the prompt response resolved first in the select!.
                    while let Some(msg) = self.rpc.try_recv() {
                        match msg {
                            Incoming::Notification { method, params } => {
                                if method == "session/update" {
                                    let mut drained = Vec::new();
                                    self.handle_update(&params, &mut drained);
                                    self.pending_events.extend(drained);
                                }
                            }
                            Incoming::Request { id, method, params } => {
                                if let Some(ev) = self.handle_server_request(id, &method, &params) {
                                    self.pending_events.push_back(ev);
                                }
                            }
                            Incoming::Exit => {
                                self.alive.store(false, Ordering::SeqCst);
                            }
                            Incoming::Raw(_) => {}
                        }
                    }
                    self.finish_prompt(out);
                }
                Wake::Msg(None) => return None,
                Wake::Msg(Some(Incoming::Exit)) => {
                    self.alive.store(false, Ordering::SeqCst);
                    self.pending_prompt = None;
                    if self.exit_reported {
                        return None;
                    }
                    self.exit_reported = true;
                    let tail = self.rpc.stderr_tail();
                    let message = if tail.is_empty() {
                        "ACP agent process exited".to_string()
                    } else {
                        format!(
                            "ACP agent process exited: {}",
                            tail.lines().last().unwrap_or("").trim()
                        )
                    };
                    return Some(SessionEvent::Error { message });
                }
                Wake::Msg(Some(Incoming::Notification { method, params })) => {
                    let mut out = Vec::new();
                    if method == "session/update" {
                        self.handle_update(&params, &mut out);
                    }
                    self.pending_events.extend(out);
                }
                Wake::Msg(Some(Incoming::Request { id, method, params })) => {
                    if let Some(ev) = self.handle_server_request(id, &method, &params) {
                        return Some(ev);
                    }
                }
                Wake::Msg(Some(Incoming::Raw(_))) => {}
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

fn chunk_text(content: Option<&Value>) -> Option<String> {
    let c = content?;
    match c.get("type").and_then(|v| v.as_str()) {
        Some("text") => c.get("text").and_then(|v| v.as_str()).map(String::from),
        _ => None,
    }
}

fn tool_update_output(update: &Value) -> Option<String> {
    if let Some(raw) = update.get("rawOutput") {
        if !raw.is_null() {
            return Some(match raw.as_str() {
                Some(s) => s.to_string(),
                None => truncate(&raw.to_string(), 8000),
            });
        }
    }
    let content = update.get("content")?.as_array()?;
    let mut parts = Vec::new();
    for item in content {
        match item.get("type").and_then(|v| v.as_str()) {
            Some("content") => {
                if let Some(inner) = item.get("content") {
                    if let Some(t) = inner.get("text").and_then(|v| v.as_str()) {
                        parts.push(t.to_string());
                    }
                }
            }
            Some("diff") => {
                if let Some(t) = item.get("path").and_then(|v| v.as_str()) {
                    parts.push(format!("diff: {t}"));
                }
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(truncate(&parts.join("\n"), 8000))
    }
}

fn map_kind(kind: &str) -> ToolKind {
    match kind {
        "execute" => ToolKind::Command,
        "edit" | "delete" | "move" => ToolKind::FileEdit,
        "read" => ToolKind::FileRead,
        "search" => ToolKind::Search,
        "fetch" => ToolKind::Web,
        _ => ToolKind::Other,
    }
}

fn map_approval_kind(kind: &str) -> ApprovalKind {
    match map_kind(kind) {
        ToolKind::Command => ApprovalKind::Command,
        ToolKind::FileEdit => ApprovalKind::FileEdit,
        _ => ApprovalKind::Permissions,
    }
}

fn map_status(status: Option<&str>) -> ToolStatus {
    match status {
        Some("pending") => ToolStatus::Pending,
        Some("in_progress") | Some("inProgress") => ToolStatus::InProgress,
        Some("failed") | Some("error") => ToolStatus::Failed,
        _ => ToolStatus::Completed,
    }
}

fn rpc_id_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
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

    const FAKE_ACP: &str = r#"
import sys, json

next_id = 100
pending_perm = None

def send(obj):
    print(json.dumps(obj), flush=True)

def ask_permission():
    global pending_perm
    pending_perm = next_id
    send({"jsonrpc": "2.0", "id": pending_perm, "method": "session/request_permission", "params": {
        "sessionId": "ses_fake",
        "toolCall": {"toolCallId": "call_1", "title": "Run echo hi", "kind": "execute", "status": "pending"},
        "options": [
            {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
            {"optionId": "reject_once", "name": "Reject once", "kind": "reject_once"}
        ]}})

for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": 1,
            "agentCapabilities": {"loadSession": True, "promptCapabilities": {"image": False, "audio": False, "embeddedContext": True},
                                   "sessionCapabilities": {"resume": {}, "close": {}}},
            "agentInfo": {"name": "Fake ACP", "version": "0.0.1"},
            "authMethods": []}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "ses_fake"}})
    elif method == "session/resume":
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/set_config_option":
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/prompt":
        text = params["prompt"][0]["text"]
        sid = params["sessionId"]
        if "approve me" in text:
            ask_permission()
            # wait for the permission response
            for l2 in sys.stdin:
                m2 = json.loads(l2)
                if m2.get("id") == pending_perm:
                    outcome = m2.get("result", {}).get("outcome", {})
                    chosen = outcome.get("optionId", outcome.get("outcome", "?"))
                    break
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                "sessionUpdate": "tool_call", "toolCallId": "call_1", "title": "Run echo hi", "kind": "execute", "status": "in_progress"}}})
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                "sessionUpdate": "tool_call_update", "toolCallId": "call_1", "status": "completed",
                "content": [{"type": "content", "content": {"type": "text", "text": "hi"}}]}}})
            sid_msg = "Approval result: " + str(chosen)
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": sid_msg}}}})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        elif "interrupt me" in text:
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "working..."}}}})
            # wait for session/cancel notification
            for l2 in sys.stdin:
                m2 = json.loads(l2)
                if m2.get("method") == "session/cancel":
                    break
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "cancelled"}})
        else:
            for chunk in ["Hello", " from", " ACP"]:
                send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                    "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": chunk}}}})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#;

    fn spawn_fake() -> std::path::PathBuf {
        // Written once per test process: re-writing while another test forks would
        // expose the script's write fd to the child and cause ETXTBSY on exec.
        static FAKE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        FAKE.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("ab-acp-fake-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("fake_acp.py");
            std::fs::write(&path, format!("#!/usr/bin/env python3\n{FAKE_ACP}")).unwrap();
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
    async fn fake_acp_end_to_end() {
        let fake = spawn_fake();
        let adapter = AcpAdapter::new("acp:fake", "Fake ACP", fake.to_string_lossy().to_string());
        let cwd = std::env::temp_dir();
        let mut sess = adapter
            .open(OpenRequest {
                cwd,
                model: None,
                resume: None,
            })
            .await
            .unwrap();
        assert_eq!(sess.external_id().as_deref(), Some("ses_fake"));

        // normal turn
        sess.send("hello".into()).await.unwrap();
        let mut text = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let ev = tokio::time::timeout_at(deadline, sess.next_event())
                .await
                .unwrap()
                .unwrap();
            match ev {
                SessionEvent::Notice { .. } | SessionEvent::TurnStarted { .. } => {}
                SessionEvent::AgentMessageDelta { text: t } => text.push_str(&t),
                SessionEvent::TurnCompleted { status, .. } => {
                    assert_eq!(status, "completed");
                    break;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(text, "Hello from ACP");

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
            SessionEvent::ToolCall { kind, .. } => assert_eq!(kind, ToolKind::Command),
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
        sess.send("interrupt me".into()).await.unwrap();
        wait_for(&mut sess, |e| matches!(e, SessionEvent::AgentMessageDelta { .. })).await;
        sess.interrupt().await.unwrap();
        let done = wait_for(&mut sess, |e| matches!(e, SessionEvent::TurnCompleted { .. })).await;
        match done {
            SessionEvent::TurnCompleted { status, .. } => assert_eq!(status, "interrupted"),
            _ => unreachable!(),
        }

        sess.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn fake_acp_resume() {
        let fake = spawn_fake();
        let adapter = AcpAdapter::new("acp:fake", "Fake ACP", fake.to_string_lossy().to_string());
        let sess = adapter
            .open(OpenRequest {
                cwd: std::env::temp_dir(),
                model: None,
                resume: Some("ses_old".into()),
            })
            .await
            .unwrap();
        assert_eq!(sess.external_id().as_deref(), Some("ses_old"));
    }
}
