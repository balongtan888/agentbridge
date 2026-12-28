//! Unified Agent Adapter layer.
//!
//! Every third-party agent (Codex CLI, Claude Code, ACP agents, custom CLIs) is
//! wrapped by an `AgentAdapter` which spawns and drives the *official* CLI or
//! protocol — third-party code is never modified and never re-implemented as a
//! plain chat API.
//!
//! * `AgentAdapter` — factory: probe availability, open a session.
//! * `AgentSession` — live handle: send prompt, interrupt, answer approvals,
//!   receive normalized `SessionEvent`s.
//! * `jsonrpc::StdioRpc` — newline-delimited JSON-RPC 2.0 client over stdio,
//!   shared by the Codex app-server and ACP adapters.

pub mod jsonrpc;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agentbridge_protocol::{AgentCapabilities, AgentProbeView, ApprovalDecision, SessionEvent};
use async_trait::async_trait;

#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("agent executable not found: {0}")]
    NotFound(String),
    #[error("failed to spawn agent: {0}")]
    Spawn(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("unsupported operation: {0}")]
    Unsupported(String),
    #[error("timed out waiting for {0}")]
    Timeout(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("agent process exited")]
    Exited,
    #[error("session error: {0}")]
    Session(String),
}

pub type AdapterResult<T> = Result<T, AdapterError>;

/// Parameters for opening an agent session.
#[derive(Debug, Clone)]
pub struct OpenRequest {
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// Agent-native session/thread id to resume (when the adapter supports resume).
    pub resume: Option<String>,
}

/// A live, normalized agent session.
#[async_trait]
pub trait AgentSession: Send {
    /// Agent-native session id (Codex thread id, Claude session_id, ACP sessionId).
    fn external_id(&self) -> Option<String>;

    /// Deliver a user prompt. Returns once the prompt has been accepted locally;
    /// all output arrives through `next_event`.
    async fn send(&mut self, text: String) -> AdapterResult<()>;

    /// Ask the agent to interrupt the current turn.
    async fn interrupt(&mut self) -> AdapterResult<()>;

    /// Answer a pending `ApprovalRequest` (request ids are emitted in `SessionEvent::ApprovalRequest`).
    async fn respond_approval(&mut self, request_id: &str, decision: ApprovalDecision) -> AdapterResult<()>;

    /// Next normalized event, or `None` when the agent process has ended.
    async fn next_event(&mut self) -> Option<SessionEvent>;

    /// True while the agent process is still running.
    fn is_alive(&self) -> bool;

    /// Politely stop the agent and reap the process.
    async fn shutdown(&mut self) -> AdapterResult<()>;
}

/// Factory for one kind of agent.
#[async_trait]
pub trait AgentAdapter: Send + Sync {
    /// Stable adapter id used in API/DB (e.g. `codex`, `claude-code`, `acp:opencode`).
    fn kind(&self) -> &str;
    /// Human readable name.
    fn name(&self) -> &str;
    fn capabilities(&self) -> AgentCapabilities;
    /// Check whether the underlying CLI/protocol is available.
    async fn probe(&self) -> AgentProbeView;
    /// Spawn/open an agent session.
    async fn open(&self, req: OpenRequest) -> AdapterResult<Box<dyn AgentSession>>;
}

/// Registry of available adapters (populated by `agentbridge-core`).
#[derive(Default)]
pub struct AdapterRegistry {
    adapters: RwLock<Vec<Arc<dyn AgentAdapter>>>,
}

impl AdapterRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, adapter: Arc<dyn AgentAdapter>) {
        let mut list = self.adapters.write().unwrap();
        if let Some(existing) = list.iter_mut().find(|a| a.kind() == adapter.kind()) {
            *existing = adapter;
        } else {
            list.push(adapter);
        }
    }

    pub fn get(&self, kind: &str) -> Option<Arc<dyn AgentAdapter>> {
        self.adapters
            .read()
            .unwrap()
            .iter()
            .find(|a| a.kind() == kind)
            .cloned()
    }

    pub fn list(&self) -> Vec<Arc<dyn AgentAdapter>> {
        self.adapters.read().unwrap().clone()
    }

    /// Probe every registered adapter (in parallel).
    pub async fn probe_all(&self) -> Vec<AgentProbeView> {
        let adapters = self.list();
        let mut set = tokio::task::JoinSet::new();
        for (idx, a) in adapters.into_iter().enumerate() {
            set.spawn(async move { (idx, a.probe().await) });
        }
        let mut results: HashMap<usize, AgentProbeView> = HashMap::new();
        while let Some(res) = set.join_next().await {
            if let Ok((idx, view)) = res {
                results.insert(idx, view);
            }
        }
        let mut keys: Vec<usize> = results.keys().copied().collect();
        keys.sort_unstable();
        keys.into_iter().filter_map(|k| results.remove(&k)).collect()
    }
}

// ---------------------------------------------------------------------------
// Small helpers shared by adapters
// ---------------------------------------------------------------------------

/// Resolve an executable name (or path) against `PATH`.
pub fn find_executable(program: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if program.contains('/') || program.contains('\\') {
        return if p.is_file() { Some(p.to_path_buf()) } else { None };
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let c = dir.join(format!("{program}.{ext}"));
                if c.is_file() {
                    return Some(c);
                }
            }
        }
    }
    None
}

/// Run `<program> <args...>` and return the first non-empty output line (version string).
pub async fn probe_version(program: &str, args: &[&str]) -> Option<String> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args).stdin(std::process::Stdio::null());
    let out = tokio::time::timeout(Duration::from_secs(8), cmd.output())
        .await
        .ok()?
        .ok()?;
    let text = if !out.stdout.is_empty() {
        String::from_utf8_lossy(&out.stdout).to_string()
    } else {
        String::from_utf8_lossy(&out.stderr).to_string()
    };
    let line = text
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty() && !l.starts_with("WARNING"))?;
    Some(line.chars().take(120).collect())
}

/// Build an `AgentProbeView` from a probe result.
pub fn probe_view(
    kind: &str,
    name: &str,
    capabilities: AgentCapabilities,
    executable: Option<PathBuf>,
    version: Option<String>,
    note: Option<String>,
) -> AgentProbeView {
    let available = executable.is_some() && version.is_some();
    AgentProbeView {
        kind: kind.to_string(),
        name: name.to_string(),
        available,
        version,
        executable: executable.map(|p| p.display().to_string()),
        note,
        capabilities,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_executable_works_for_sh() {
        assert!(find_executable("sh").is_some());
        assert!(find_executable("definitely-not-a-real-binary-xyz").is_none());
    }

    #[tokio::test]
    async fn probe_version_reads_first_line() {
        let v = probe_version("sh", &["-c", "echo hello-1.2.3"]).await;
        assert_eq!(v.as_deref(), Some("hello-1.2.3"));
    }
}
