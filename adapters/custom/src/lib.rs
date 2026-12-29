//! Custom CLI adapter — wrap any command-line agent.
//!
//! A command template is executed per turn through the system shell with these
//! placeholders (shell-quoted before substitution):
//!
//! * `{prompt}` — the user's message
//! * `{cwd}` — the session working directory
//! * `{resume_id}` — the agent-native resume id captured from a previous turn
//!   (empty on the first turn)
//!
//! The same values are also exported as environment variables:
//! `AGENTBRIDGE_PROMPT`, `AGENTBRIDGE_CWD`, `AGENTBRIDGE_RESUME_ID`.
//!
//! ## stdout mini-protocol
//!
//! Lines that are not JSON objects are streamed to the client as assistant text.
//! Optional JSON lines refine the output:
//!
//! ```json
//! {"type":"session_id","id":"thread-123"}
//! {"type":"text","text":"assistant delta"}
//! {"type":"message","text":"full assistant message"}
//! {"type":"tool_call","id":"t1","name":"grep","title":"search repo","kind":"search","detail":"..."}
//! {"type":"tool_result","id":"t1","status":"completed","output":"...","exit_code":0}
//! {"type":"error","message":"something went wrong"}
//! {"type":"done","status":"completed"}
//! ```
//!
//! When the process exits, a `TurnCompleted` event is emitted (`failed` for a
//! non-zero exit code unless a `done` line said otherwise). `interrupt()` kills
//! the running turn process.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use agentbridge_agent_adapter::{AdapterError, AdapterResult, AgentAdapter, AgentSession, OpenRequest};
use agentbridge_protocol::{
    AgentCapabilities, AgentProbeView, ApprovalDecision, SessionEvent, ToolKind, ToolStatus,
};
use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone)]
pub struct CustomAdapter {
    kind: String,
    name: String,
    template: String,
}

impl CustomAdapter {
    /// `name` identifies the adapter (kind = `custom:<name>`).
    pub fn new(name: impl Into<String>, template: impl Into<String>) -> Self {
        let name = name.into();
        Self {
            kind: format!("custom:{name}"),
            name,
            template: template.into(),
        }
    }
    pub fn template(&self) -> &str {
        &self.template
    }
}

#[async_trait]
impl AgentAdapter for CustomAdapter {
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
            approvals: false,
            model_selection: false,
        }
    }
    async fn probe(&self) -> AgentProbeView {
        // A custom template is configured explicitly by the user; the first
        // shell token is checked for existence when it looks like a path/name.
        let first = self.template.split_whitespace().next().unwrap_or("");
        let exe = agentbridge_agent_adapter::find_executable(first);
        AgentProbeView {
            kind: self.kind.clone(),
            name: self.name.clone(),
            available: !self.template.trim().is_empty(),
            version: None,
            executable: exe.map(|p| p.display().to_string()),
            note: Some("custom command template".to_string()),
            capabilities: self.capabilities(),
        }
    }
    async fn open(&self, req: OpenRequest) -> AdapterResult<Box<dyn AgentSession>> {
        let (tx, rx) = mpsc::unbounded_channel();
        let external_id = Arc::new(std::sync::Mutex::new(req.resume.clone()));
        Ok(Box::new(CustomSession {
            kind: self.kind.clone(),
            template: self.template.clone(),
            cwd: req.cwd,
            external_id: external_id.clone(),
            alive: Arc::new(AtomicBool::new(true)),
            event_tx: tx,
            event_rx: rx,
            cancel_tx: None,
            pending_events: std::collections::VecDeque::new(),
        }))
    }
}

struct CustomSession {
    #[allow(dead_code)]
    kind: String,
    template: String,
    cwd: PathBuf,
    external_id: Arc<std::sync::Mutex<Option<String>>>,
    alive: Arc<AtomicBool>,
    event_tx: mpsc::UnboundedSender<SessionEvent>,
    event_rx: mpsc::UnboundedReceiver<SessionEvent>,
    cancel_tx: Option<oneshot::Sender<()>>,
    pending_events: std::collections::VecDeque<SessionEvent>,
}

