//! Shared wire types for AgentBridge.
//!
//! This crate is intentionally dependency-light (only `serde`/`serde_json`) so it
//! compiles for both native targets and `wasm32-unknown-unknown` (web client).
//!
//! It defines:
//! * DTOs exchanged over the REST API (`/api/v1/...`).
//! * The WebSocket message envelope (`ClientMessage` / `ServerMessage`).
//! * The normalized `SessionEvent` stream emitted by every agent adapter.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Version of the AgentBridge wire protocol. Bump on breaking changes.
pub const PROTOCOL_VERSION: u32 = 1;

pub const SERVER_NAME: &str = "AgentBridge";

// ---------------------------------------------------------------------------
// Identities / devices
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
    pub protocol_version: u32,
    /// True when the caller presented a valid device token.
    #[serde(default)]
    pub paired: bool,
    /// True when the server has at least one paired device.
    #[serde(default)]
    pub has_devices: bool,
    pub server_time: String,
    #[serde(default)]
    pub relay_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub created_at: String,
    pub last_seen_at: Option<String>,
    pub revoked: bool,
    #[serde(default)]
    pub is_current: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairRequest {
    /// Human-entered pairing code (case/format insensitive).
    pub code: String,
    pub device_name: String,
    /// "web" | "mobile" | "desktop" | "cli"
    #[serde(default)]
    pub device_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairResponse {
    pub token: String,
    pub device: DeviceView,
    pub server: ServerInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingCodeView {
    pub code: String,
    pub expires_at: String,
    /// URL the phone can open to prefill the pairing screen.
    pub url: String,
    /// Optional SVG QR code for the URL (rendered by the server).
    #[serde(default)]
    pub qr_svg: Option<String>,
}

// ---------------------------------------------------------------------------
// Agents / projects
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct AgentCapabilities {
    pub streaming: bool,
    pub resume: bool,
    pub interrupt: bool,
    pub approvals: bool,
    pub model_selection: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AgentProbeView {
    /// Stable adapter id, e.g. `codex`, `claude-code`, `acp:opencode`.
    pub kind: String,
    pub name: String,
    pub available: bool,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub executable: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    pub capabilities: AgentCapabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateProjectRequest {
    pub name: String,
    pub path: String,
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Starting,
    Idle,
    Running,
    WaitingApproval,
    Stopped,
    Error,
}

impl SessionStatus {
    pub fn is_active(self) -> bool {
        matches!(
            self,
            SessionStatus::Starting
                | SessionStatus::Idle
                | SessionStatus::Running
                | SessionStatus::WaitingApproval
        )
    }
    pub fn as_str(self) -> &'static str {
        match self {
            SessionStatus::Starting => "starting",
            SessionStatus::Idle => "idle",
            SessionStatus::Running => "running",
            SessionStatus::WaitingApproval => "waiting_approval",
            SessionStatus::Stopped => "stopped",
            SessionStatus::Error => "error",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "starting" => SessionStatus::Starting,
            "idle" => SessionStatus::Idle,
            "running" => SessionStatus::Running,
            "waiting_approval" => SessionStatus::WaitingApproval,
            "stopped" => SessionStatus::Stopped,
            _ => SessionStatus::Error,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionView {
    pub id: String,
    pub title: String,
    /// Adapter kind (e.g. `codex`, `claude-code`, `acp:opencode`).
    pub agent: String,
    pub agent_name: String,
    pub cwd: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    pub status: SessionStatus,
    /// Agent-native session/thread id used for resume (Codex thread id, Claude session id, ACP session id).
    #[serde(default)]
    pub external_id: Option<String>,
    pub last_seq: u64,
    /// True while an agent process is attached to this session in the daemon.
    pub live: bool,
    #[serde(default)]
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSessionRequest {
    /// Adapter kind from `GET /api/v1/agents`.
    pub agent: String,
    /// Working directory (must be inside an allowed workspace root).
    #[serde(default)]
    pub cwd: Option<String>,
    /// Alternative to `cwd`: id of a registered project.
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendMessageRequest {
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalDecisionRequest {
    /// "allow" | "deny" | "cancel"
    pub decision: ApprovalDecision,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Allow,
    Deny,
    Cancel,
}

impl ApprovalDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalDecision::Allow => "allow",
            ApprovalDecision::Deny => "deny",
            ApprovalDecision::Cancel => "cancel",
        }
    }
}

// ---------------------------------------------------------------------------
// Normalized session events
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Command,
    FileEdit,
    FileRead,
    Search,
    Web,
    Mcp,
    Other,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    Command,
    FileEdit,
    Permissions,
    Question,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlanStep {
    pub step: String,
    #[serde(default)]
    pub status: Option<String>,
}

/// One durable event in a session timeline.
///
/// Events are persisted with a monotonically increasing per-session `seq`
/// (see `EventEnvelope`) and broadcast to every subscribed client.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    /// A user message accepted by the session.
    UserMessage { text: String },
    /// A new agent turn started.
    TurnStarted {
        #[serde(default)]
        turn_id: Option<String>,
    },
    /// Streaming assistant text delta.
    AgentMessageDelta { text: String },
    /// A complete assistant message (authoritative, replaces any streamed delta buffer).
    AgentMessage { text: String },
    /// Streaming reasoning/thinking text delta.
    ReasoningDelta { text: String },
    /// The agent published/updated a plan.
    Plan { steps: Vec<PlanStep> },
    /// A tool invocation started.
    ToolCall {
        tool_call_id: String,
        /// Native tool name (e.g. `Bash`, `apply_patch`, `read`).
        name: String,
        kind: ToolKind,
        title: String,
        #[serde(default)]
        detail: Option<String>,
        status: ToolStatus,
    },
    /// A tool invocation progressed or finished.
    ToolCallUpdate {
        tool_call_id: String,
        status: ToolStatus,
        #[serde(default)]
        output: Option<String>,
        #[serde(default)]
        exit_code: Option<i64>,
    },
    /// Incremental terminal/output text from a running tool.
    CommandOutput {
        #[serde(default)]
        tool_call_id: Option<String>,
        text: String,
    },
    /// The agent is asking the user to approve an action. Answer with `approval.respond`.
    ApprovalRequest {
        request_id: String,
        #[serde(default)]
        tool_call_id: Option<String>,
        kind: ApprovalKind,
        title: String,
        #[serde(default)]
        detail: Option<String>,
    },
    /// An approval request was answered.
    ApprovalResolved {
        request_id: String,
        decision: ApprovalDecision,
        #[serde(default)]
        by_device: Option<String>,
    },
    /// A file was changed by the agent (summary; the full diff is available via the diff endpoint).
    FileChange {
        path: String,
        /// "add" | "modify" | "delete"
        change: String,
        #[serde(default)]
        diff: Option<String>,
    },
    /// Token / cost usage reported by the agent.
    Usage {
        #[serde(default)]
        input_tokens: Option<u64>,
        #[serde(default)]
        output_tokens: Option<u64>,
        #[serde(default)]
        total_tokens: Option<u64>,
        #[serde(default)]
        cost_usd: Option<f64>,
    },
    /// A turn finished.
    TurnCompleted {
        #[serde(default)]
        turn_id: Option<String>,
        /// "completed" | "interrupted" | "failed" | "max_tokens" | "refusal"
        status: String,
        #[serde(default)]
        error: Option<String>,
    },
    /// Session status transition.
    StatusChanged { status: SessionStatus },
    /// A non-fatal informational notice (e.g. "session resumed", "agent process exited").
    Notice { message: String },
    /// An error surfaced to the user.
    Error { message: String },
}

impl SessionEvent {
    pub fn kind(&self) -> &'static str {
        match self {
            SessionEvent::UserMessage { .. } => "user_message",
            SessionEvent::TurnStarted { .. } => "turn_started",
            SessionEvent::AgentMessageDelta { .. } => "agent_message_delta",
            SessionEvent::AgentMessage { .. } => "agent_message",
            SessionEvent::ReasoningDelta { .. } => "reasoning_delta",
            SessionEvent::Plan { .. } => "plan",
            SessionEvent::ToolCall { .. } => "tool_call",
            SessionEvent::ToolCallUpdate { .. } => "tool_call_update",
            SessionEvent::CommandOutput { .. } => "command_output",
            SessionEvent::ApprovalRequest { .. } => "approval_request",
            SessionEvent::ApprovalResolved { .. } => "approval_resolved",
            SessionEvent::FileChange { .. } => "file_change",
            SessionEvent::Usage { .. } => "usage",
            SessionEvent::TurnCompleted { .. } => "turn_completed",
            SessionEvent::StatusChanged { .. } => "status_changed",
            SessionEvent::Notice { .. } => "notice",
            SessionEvent::Error { .. } => "error",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EventEnvelope {
    pub session_id: String,
    pub seq: u64,
    pub ts: String,
    pub event: SessionEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventPage {
    pub session_id: String,
    pub events: Vec<EventEnvelope>,
    pub last_seq: u64,
}

// ---------------------------------------------------------------------------
// Files / git
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    /// Path relative to the session working directory.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileListing {
    pub path: String,
    pub entries: Vec<FileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileContent {
    pub path: String,
    pub size: u64,
    pub truncated: bool,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitStatusEntry {
    pub status: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitDiffView {
    #[serde(default)]
    pub branch: Option<String>,
    pub status: Vec<GitStatusEntry>,
    pub diff: String,
    pub truncated: bool,
}

// ---------------------------------------------------------------------------
// Model gateway
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    OpenAi,
    Anthropic,
    Gemini,
    DeepSeek,
    Qwen,
    OpenAiCompatible,
    Custom,
}

impl ProviderKind {
    pub fn label(self) -> &'static str {
        match self {
            ProviderKind::OpenAi => "OpenAI",
            ProviderKind::Anthropic => "Anthropic",
            ProviderKind::Gemini => "Google Gemini",
            ProviderKind::DeepSeek => "DeepSeek",
            ProviderKind::Qwen => "Qwen (DashScope)",
            ProviderKind::OpenAiCompatible => "OpenAI-Compatible",
            ProviderKind::Custom => "Custom",
        }
    }

    /// Default API base URL used when the user does not provide one.
    pub fn default_base_url(self) -> Option<&'static str> {
        match self {
            ProviderKind::OpenAi => Some("https://api.openai.com/v1"),
            ProviderKind::Anthropic => Some("https://api.anthropic.com/v1"),
            ProviderKind::Gemini => Some("https://generativelanguage.googleapis.com/v1beta/openai"),
            ProviderKind::DeepSeek => Some("https://api.deepseek.com/v1"),
            ProviderKind::Qwen => Some("https://dashscope.aliyuncs.com/compatible-mode/v1"),
            ProviderKind::OpenAiCompatible | ProviderKind::Custom => None,
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "open_ai" | "openai" => ProviderKind::OpenAi,
            "anthropic" => ProviderKind::Anthropic,
            "gemini" => ProviderKind::Gemini,
            "deep_seek" | "deepseek" => ProviderKind::DeepSeek,
            "qwen" => ProviderKind::Qwen,
            "open_ai_compatible" | "openai_compatible" => ProviderKind::OpenAiCompatible,
            _ => ProviderKind::Custom,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderView {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    /// API key is write-only: the server never returns it, only a hint like `sk-…4f2a`.
    pub has_api_key: bool,
    #[serde(default)]
    pub api_key_hint: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderRequest {
    pub name: String,
    pub kind: ProviderKind,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub models: Option<Vec<String>>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderTestResult {
    pub ok: bool,
    pub message: String,
    pub latency_ms: u64,
    #[serde(default)]
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UsageRowView {
    pub agent: String,
    #[serde(default)]
    pub model: Option<String>,
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UsageSummary {
    pub total_requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub rows: Vec<UsageRowView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: i64,
    pub ts: String,
    pub actor: Option<String>,
    pub action: String,
    pub detail: String,
}

// ---------------------------------------------------------------------------
// WebSocket envelope
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// Request/response command. `method` is one of:
    /// `ping`, `session.subscribe`, `session.unsubscribe`, `session.send`,
    /// `session.interrupt`, `approval.respond`, `session.stop`.
    Request {
        id: String,
        method: String,
        #[serde(default)]
        params: Value,
    },
    Ping,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Hello {
        device: DeviceView,
        server: ServerInfo,
    },
    Response {
        id: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Event {
        session_id: String,
        seq: u64,
        ts: String,
        event: SessionEvent,
    },
    SessionUpdated {
        session: SessionView,
    },
    Pong {
        ts: String,
    },
    Error {
        message: String,
    },
}

impl ServerMessage {
    pub fn response_ok(id: impl Into<String>, result: Value) -> Self {
        ServerMessage::Response {
            id: id.into(),
            ok: true,
            result: Some(result),
            error: None,
        }
    }
    pub fn response_err(id: impl Into<String>, error: impl Into<String>) -> Self {
        ServerMessage::Response {
            id: id.into(),
            ok: false,
            result: None,
            error: Some(error.into()),
        }
    }
    pub fn from_envelope(env: &EventEnvelope) -> Self {
        ServerMessage::Event {
            session_id: env.session_id.clone(),
            seq: env.seq,
            ts: env.ts.clone(),
            event: env.event.clone(),
        }
    }
}

/// Well-known WebSocket request method names.
pub mod methods {
    pub const PING: &str = "ping";
    pub const SESSION_SUBSCRIBE: &str = "session.subscribe";
    pub const SESSION_UNSUBSCRIBE: &str = "session.unsubscribe";
    pub const SESSION_SEND: &str = "session.send";
    pub const SESSION_INTERRUPT: &str = "session.interrupt";
    pub const SESSION_STOP: &str = "session.stop";
    pub const APPROVAL_RESPOND: &str = "approval.respond";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_roundtrip() {
        let ev = SessionEvent::ToolCall {
            tool_call_id: "call_1".into(),
            name: "Bash".into(),
            kind: ToolKind::Command,
            title: "ls -la".into(),
            detail: Some("{\"command\":\"ls -la\"}".into()),
            status: ToolStatus::InProgress,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains("\"type\":\"tool_call\""));
        let back: SessionEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(ev, back);
    }

    #[test]
    fn envelope_roundtrip() {
        let env = EventEnvelope {
            session_id: "s1".into(),
            seq: 7,
            ts: "2026-01-01T00:00:00Z".into(),
            event: SessionEvent::AgentMessageDelta { text: "hi".into() },
        };
        let msg = ServerMessage::from_envelope(&env);
        let json = serde_json::to_string(&msg).unwrap();
        let back: ServerMessage = serde_json::from_str(&json).unwrap();
        match back {
            ServerMessage::Event { seq, event, .. } => {
                assert_eq!(seq, 7);
                assert_eq!(event, env.event);
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn client_message_parse() {
        let m: ClientMessage = serde_json::from_str(
            r#"{"type":"request","id":"1","method":"session.send","params":{"text":"hi"}}"#,
        )
        .unwrap();
        match m {
            ClientMessage::Request { method, .. } => assert_eq!(method, "session.send"),
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn provider_kind_serde() {
        let k = ProviderKind::OpenAiCompatible;
        let s = serde_json::to_string(&k).unwrap();
        assert_eq!(s, "\"open_ai_compatible\"");
        assert_eq!(ProviderKind::parse("openai"), ProviderKind::OpenAi);
        assert_eq!(ProviderKind::parse("deepseek"), ProviderKind::DeepSeek);
    }
}
