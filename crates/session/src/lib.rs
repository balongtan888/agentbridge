//! Session Manager.
//!
//! Every live session is owned by an independent supervisor task that owns the
//! `AgentSession` (agent subprocess). It survives client disconnects: WebSocket
//! clients only subscribe to the broadcast channels and replay persisted events.
//!
//! Responsibilities:
//! * create / resume / stop / delete sessions (persisted in SQLite),
//! * assign a monotonic `seq` to every event, persist and fan it out,
//! * track session status (`idle`, `running`, `waiting_approval`, `stopped`, `error`),
//! * route user commands (send, interrupt, approval decision) to the agent,
//! * record token/cost usage,
//! * auto-resume a stopped session via the agent-native session id.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use agentbridge_agent_adapter::{AdapterRegistry, AgentSession, OpenRequest};
use agentbridge_protocol::*;
use agentbridge_storage::{now_iso, SessionRow, StorageError, Store};
use tokio::sync::{broadcast, mpsc, RwLock};

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("session not found: {0}")]
    NotFound(String),
    #[error("unknown agent adapter: {0}")]
    AdapterNotFound(String),
    #[error("agent error: {0}")]
    Agent(String),
    #[error("invalid working directory: {0}")]
    InvalidCwd(String),
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
}

pub enum SupervisorCmd {
    Send {
        text: String,
    },
    Interrupt,
    Approval {
        request_id: String,
        decision: ApprovalDecision,
        by_device: Option<String>,
    },
    Stop,
}

struct Inner {
    store: Arc<Store>,
    adapters: Arc<AdapterRegistry>,
    live: RwLock<HashMap<String, mpsc::Sender<SupervisorCmd>>>,
    event_tx: broadcast::Sender<EventEnvelope>,
    session_tx: broadcast::Sender<SessionView>,
}

#[derive(Clone)]
pub struct SessionManager {
    inner: Arc<Inner>,
}