fn shell_quote(s: &str) -> String {
    #[cfg(windows)]
    {
        format!("\"{}\"", s.replace('"', "\\\""))
    }
    #[cfg(not(windows))]
    {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Render one command template in a single pass. Sequential `str::replace`
/// calls re-scan already-substituted values, so a prompt containing `{cwd}` or
/// `{resume_id}` would get shell-quoted path values injected inside its quoted
/// argument (and could break out of the quoting).
fn render_command_template(template: &str, prompt: &str, cwd: &str, resume_id: &str) -> String {
    let replacements = [
        ("{prompt}", shell_quote(prompt)),
        ("{cwd}", shell_quote(cwd)),
        ("{resume_id}", shell_quote(resume_id)),
    ];
    let mut out = String::with_capacity(template.len() + prompt.len() + cwd.len() + resume_id.len());
    let mut rest = template;
    while !rest.is_empty() {
        let Some(pos) = rest.find('{') else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if let Some((key, value)) = replacements.iter().find(|(key, _)| tail.starts_with(*key)) {
            out.push_str(value);
            rest = &tail[key.len()..];
        } else {
            out.push('{');
            rest = &tail[1..];
        }
    }
    out
}

impl CustomSession {
    fn render_command(&self, prompt: &str, resume_id: &str) -> String {
        render_command_template(
            &self.template,
            prompt,
            &self.cwd.to_string_lossy(),
            resume_id,
        )
    }
}

#[async_trait]
impl AgentSession for CustomSession {
    fn external_id(&self) -> Option<String> {
        self.external_id.lock().unwrap().clone()
    }

    async fn send(&mut self, text: String) -> AdapterResult<()> {
        if self.cancel_tx.is_some() {
            return Err(AdapterError::Session("a turn is already running".into()));
        }
        if !self.alive.load(Ordering::SeqCst) {
            return Err(AdapterError::Session("session has been shut down".into()));
        }
        let resume_id = self.external_id();
        let rendered = self.render_command(&text, resume_id.as_deref().unwrap_or(""));
        let (cancel_tx, cancel_rx) = oneshot::channel();
        self.cancel_tx = Some(cancel_tx);
        self.pending_events
            .push_back(SessionEvent::TurnStarted { turn_id: None });

        let cwd = self.cwd.clone();
        let external_id = self.external_id.clone();
        let alive = self.alive.clone();
        let event_tx = self.event_tx.clone();
        let prompt = text.clone();

        tokio::spawn(async move {
            run_turn(rendered, cwd, prompt, external_id, alive, event_tx, cancel_rx).await;
        });
        Ok(())
    }

    async fn interrupt(&mut self) -> AdapterResult<()> {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
        Ok(())
    }

    async fn respond_approval(
        &mut self,
        _request_id: &str,
        _decision: ApprovalDecision,
    ) -> AdapterResult<()> {
        Err(AdapterError::Unsupported(
            "custom adapter does not support approvals".into(),
        ))
    }

    async fn next_event(&mut self) -> Option<SessionEvent> {
        if let Some(ev) = self.pending_events.pop_front() {
            return Some(ev);
        }
        match self.event_rx.recv().await {
            Some(ev) => {
                if matches!(ev, SessionEvent::TurnCompleted { .. }) {
                    self.cancel_tx = None;
                }
                Some(ev)
            }
            None => None,
        }
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn shutdown(&mut self) -> AdapterResult<()> {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
        Ok(())
    }
}

async fn run_turn(
    rendered: String,
    cwd: PathBuf,
    prompt: String,
    external_id: Arc<std::sync::Mutex<Option<String>>>,
    alive: Arc<AtomicBool>,
    event_tx: mpsc::UnboundedSender<SessionEvent>,
    mut cancel_rx: oneshot::Receiver<()>,
) {
    let send = |ev: SessionEvent| {
        let _ = event_tx.send(ev);
    };
    if !alive.load(Ordering::SeqCst) {
        return;
    }

    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(&rendered);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(&rendered);
        c
    };
    cmd.current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("AGENTBRIDGE_PROMPT", &prompt)
        .env("AGENTBRIDGE_CWD", &cwd);

    if let Some(rid) = external_id.lock().unwrap().clone() {
        cmd.env("AGENTBRIDGE_RESUME_ID", rid);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            send(SessionEvent::TurnCompleted {
                turn_id: None,
                status: "failed".into(),
                error: Some(format!("failed to spawn custom command: {e}")),
            });
            return;
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    // Collect stderr in the background (bounded).
    let stderr_tail = Arc::new(std::sync::Mutex::new(String::new()));
    if let Some(stderr) = stderr {
        let tail = stderr_tail.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut t = tail.lock().unwrap();
                if !t.is_empty() {
                    t.push('\n');
                }
                t.push_str(&line);
                if t.len() > 4000 {
                    let cut = t.len() - 4000;
                    let mut i = cut;
                    while i < t.len() && !t.is_char_boundary(i) {
                        i += 1;
                    }
                    t.drain(..i);
                }
            }
        });
    }

    let mut done_status: Option<String> = None;
    let mut done_error: Option<String> = None;

    if let Some(stdout) = stdout {
        let mut lines = BufReader::new(stdout).lines();
        let mut interrupted = false;
        let mut line_open = false;
        loop {
            tokio::select! {
                _ = &mut cancel_rx => {
                    let _ = child.start_kill();
                    interrupted = true;
                    break;
                }
                line = lines.next_line() => {
                    match line {
                        Ok(Some(line)) => {
                            handle_stdout_line(
                                &line,
                                &external_id,
                                &event_tx,
                                &mut done_status,
                                &mut done_error,
                                &mut line_open,
                            );
                        }
                        Ok(None) => break,
                        Err(_) => break,
                    }
                }
            }
        }
        let _ = child.wait().await;
        if interrupted {
            send(SessionEvent::TurnCompleted {
                turn_id: None,
                status: "interrupted".into(),
                error: None,
            });
            return;
        }
    }

    let exit_code = child.wait().await.ok().and_then(|s| s.code());
    let status = match done_status {
        Some(s) => s,
        None => {
            if exit_code.unwrap_or(1) == 0 {
                "completed".to_string()
            } else {
                "failed".to_string()
            }
        }
    };
    let mut error = done_error;
    if status == "failed" && error.is_none() {
        let tail = stderr_tail.lock().unwrap().clone();
        error = Some(if tail.is_empty() {
            format!("custom command exited with code {}", exit_code.unwrap_or(-1))
        } else {
            tail
        });
    }
    send(SessionEvent::TurnCompleted {
        turn_id: None,
        status,
        error,
    });
}

