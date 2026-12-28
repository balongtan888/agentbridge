//! AgentBridge relay — a tiny, content-blind WebSocket rendezvous service.
//!
//! Why: a phone and the AgentBridge host may both be behind NAT. Instead of
//! exposing the host to the public internet, the host can dial *out* to a relay
//! and clients join the same room. The relay:
//!
//! * keeps at most one `host` and up to `MAX_CLIENTS` `client` connections per room,
//! * forwards frames verbatim — it never parses or stores payloads,
//! * emits only small JSON `{"type":"relay","event":"…"}` control notices.
//!
//! End-to-end encryption is the responsibility of the two endpoints (the relay
//! must be treated as an untrusted pipe; run it behind TLS).
//!
//! ```text
//! agentbridge-relay [--bind 0.0.0.0:8787] [--token SECRET]
//! # host:   wss://relay.example/ws?room=my-room&role=host&token=SECRET
//! # client: wss://relay.example/ws?room=my-room&role=client&token=SECRET
//! ```

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;

pub const MAX_CLIENTS: usize = 16;
pub const MAX_ROOM_LEN: usize = 64;
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Parser, Debug, Clone)]
#[command(
    name = "agentbridge-relay",
    version,
    about = "Content-blind WebSocket relay for AgentBridge"
)]
struct Cli {
    /// Listen address.
    #[arg(long, env = "AGENTBRIDGE_RELAY_BIND", default_value = "0.0.0.0:8787")]
    bind: String,
    /// Optional shared token required on every WebSocket connection (`?token=`).
    #[arg(long, env = "AGENTBRIDGE_RELAY_TOKEN")]
    token: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    Host,
    Client,
}

#[derive(Debug, Deserialize)]
struct WsQuery {
    room: String,
    role: Role,
    token: Option<String>,
}

enum Frame {
    Text(String),
    Binary(Vec<u8>),
}

struct Peer {
    id: u64,
    tx: mpsc::UnboundedSender<Frame>,
}

#[derive(Default)]
struct Room {
    host: Option<Peer>,
    clients: HashMap<u64, Peer>,
}

struct RelayState {
    rooms: Mutex<HashMap<String, Room>>,
    next_peer: AtomicU64,
    token: Option<String>,
    started: Instant,
}

enum JoinError {
    RoomFull(&'static str),
}

impl RelayState {
    fn join(&self, room: &str, role: Role) -> Result<(u64, mpsc::UnboundedReceiver<Frame>), JoinError> {
        let mut rooms = self.rooms.lock().expect("relay lock");
        let entry = rooms.entry(room.to_string()).or_default();
        let (tx, rx) = mpsc::unbounded_channel();
        let id = self.next_peer.fetch_add(1, Ordering::Relaxed) + 1;
        match role {
            Role::Host => {
                if entry.host.is_some() {
                    return Err(JoinError::RoomFull("room already has a host"));
                }
                // Tell existing clients a host arrived.
                for c in entry.clients.values() {
                    let _ = c.tx.send(Frame::Text(relay_notice("host_joined")));
                }
                entry.host = Some(Peer { id, tx });
            }
            Role::Client => {
                if entry.clients.len() >= MAX_CLIENTS {
                    return Err(JoinError::RoomFull("room is full"));
                }
                if let Some(h) = &entry.host {
                    let _ = h.tx.send(Frame::Text(relay_notice("client_joined")));
                    let _ = tx.send(Frame::Text(relay_notice("host_joined")));
                } else {
                    let _ = tx.send(Frame::Text(relay_notice("waiting_for_host")));
                }
                entry.clients.insert(id, Peer { id, tx });
            }
        }
        Ok((id, rx))
    }

    fn leave(&self, room: &str, role: Role, id: u64) {
        let mut rooms = self.rooms.lock().expect("relay lock");
        let Some(entry) = rooms.get_mut(room) else { return };
        match role {
            Role::Host => {
                if entry.host.as_ref().map(|h| h.id) == Some(id) {
                    entry.host = None;
                    for c in entry.clients.values() {
                        let _ = c.tx.send(Frame::Text(relay_notice("host_left")));
                    }
                }
            }
            Role::Client => {
                entry.clients.remove(&id);
                if let Some(h) = &entry.host {
                    let _ = h.tx.send(Frame::Text(relay_notice("client_left")));
                }
            }
        }
        if entry.host.is_none() && entry.clients.is_empty() {
            rooms.remove(room);
        }
    }

    /// Forward a frame from `sender` to the opposite side(s). Returns number of recipients.
    fn forward(
        &self,
        room: &str,
        role: Role,
        sender: u64,
        text: Option<String>,
        binary: Option<Vec<u8>>,
    ) -> usize {
        let rooms = self.rooms.lock().expect("relay lock");
        let Some(entry) = rooms.get(room) else { return 0 };
        let mut sent = 0;
        let mut deliver = |peer: &Peer| {
            let frame = match (&text, &binary) {
                (Some(t), _) => Frame::Text(t.clone()),
                (None, Some(b)) => Frame::Binary(b.clone()),
                _ => return,
            };
            if peer.tx.send(frame).is_ok() {
                sent += 1;
            }
        };
        match role {
            Role::Host => {
                for c in entry.clients.values() {
                    deliver(c);
                }
            }
            Role::Client => {
                if let Some(h) = &entry.host {
                    if h.id != sender {
                        deliver(h);
                    }
                }
            }
        }
        sent
    }