impl SessionManager {
    pub fn new(store: Arc<Store>, adapters: Arc<AdapterRegistry>) -> Self {
        let (event_tx, _) = broadcast::channel(4096);
        let (session_tx, _) = broadcast::channel(512);
        Self {
            inner: Arc::new(Inner {
                store,
                adapters,
                live: RwLock::new(HashMap::new()),
                event_tx,
                session_tx,
            }),
        }
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<EventEnvelope> {
        self.inner.event_tx.subscribe()
    }

    pub fn subscribe_sessions(&self) -> broadcast::Receiver<SessionView> {
        self.inner.session_tx.subscribe()
    }

    pub async fn is_live(&self, id: &str) -> bool {
        self.inner.live.read().await.contains_key(id)
    }

    /// Called once at startup: sessions that were active before the daemon
    /// stopped have no live process anymore → mark them `stopped` (they remain
    /// resumable through their agent-native session id).
    pub async fn recover_stale(&self) -> Result<usize, SessionError> {
        let rows = self.inner.store.list_sessions().await?;
        let mut count = 0;
        for mut row in rows {
            if row.status.is_active() {
                row.status = SessionStatus::Stopped;
                row.error = None;
                row.updated_at = now_iso();
                self.inner.store.save_session(&row).await?;
                count += 1;
            }
        }
        Ok(count)
    }

    pub async fn list_sessions(&self) -> Result<Vec<SessionView>, SessionError> {
        let rows = self.inner.store.list_sessions().await?;
        let live = self.inner.live.read().await;
        Ok(rows.iter().map(|r| r.to_view(live.contains_key(&r.id))).collect())
    }

    pub async fn list_sessions_filtered(
        &self,
        query: Option<&str>,
        status: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<SessionView>, SessionError> {
        let rows = self
            .inner
            .store
            .list_sessions_filtered(query, status, limit)
            .await?;
        let live = self.inner.live.read().await;
        Ok(rows.iter().map(|r| r.to_view(live.contains_key(&r.id))).collect())
    }

    pub async fn get_session(&self, id: &str) -> Result<SessionView, SessionError> {
        let row = self
            .inner
            .store
            .get_session(id)
            .await?
            .ok_or_else(|| SessionError::NotFound(id.to_string()))?;
        let live = self.inner.live.read().await.contains_key(id);
        Ok(row.to_view(live))
    }

    pub async fn create_session(&self, req: CreateSessionRequest) -> Result<SessionView, SessionError> {
        let adapter = self
            .inner
            .adapters
            .get(&req.agent)
            .ok_or_else(|| SessionError::AdapterNotFound(req.agent.clone()))?;

        let cwd = req
            .cwd
            .clone()
            .ok_or_else(|| SessionError::InvalidCwd("cwd is required".into()))?;
        let cwd_path = PathBuf::from(&cwd);
        let meta = tokio::fs::metadata(&cwd_path)
            .await
            .map_err(|e| SessionError::InvalidCwd(format!("{cwd}: {e}")))?;
        if !meta.is_dir() {
            return Err(SessionError::InvalidCwd(format!("{cwd} is not a directory")));
        }
        let cwd = tokio::fs::canonicalize(&cwd_path)
            .await
            .map_err(|e| SessionError::InvalidCwd(format!("{cwd}: {e}")))?
            .to_string_lossy()
            .to_string();

        let now = now_iso();
        let dir_name = PathBuf::from(&cwd)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| cwd.clone());
        let title = req
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| format!("{} · {}", adapter.name(), dir_name));

        let mut row = SessionRow {
            id: uuid::Uuid::new_v4().to_string(),
            title,
            agent: adapter.kind().to_string(),
            agent_name: adapter.name().to_string(),
            cwd: cwd.clone(),
            project_id: req.project_id.clone(),
            model: req.model.clone().filter(|m| !m.is_empty()),
            status: SessionStatus::Starting,
            external_id: None,
            last_seq: 0,
            error: None,
            created_at: now.clone(),
            updated_at: now,
        };
        self.inner.store.insert_session(&row).await?;

        let agent = match adapter
            .open(OpenRequest {
                cwd: PathBuf::from(&cwd),
                model: row.model.clone(),
                resume: None,
            })
            .await
        {
            Ok(a) => a,
            Err(e) => {
                row.status = SessionStatus::Error;
                row.error = Some(e.to_string());
                row.updated_at = now_iso();
                let _ = self.inner.store.save_session(&row).await;
                let _ = self.inner.session_tx.send(row.to_view(false));
                return Err(SessionError::Agent(e.to_string()));
            }
        };

        self.attach_supervisor(row.clone(), agent, None).await;
        self.get_session(&row.id).await
    }

    /// Ensure a live agent process exists for the session, resuming through the
    /// agent-native session id when available.
    pub async fn ensure_live(&self, id: &str) -> Result<(), SessionError> {
        if self.inner.live.read().await.contains_key(id) {
            return Ok(());
        }
        let row = self
            .inner
            .store
            .get_session(id)
            .await?
            .ok_or_else(|| SessionError::NotFound(id.to_string()))?;
        let adapter = self
            .inner
            .adapters
            .get(&row.agent)
            .ok_or_else(|| SessionError::AdapterNotFound(row.agent.clone()))?;

        let resume = if adapter.capabilities().resume {
            row.external_id.clone()
        } else {
            None
        };
        let mut notice = None;
        let agent = match adapter
            .open(OpenRequest {
                cwd: PathBuf::from(&row.cwd),
                model: row.model.clone(),
                resume: resume.clone(),
            })
            .await
        {
            Ok(a) => a,
            Err(e) => {
                // Update status to error for visibility.
                if let Ok(mut guard) = self.status_writer(id).await {
                    guard
                        .apply_status(SessionStatus::Error, Some(e.to_string()))
                        .await;
                }
                return Err(SessionError::Agent(e.to_string()));
            }
        };
        if row.external_id.is_some() && resume.is_none() {
            notice = Some(format!(
                "{} does not support resuming; started a new agent session",
                adapter.name()
            ));
        }

        self.attach_supervisor(row, agent, notice).await;
        Ok(())
    }

    async fn attach_supervisor(&self, row: SessionRow, agent: Box<dyn AgentSession>, notice: Option<String>) {
        let (cmd_tx, cmd_rx) = mpsc::channel::<SupervisorCmd>(64);
        let session_id = row.id.clone();
        self.inner.live.write().await.insert(session_id.clone(), cmd_tx);
        let inner = self.inner.clone();
        tokio::spawn(async move {
            tracing::debug!(target: "agentbridge::session", "supervisor started for {session_id}");
            run_supervisor(inner.clone(), session_id.clone(), row, agent, cmd_rx, notice).await;
            inner.live.write().await.remove(&session_id);
            tracing::debug!(target: "agentbridge::session", "supervisor finished for {session_id}");
        });
    }