fn handle_stdout_line(
    line: &str,
    external_id: &Arc<std::sync::Mutex<Option<String>>>,
    event_tx: &mpsc::UnboundedSender<SessionEvent>,
    done_status: &mut Option<String>,
    done_error: &mut Option<String>,
    line_open: &mut bool,
) {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.trim_start().starts_with('{') {
        if let Ok(v) = serde_json::from_str::<Value>(trimmed.trim()) {
            if let Some(ty) = v.get("type").and_then(|t| t.as_str()) {
                match ty {
                    "session_id" => {
                        if let Some(id) = v.get("id").and_then(|i| i.as_str()) {
                            *external_id.lock().unwrap() = Some(id.to_string());
                        }
                    }
                    "text" => {
                        if let Some(t) = v.get("text").and_then(|t| t.as_str()) {
                            *line_open = !t.ends_with('\n');
                            let _ = event_tx.send(SessionEvent::AgentMessageDelta { text: t.to_string() });
                        }
                    }
                    "message" => {
                        if let Some(t) = v.get("text").and_then(|t| t.as_str()) {
                            *line_open = false;
                            let _ = event_tx.send(SessionEvent::AgentMessage { text: t.to_string() });
                        }
                    }
                    "tool_call" => {
                        let _ = event_tx.send(SessionEvent::ToolCall {
                            tool_call_id: v.get("id").and_then(|x| x.as_str()).unwrap_or("tool").to_string(),
                            name: v
                                .get("name")
                                .and_then(|x| x.as_str())
                                .unwrap_or("tool")
                                .to_string(),
                            kind: parse_tool_kind(v.get("kind").and_then(|x| x.as_str())),
                            title: v
                                .get("title")
                                .and_then(|x| x.as_str())
                                .unwrap_or("tool call")
                                .to_string(),
                            detail: v.get("detail").and_then(|x| x.as_str()).map(String::from),
                            status: ToolStatus::InProgress,
                        });
                    }
                    "tool_result" => {
                        let status = match v.get("status").and_then(|x| x.as_str()).unwrap_or("completed") {
                            "failed" => ToolStatus::Failed,
                            "pending" => ToolStatus::Pending,
                            "in_progress" => ToolStatus::InProgress,
                            _ => ToolStatus::Completed,
                        };
                        let _ = event_tx.send(SessionEvent::ToolCallUpdate {
                            tool_call_id: v.get("id").and_then(|x| x.as_str()).unwrap_or("tool").to_string(),
                            status,
                            output: v.get("output").and_then(|x| x.as_str()).map(String::from),
                            exit_code: v.get("exit_code").and_then(|x| x.as_i64()),
                        });
                    }
                    "error" => {
                        let _ = event_tx.send(SessionEvent::Error {
                            message: v
                                .get("message")
                                .and_then(|x| x.as_str())
                                .unwrap_or("agent error")
                                .to_string(),
                        });
                    }
                    "done" => {
                        *done_status = Some(
                            v.get("status")
                                .and_then(|x| x.as_str())
                                .unwrap_or("completed")
                                .to_string(),
                        );
                        *done_error = v.get("error").and_then(|x| x.as_str()).map(String::from);
                    }
                    _ => {}
                }
                return;
            }
        }
    }
    // Plain text line → streamed assistant delta on its own line.
    if *line_open {
        let _ = event_tx.send(SessionEvent::AgentMessageDelta {
            text: "\n".to_string(),
        });
        *line_open = false;
    }
    let _ = event_tx.send(SessionEvent::AgentMessageDelta {
        text: format!("{trimmed}\n"),
    });
}

