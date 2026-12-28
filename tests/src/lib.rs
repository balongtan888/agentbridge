//! Shared harness for AgentBridge end-to-end tests.
//!
//! Spins up the real `Core` + Axum `Router` on an ephemeral loopback port with
//! a temporary data directory and workspace, using fixture agent CLIs that
//! speak the real protocols (Codex app-server JSON-RPC, Claude stream-json,
//! ACP JSON-RPC, and the custom-adapter JSONL mini protocol).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agentbridge_api::{build_router, spawn_event_pump, AppState, SharedState};
use agentbridge_core::{Config, Core, CustomAgentConfig};
use agentbridge_protocol::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub const RECV_TIMEOUT: Duration = Duration::from_secs(20);

/// Directory holding the fake agent CLIs shipped with the test suite.
pub fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

pub fn fixture(name: &str) -> String {
    fixtures_dir().join(name).to_string_lossy().to_string()
}

/// Options for [`TestServer::start`].
#[derive(Debug, Clone)]
pub struct TestOptions {
    pub codex_bin: Option<String>,
    pub claude_bin: Option<String>,
    pub opencode_bin: Option<String>,
    pub custom_agents: Vec<CustomAgentConfig>,
    pub web_dir: Option<PathBuf>,
    pub public_url: Option<String>,
    pub rate_limit: bool,
}

impl Default for TestOptions {
    fn default() -> Self {
        Self {
            codex_bin: Some(fixture("fake_codex.py")),
            claude_bin: Some(fixture("fake_claude.py")),
            opencode_bin: Some(fixture("fake_acp.py")),
            custom_agents: vec![CustomAgentConfig {
                name: "fake".into(),
                template: format!("python3 {} {{prompt}}", fixture("fake_agent.py")),
            }],
            web_dir: None,
            public_url: None,
            rate_limit: false,
        }
    }
}

pub struct TestServer {
    pub state: SharedState,
    pub addr: SocketAddr,
    pub base: String,
    pub data_dir: TempDir,
    pub workspace: TempDir,
    pub http: reqwest::Client,
}

impl TestServer {
    pub async fn start(opts: TestOptions) -> Self {
        let data_dir = tempfile::tempdir().expect("data dir");
        let workspace = tempfile::tempdir().expect("workspace");
        Self::start_with(data_dir, workspace, opts).await
    }

    /// Start a fresh server reusing the same data dir / workspace (for restart tests).
    pub async fn start_with(data_dir: TempDir, workspace: TempDir, opts: TestOptions) -> Self {
        let mut cfg = Config::for_data_dir(data_dir.path());
        cfg.workspace_roots = vec![workspace.path().to_path_buf()];
        cfg.codex_bin = opts
            .codex_bin
            .clone()
            .unwrap_or_else(|| "/nonexistent/codex".into());
        cfg.claude_bin = opts
            .claude_bin
            .clone()
            .unwrap_or_else(|| "/nonexistent/claude".into());
        cfg.opencode_bin = opts
            .opencode_bin
            .clone()
            .unwrap_or_else(|| "/nonexistent/opencode".into());
        cfg.gemini_bin = "/nonexistent/gemini".into();
        cfg.qwen_bin = "/nonexistent/qwen".into();
        cfg.custom_agents = opts.custom_agents.clone();
        cfg.web_dir = opts.web_dir.clone();
        cfg.public_url = opts.public_url.clone();
        cfg.rate_limit = opts.rate_limit;

        let core = Core::init(cfg).await.expect("core init");
        let state = AppState::new(core);
        spawn_event_pump(state.clone());
        let app = build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .expect("http client");
        TestServer {
            state,
            addr,
            base: format!("http://{addr}"),
            data_dir,
            workspace,
            http,
        }
    }