    fn stats(&self) -> (usize, usize, usize) {
        let rooms = self.rooms.lock().expect("relay lock");
        let clients: usize = rooms.values().map(|r| r.clients.len()).sum();
        let hosts: usize = rooms.values().filter(|r| r.host.is_some()).count();
        (rooms.len(), hosts, clients)
    }
}

fn relay_notice(event: &str) -> String {
    json!({ "type": "relay", "event": event }).to_string()
}

fn valid_room(room: &str) -> bool {
    !room.is_empty()
        && room.len() <= MAX_ROOM_LEN
        && room
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

fn error_response(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "error": { "code": code, "message": message } })),
    )
        .into_response()
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<RelayState>>,
    Query(query): Query<WsQuery>,
) -> Response {
    if !valid_room(&query.room) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid room name (alnum, '-', '_', '.' only, max 64 chars)",
        );
    }
    if let Some(expected) = &state.token {
        let ok = query
            .token
            .as_deref()
            .map(|t| constant_time_eq(t.as_bytes(), expected.as_bytes()))
            .unwrap_or(false);
        if !ok {
            return error_response(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "invalid or missing relay token",
            );
        }
    }
    ws.max_message_size(MAX_FRAME_BYTES + 1024)
        .max_frame_size(MAX_FRAME_BYTES + 1024)
        .on_upgrade(move |socket| handle_socket(socket, state, query.room, query.role))
}

async fn handle_socket(socket: WebSocket, state: Arc<RelayState>, room: String, role: Role) {
    let (peer_id, mut rx) = match state.join(&room, role) {
        Ok(v) => v,
        Err(JoinError::RoomFull(reason)) => {
            let (mut sink, _stream) = socket.split();
            let _ = sink
                .send(Message::Text(
                    json!({ "type": "relay", "event": "rejected", "reason": reason })
                        .to_string()
                        .into(),
                ))
                .await;
            let _ = sink.send(Message::Close(None)).await;
            return;
        }
    };

    let (mut sink, mut stream) = socket.split();
    let mut writer = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            let msg = match frame {
                Frame::Text(t) => Message::Text(t.into()),
                Frame::Binary(b) => Message::Binary(b.into()),
            };
            if sink.send(msg).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    let mut writer_done = false;
    loop {
        tokio::select! {
            _ = &mut writer => {
                writer_done = true;
                break;
            }
            incoming = stream.next() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    state.forward(&room, role, peer_id, Some(text.as_str().to_string()), None);
                }
                Some(Ok(Message::Binary(bytes))) => {
                    state.forward(&room, role, peer_id, None, Some(bytes.to_vec()));
                }
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(_)) => {}
                Some(Err(_)) => break,
            }
        }
    }

    state.leave(&room, role, peer_id);
    if !writer_done {
        let _ = writer.await;
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn health(State(state): State<Arc<RelayState>>) -> Json<Value> {
    let (rooms, hosts, clients) = state.stats();
    Json(json!({
        "ok": true,
        "service": "agentbridge-relay",
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_secs": state.started.elapsed().as_secs(),
        "rooms": rooms,
        "hosts": hosts,
        "clients": clients,
    }))
}

fn build_router(state: Arc<RelayState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ws", get(ws_handler))
        .with_state(state)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .compact()
        .init();

    let cli = Cli::parse();
    let state = Arc::new(RelayState {
        rooms: Mutex::new(HashMap::new()),
        next_peer: AtomicU64::new(0),
        token: cli.token.clone().filter(|t| !t.is_empty()),
        started: Instant::now(),
    });

    let listener = tokio::net::TcpListener::bind(&cli.bind)
        .await
        .with_context(|| format!("failed to bind {}", cli.bind))?;
    let addr: SocketAddr = listener.local_addr()?;
    tracing::info!(
        "agentbridge-relay listening on {addr} (token auth: {})",
        if state.token.is_some() { "on" } else { "off" }
    );
    axum::serve(listener, build_router(state))
        .await
        .context("relay server error")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_join_forward_leave() {
        let state = RelayState {
            rooms: Mutex::new(HashMap::new()),
            next_peer: AtomicU64::new(0),
            token: None,
            started: Instant::now(),
        };
        let (host_id, mut host_rx) = state.join("room1", Role::Host).ok().unwrap();
        let (c1, mut c1_rx) = state.join("room1", Role::Client).ok().unwrap();
        assert!(matches!(host_rx.try_recv(), Ok(Frame::Text(t)) if t.contains("client_joined")));
        assert!(matches!(c1_rx.try_recv(), Ok(Frame::Text(t)) if t.contains("host_joined")));

        // second host rejected
        assert!(matches!(
            state.join("room1", Role::Host),
            Err(JoinError::RoomFull(_))
        ));

        // client → host
        assert_eq!(
            state.forward("room1", Role::Client, c1, Some("hello".into()), None),
            1
        );
        assert!(matches!(host_rx.try_recv(), Ok(Frame::Text(t)) if t == "hello"));

        // host → all clients
        assert_eq!(
            state.forward("room1", Role::Host, host_id, Some("world".into()), None),
            1
        );
        assert!(matches!(c1_rx.try_recv(), Ok(Frame::Text(t)) if t == "world"));

        // host leaves → client notified
        state.leave("room1", Role::Host, host_id);
        assert!(matches!(c1_rx.try_recv(), Ok(Frame::Text(t)) if t.contains("host_left")));

        state.leave("room1", Role::Client, c1);
        let (rooms, hosts, clients) = state.stats();
        assert_eq!((rooms, hosts, clients), (0, 0, 0));
    }

    #[test]
    fn room_name_validation() {
        assert!(valid_room("abc-123_x.y"));
        assert!(!valid_room(""));
        assert!(!valid_room("a b"));
        assert!(!valid_room(&"x".repeat(65)));
    }
}