fn parse_tool_kind(kind: Option<&str>) -> ToolKind {
    match kind {
        Some("command") => ToolKind::Command,
        Some("file_edit") => ToolKind::FileEdit,
        Some("file_read") => ToolKind::FileRead,
        Some("search") => ToolKind::Search,
        Some("web") => ToolKind::Web,
        Some("mcp") => ToolKind::Mcp,
        _ => ToolKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const FAKE_AGENT: &str = r#"
import os, sys, json

prompt = os.environ.get("AGENTBRIDGE_PROMPT", "")
resume = os.environ.get("AGENTBRIDGE_RESUME_ID", "")
print(json.dumps({"type": "session_id", "id": "cust-sess-1"}), flush=True)
if "interrupt" in prompt:
    print(json.dumps({"type": "text", "text": "working..."}), flush=True)
    import time
    time.sleep(30)
    sys.exit(0)
print(json.dumps({"type": "text", "text": "echo: " + prompt}), flush=True)
print(json.dumps({"type": "tool_call", "id": "t1", "name": "grep", "title": "search", "kind": "search"}), flush=True)
print(json.dumps({"type": "tool_result", "id": "t1", "status": "completed", "output": "found 2"}), flush=True)
print("plain line output", flush=True)
print(json.dumps({"type": "done", "status": "completed"}), flush=True)
"#;

    fn spawn_fake() -> std::path::PathBuf {
        // Written once per test process: re-writing while another test forks would
        // expose the script's write fd to the child and cause ETXTBSY on exec.
        static FAKE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        FAKE.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("ab-custom-fake-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("fake_custom.py");
            std::fs::write(&path, FAKE_AGENT).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        })
        .clone()
    }

    #[tokio::test]
    async fn custom_adapter_streams_and_resumes() {
        let fake = spawn_fake();
        let template = format!("python3 {} {{prompt}}", fake.display());
        let adapter = CustomAdapter::new("fake", template);
        assert_eq!(adapter.kind(), "custom:fake");
        let probe = adapter.probe().await;
        assert!(probe.available);

        let mut sess = adapter
            .open(OpenRequest {
                cwd: std::env::temp_dir(),
                model: None,
                resume: None,
            })
            .await
            .unwrap();

        sess.send("hello".into()).await.unwrap();
        let mut text = String::new();
        let mut tool = None;
        let mut tool_result = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let ev = tokio::time::timeout_at(deadline, sess.next_event())
                .await
                .unwrap()
                .unwrap();
            match ev {
                SessionEvent::TurnStarted { .. } => {}
                SessionEvent::AgentMessageDelta { text: t } => text.push_str(&t),
                SessionEvent::ToolCall { title, kind, .. } => tool = Some((title, kind)),
                SessionEvent::ToolCallUpdate { output, .. } => tool_result = output,
                SessionEvent::TurnCompleted { status, .. } => {
                    assert_eq!(status, "completed");
                    break;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(text, "echo: hello\nplain line output\n");
        assert_eq!(tool, Some(("search".to_string(), ToolKind::Search)));
        assert_eq!(tool_result.as_deref(), Some("found 2"));
        assert_eq!(sess.external_id().as_deref(), Some("cust-sess-1"));
        assert!(sess.is_alive());

        // interrupt a long running turn
        sess.send("please interrupt".into()).await.unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(5), sess.next_event())
            .await
            .unwrap();
        sess.interrupt().await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let ev = tokio::time::timeout_at(deadline, sess.next_event())
                .await
                .unwrap()
                .unwrap();
            if let SessionEvent::TurnCompleted { status, .. } = ev {
                assert_eq!(status, "interrupted");
                break;
            }
        }
        sess.shutdown().await.unwrap();
    }

    #[test]
    fn render_command_does_not_expand_placeholders_inside_substituted_values() {
        let prompt = "print {cwd}, {resume_id}, {prompt} and don't break";
        let cwd = "/tmp/work {resume_id} {prompt}";
        let resume_id = "sess-1";
        let rendered = render_command_template(
            "agent {prompt} --cwd {cwd} --resume {resume_id}",
            prompt,
            cwd,
            resume_id,
        );
        let expected = format!(
            "agent {} --cwd {} --resume {}",
            shell_quote(prompt),
            shell_quote(cwd),
            shell_quote(resume_id)
        );
        assert_eq!(rendered, expected);
        assert!(rendered.contains("{cwd}"));
        assert!(rendered.contains("{resume_id}"));
        assert!(rendered.contains("{prompt}"));
    }
}