    /// Create a pairing code directly through the core and pair a device over HTTP.
    pub async fn pair(&self, device_name: &str) -> PairResponse {
        let pairing = self.state.core.create_pairing().await.expect("create pairing");
        let resp = self
            .http
            .post(format!("{}/api/v1/pair", self.base))
            .json(&PairRequest {
                code: pairing.code.clone(),
                device_name: device_name.into(),
                device_kind: Some("web".into()),
            })
            .send()
            .await
            .expect("pair request");
        assert_eq!(
            resp.status(),
            200,
            "pairing failed: {}",
            resp.text().await.unwrap_or_default()
        );
        resp.json::<PairResponse>().await.expect("pair response")
    }

    pub async fn connect_ws(&self, token: &str) -> Ws {
        Ws::connect(self.addr, token).await
    }

    /// Authenticated JSON GET returning (status, value).
    pub async fn get(&self, token: &str, path: &str) -> (u16, Value) {
        let resp = self
            .http
            .get(format!("{}{}", self.base, path))
            .bearer_auth(token)
            .send()
            .await
            .expect("GET");
        let status = resp.status().as_u16();
        let value = resp.json::<Value>().await.unwrap_or(Value::Null);
        (status, value)
    }

    pub async fn post(&self, token: &str, path: &str, body: Value) -> (u16, Value) {
        let resp = self
            .http
            .post(format!("{}{}", self.base, path))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .expect("POST");
        let status = resp.status().as_u16();
        let value = resp.json::<Value>().await.unwrap_or(Value::Null);
        (status, value)
    }
}

pub type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Minimal WebSocket test client speaking the AgentBridge protocol.
pub struct Ws {
    pub stream: WsStream,
    next_id: u32,
    /// Every message received so far except those already consumed.
    pub inbox: Vec<ServerMessage>,
}

impl Ws {
    pub async fn connect(addr: SocketAddr, token: &str) -> Self {
        let url = format!("ws://{addr}/ws?token={token}");
        let (stream, _resp) = tokio_tungstenite::connect_async(url).await.expect("ws connect");
        Ws {
            stream,
            next_id: 1,
            inbox: Vec::new(),
        }
    }

    pub async fn connect_url(url: &str) -> Self {
        let (stream, _resp) = tokio_tungstenite::connect_async(url).await.expect("ws connect");
        Ws {
            stream,
            next_id: 1,
            inbox: Vec::new(),
        }
    }

    /// Read the next protocol message (panics on timeout / non-text frame).
    pub async fn recv(&mut self) -> ServerMessage {
        loop {
            let msg = tokio::time::timeout(RECV_TIMEOUT, self.stream.next())
                .await
                .expect("timed out waiting for ws message")
                .expect("ws stream ended")
                .expect("ws error");
            match msg {
                WsMessage::Text(text) => {
                    return serde_json::from_str::<ServerMessage>(text.as_str())
                        .unwrap_or_else(|e| panic!("invalid ServerMessage `{text}`: {e}"));
                }
                WsMessage::Close(frame) => panic!("ws closed unexpectedly: {frame:?}"),
                _ => continue,
            }
        }
    }

    pub async fn recv_hello(&mut self) -> (DeviceView, ServerInfo) {
        match self.recv().await {
            ServerMessage::Hello { device, server } => (device, server),
            other => panic!("expected hello, got {other:?}"),
        }
    }

    pub async fn send(&mut self, value: &Value) {
        self.stream
            .send(WsMessage::Text(serde_json::to_string(value).unwrap().into()))
            .await
            .expect("ws send");
    }

    pub async fn send_client(&mut self, msg: &ClientMessage) {
        self.send(&serde_json::to_value(msg).unwrap()).await;
    }