    async fn status_writer(&self, id: &str) -> Result<StatusWriter, SessionError> {
        let row = self
            .inner
            .store
            .get_session(id)
            .await?
            .ok_or_else(|| SessionError::NotFound(id.to_string()))?;
        Ok(StatusWriter {
            inner: self.inner.clone(),
            row,
        })
    }

    pub async fn send_message(&self, id: &str, text: &str) -> Result<(), SessionError> {
        if text.trim().is_empty() {
            return Err(SessionError::Invalid("message text is empty".into()));
        }
        // Session must exist before we try to resume it (ensures `NotFound` for bad ids).
        let _ = self.get_session(id).await?;
        self.ensure_live(id).await?;
        let tx = self
            .inner
            .live
            .read()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| SessionError::Agent("session supervisor is not running".into()))?;
        tx.send(SupervisorCmd::Send {
            text: text.to_string(),
        })
        .await
        .map_err(|_| SessionError::Agent("session supervisor stopped".into()))
    }

    pub async fn interrupt(&self, id: &str) -> Result<(), SessionError> {
        let tx = self.live_tx(id).await?;
        tx.send(SupervisorCmd::Interrupt)
            .await
            .map_err(|_| SessionError::Agent("session supervisor stopped".into()))
    }

    pub async fn respond_approval(
        &self,
        id: &str,
        request_id: &str,
        decision: ApprovalDecision,
        by_device: Option<String>,
    ) -> Result<(), SessionError> {
        let tx = self.live_tx(id).await?;
        tx.send(SupervisorCmd::Approval {
            request_id: request_id.to_string(),
            decision,
            by_device,
        })
        .await
        .map_err(|_| SessionError::Agent("session supervisor stopped".into()))
    }

    async fn live_tx(&self, id: &str) -> Result<mpsc::Sender<SupervisorCmd>, SessionError> {
        let _ = self.get_session(id).await?;
        self.inner
            .live
            .read()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| SessionError::Invalid("session is not running".into()))
    }

    /// Stop the agent process (session stays in history and can be resumed later).
    pub async fn stop_session(&self, id: &str) -> Result<SessionView, SessionError> {
        let _ = self.get_session(id).await?;
        let tx = self.inner.live.read().await.get(id).cloned();
        if let Some(tx) = tx {
            let _ = tx.send(SupervisorCmd::Stop).await;
            // Wait briefly for the supervisor to clean up.
            for _ in 0..100 {
                if !self.inner.live.read().await.contains_key(id) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        // Make sure persisted status is stopped even if the process had already exited.
        if let Some(row) = self.inner.store.get_session(id).await? {
            if row.status != SessionStatus::Stopped {
                let mut writer = StatusWriter {
                    inner: self.inner.clone(),
                    row,
                };
                writer.apply_status(SessionStatus::Stopped, None).await;
            }
        }
        self.get_session(id).await
    }

    pub async fn delete_session(&self, id: &str) -> Result<(), SessionError> {
        let _ = self.stop_session(id).await?;
        let deleted = self.inner.store.delete_session(id).await?;
        if !deleted {
            return Err(SessionError::NotFound(id.to_string()));
        }
        Ok(())
    }

    pub async fn list_events(&self, id: &str, since_seq: u64, limit: u32) -> Result<EventPage, SessionError> {
        let row = self
            .inner
            .store
            .get_session(id)
            .await?
            .ok_or_else(|| SessionError::NotFound(id.to_string()))?;
        let limit = limit.clamp(1, 2000);
        let events = self.inner.store.list_events(id, since_seq, limit).await?;
        Ok(EventPage {
            session_id: id.to_string(),
            events,
            last_seq: row.last_seq,
        })
    }
}

// ---------------------------------------------------------------------------
// Supervisor
// ---------------------------------------------------------------------------

struct StatusWriter {
    inner: Arc<Inner>,
    row: SessionRow,
}

impl StatusWriter {
    /// Append an event and advance the row sequence without broadcasting yet.
    /// Lets a multi-event transition (TurnCompleted + StatusChanged) be
    /// persisted and reflected on the session row before subscribers can see
    /// the first event.
    async fn persist_event(&mut self, event: SessionEvent) -> Option<EventEnvelope> {
        let Some(next_seq) = self.row.last_seq.checked_add(1) else {
            tracing::error!(target: "agentbridge::session", "event sequence exhausted for session {}", self.row.id);
            return None;
        };
        let ts = now_iso();
        let env = EventEnvelope {
            session_id: self.row.id.clone(),
            seq: next_seq,
            ts: ts.clone(),
            event,
        };
        if let Err(e) = self.inner.store.append_event(&env).await {
            tracing::error!(target: "agentbridge::session", "failed to persist event: {e}");
            return None;
        }
        self.row.last_seq = next_seq;
        self.row.updated_at = ts;
        Some(env)
    }

    async fn publish(&mut self, event: SessionEvent) -> Option<EventEnvelope> {
        let env = self.persist_event(event).await?;
        let _ = self.inner.event_tx.send(env.clone());
        Some(env)
    }

    /// Change status: persist, emit a StatusChanged event and broadcast the session view.
    async fn apply_status(&mut self, status: SessionStatus, error: Option<String>) {
        if self.row.status == status && self.row.error == error {
            return;
        }
        self.row.status = status;
        self.row.error = error;
        // Persist the status-change event before exposing the new status on
        // the session row. Saving first let readers observe the terminal
        // status and subscribe before the matching event existed (empty
        // initial snapshot), racing supervisors and device polls.
        let _ = self.publish(SessionEvent::StatusChanged { status }).await;
        let _ = self.inner.store.save_session(&self.row).await;
        let _ = self.inner.session_tx.send(self.row.to_view(true));
    }

    async fn sync_external_id(&mut self, external_id: Option<String>, live: bool) {
        if external_id.is_some() && self.row.external_id != external_id {
            self.row.external_id = external_id;
            let _ = self.inner.store.save_session(&self.row).await;
            let _ = self.inner.session_tx.send(self.row.to_view(live));
        }
    }
}

async fn run_supervisor(
    inner: Arc<Inner>,
    session_id: String,
    row: SessionRow,
    mut agent: Box<dyn AgentSession>,
    mut cmd_rx: mpsc::Receiver<SupervisorCmd>,
    notice: Option<String>,
) {
    let mut writer = StatusWriter {
        inner: inner.clone(),
        row,
    };
    writer.sync_external_id(agent.external_id(), true).await;
    writer.apply_status(SessionStatus::Idle, None).await;
    if let Some(message) = notice {
        writer.publish(SessionEvent::Notice { message }).await;
    }

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(SupervisorCmd::Send { text }) => {
                        writer.publish(SessionEvent::UserMessage { text: text.clone() }).await;
                        writer.apply_status(SessionStatus::Running, None).await;
                        if let Err(e) = agent.send(text).await {
                            writer.publish(SessionEvent::Error { message: format!("failed to send prompt: {e}") }).await;
                            writer.apply_status(SessionStatus::Idle, None).await;
                        }
                    }
                    Some(SupervisorCmd::Interrupt) => {
                        if let Err(e) = agent.interrupt().await {
                            writer.publish(SessionEvent::Error { message: format!("interrupt failed: {e}") }).await;
                        }
                    }
                    Some(SupervisorCmd::Approval { request_id, decision, by_device }) => {
                        match agent.respond_approval(&request_id, decision).await {
                            Ok(()) => {
                                writer.publish(SessionEvent::ApprovalResolved { request_id, decision, by_device }).await;
                                if writer.row.status == SessionStatus::WaitingApproval {
                                    writer.apply_status(SessionStatus::Running, None).await;
                                }
                            }
                            Err(e) => {
                                writer.publish(SessionEvent::Error { message: format!("approval failed: {e}") }).await;
                            }
                        }
                    }
                    Some(SupervisorCmd::Stop) | None => {
                        let _ = agent.shutdown().await;
                        writer.apply_status(SessionStatus::Stopped, None).await;
                        break;
                    }
                }
            }
            ev = agent.next_event() => {
                match ev {
                    Some(ev) => {
                        writer.sync_external_id(agent.external_id(), true).await;
                        match &ev {
                            SessionEvent::ApprovalRequest { .. } => {
                                writer.publish(ev).await;
                                writer.apply_status(SessionStatus::WaitingApproval, None).await;
                            }
                            SessionEvent::TurnCompleted { .. } => {
                                if writer.row.status != SessionStatus::Idle
                                    || writer.row.error.is_some()
                                {
                                    // Persist both events and the idle row before
                                    // broadcasting TurnCompleted. Otherwise a
                                    // client that reads the session immediately
                                    // on TurnCompleted can still see `running`
                                    // until the following StatusChanged lands.
                                    // If persistence fails, do not advance the
                                    // cursor or broadcast an unpersisted event.
                                    if let Some(turn_env) = writer.persist_event(ev).await {
                                        writer.row.status = SessionStatus::Idle;
                                        writer.row.error = None;
                                        let status_env = writer
                                            .persist_event(SessionEvent::StatusChanged {
                                                status: SessionStatus::Idle,
                                            })
                                            .await;
                                        let _ = writer.inner.store.save_session(&writer.row).await;
                                        let _ = writer.inner.event_tx.send(turn_env);
                                        if let Some(status_env) = status_env {
                                            let _ = writer.inner.event_tx.send(status_env);
                                        }
                                        let _ = writer
                                            .inner
                                            .session_tx
                                            .send(writer.row.to_view(true));
                                    }
                                } else {
                                    writer.publish(ev).await;
                                }
                            }
                            SessionEvent::Usage { input_tokens, output_tokens, cost_usd, .. } => {
                                let (i, o, c) = (input_tokens.unwrap_or(0), output_tokens.unwrap_or(0), cost_usd.unwrap_or(0.0));
                                if i > 0 || o > 0 || c > 0.0 {
                                    let ts = now_iso();
                                    let _ = inner.store.add_usage(&ts, &writer.row.agent, writer.row.model.as_deref(), i, o, c).await;
                                    let _ = inner.session_tx.send(writer.row.to_view(true));
                                }
                                writer.publish(ev).await;
                            }
                            _ => {
                                writer.publish(ev).await;
                            }
                        }
                    }
                    None => {
                        // Agent process ended on its own.
                        if writer.row.status != SessionStatus::Stopped {
                            writer.publish(SessionEvent::Notice { message: "agent process exited".into() }).await;
                            writer.apply_status(SessionStatus::Stopped, None).await;
                        }
                        break;
                    }
                }
            }
        }
    }

    tracing::debug!(target: "agentbridge::session", "supervisor exiting for {session_id}");
    inner.live.write().await.remove(&session_id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn test_row(id: &str, last_seq: u64) -> SessionRow {
        SessionRow {
            id: id.into(),
            title: "t".into(),
            agent: "codex".into(),
            agent_name: "Codex".into(),
            cwd: "/tmp".into(),
            project_id: None,
            model: None,
            status: SessionStatus::Idle,
            external_id: None,
            last_seq,
            error: None,
            created_at: now_iso(),
            updated_at: now_iso(),
        }
    }

    #[tokio::test]
    async fn failed_event_persistence_keeps_cursor_unchanged_and_is_not_broadcast() {
        let store = Arc::new(Store::open_in_memory().await.unwrap());
        let row = test_row("s-overflow", i64::MAX as u64);
        store.insert_session(&row).await.unwrap();
        let (event_tx, mut event_rx) = broadcast::channel(16);
        let (session_tx, _) = broadcast::channel(16);
        let inner = Arc::new(Inner {
            store: store.clone(),
            adapters: Arc::new(AdapterRegistry::new()),
            live: RwLock::new(HashMap::new()),
            event_tx,
            session_tx,
        });
        let mut writer = StatusWriter { inner, row };

        let persisted = writer
            .publish(SessionEvent::UserMessage { text: "hello".into() })
            .await;
        assert!(persisted.is_none(), "overflowing seq must not be persisted");
        assert_eq!(writer.row.last_seq, i64::MAX as u64);
        assert!(store.list_events("s-overflow", 0, 10).await.unwrap().is_empty());
        assert!(event_rx.try_recv().is_err(), "failed event must not be broadcast");
    }
}