    /// Send a request and return its id.
    pub async fn request(&mut self, method: &str, params: Value) -> String {
        let id = format!("r{}", self.next_id);
        self.next_id += 1;
        self.send(&json!({"type": "request", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    /// Read messages until the `Response` matching `id` arrives; non-response messages are pushed to `inbox`.
    pub async fn wait_response(&mut self, id: &str) -> (bool, Value, Option<String>) {
        loop {
            match self.recv().await {
                ServerMessage::Response {
                    id: rid,
                    ok,
                    result,
                    error,
                } => {
                    if rid == id {
                        return (ok, result.unwrap_or(Value::Null), error);
                    }
                    panic!("unexpected response id {rid} (waiting for {id})");
                }
                other => self.inbox.push(other),
            }
        }
    }

    /// Convenience: request + wait, asserting success.
    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params).await;
        let (ok, result, error) = self.wait_response(&id).await;
        assert!(ok, "{method} failed: {error:?}");
        result
    }

    /// Read messages until an Event for `session_id` matching `pred` arrives.
    pub async fn wait_event<F: Fn(&SessionEvent) -> bool>(
        &mut self,
        session_id: &str,
        pred: F,
    ) -> EventEnvelope {
        let deadline = tokio::time::Instant::now() + RECV_TIMEOUT;
        // Check inbox first.
        if let Some(pos) = self.inbox.iter().position(|m| match m {
            ServerMessage::Event {
                session_id: sid,
                event,
                ..
            } => sid == session_id && pred(event),
            _ => false,
        }) {
            let msg = self.inbox.remove(pos);
            if let ServerMessage::Event {
                session_id,
                seq,
                ts,
                event,
            } = msg
            {
                return EventEnvelope {
                    session_id,
                    seq,
                    ts,
                    event,
                };
            }
        }
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for event; inbox={:?}",
                self.inbox
            );
            let msg = tokio::time::timeout(remaining, self.stream.next())
                .await
                .expect("timed out waiting for event")
                .expect("ws ended")
                .expect("ws error");
            if let WsMessage::Text(text) = msg {
                let parsed: ServerMessage = serde_json::from_str(text.as_str()).expect("ServerMessage");
                match parsed {
                    ServerMessage::Event {
                        session_id: sid,
                        seq,
                        ts,
                        event,
                    } if sid == session_id && pred(&event) => {
                        return EventEnvelope {
                            session_id: sid,
                            seq,
                            ts,
                            event,
                        };
                    }
                    other => self.inbox.push(other),
                }
            }
        }
    }
}

/// Collect events of one turn: from `UserMessage` through `TurnCompleted`.
pub async fn collect_turn(ws: &mut Ws, session_id: &str) -> Vec<EventEnvelope> {
    collect_until(ws, session_id, |ev| {
        matches!(ev, SessionEvent::TurnCompleted { .. })
    })
    .await
}

/// Collect events (in arrival order) until and including the first one matching `pred`.
pub async fn collect_until<F: Fn(&SessionEvent) -> bool>(
    ws: &mut Ws,
    session_id: &str,
    pred: F,
) -> Vec<EventEnvelope> {
    let mut events = Vec::new();
    loop {
        let env = ws.wait_event(session_id, |_| true).await;
        let done = pred(&env.event);
        events.push(env);
        if done {
            return events;
        }
    }
}

/// Wait for the first event matching `pred` (discarding earlier events).
pub async fn wait_for_event<F: Fn(&SessionEvent) -> bool>(
    ws: &mut Ws,
    session_id: &str,
    pred: F,
) -> EventEnvelope {
    loop {
        let env = ws.wait_event(session_id, |_| true).await;
        if pred(&env.event) {
            return env;
        }
    }
}

/// Assert that events carry strictly increasing `seq` numbers and return the last one.
pub fn assert_monotonic_seq(events: &[EventEnvelope]) -> u64 {
    let mut last = 0u64;
    for env in events {
        assert!(
            env.seq > last,
            "seq not strictly increasing: {} after {}",
            env.seq,
            last
        );
        last = env.seq;
    }
    last
}

pub fn event_text(events: &[EventEnvelope]) -> String {
    let mut out = String::new();
    for env in events {
        if let SessionEvent::AgentMessageDelta { text } = &env.event {
            out.push_str(text);
        }
    }
    out
}

pub fn session_id_from_create(v: &Value) -> String {
    v["id"].as_str().expect("session id").to_string()
}
