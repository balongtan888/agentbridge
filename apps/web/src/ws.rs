//! WebSocket client: one connection per app session, speaking the AgentBridge
//! realtime protocol (`ServerMessage` / `ClientMessage`).

use std::cell::RefCell;

use agentbridge_protocol::*;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use gloo_net::websocket::futures::WebSocket;
use gloo_net::websocket::Message;
use leptos::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;

use crate::store::AppStore;

thread_local! {
    static WS_WRITE: RefCell<Option<SplitSink<WebSocket, Message>>> = const { RefCell::new(None) };
}

#[derive(Debug, Deserialize)]
struct SubscribeResult {
    session: SessionView,
    events: Vec<EventEnvelope>,
    #[allow(dead_code)]
    last_seq: u64,
}

pub fn ws_url(token: &str) -> String {
    let loc = web_sys::window().expect("window").location();
    let scheme = if loc.protocol().unwrap_or_default() == "https:" { "wss" } else { "ws" };
    let host = loc.host().unwrap_or_else(|_| "127.0.0.1:8642".into());
    format!("{scheme}://{host}/ws?token={token}")
}

/// Open the WebSocket (idempotent while connected or connecting).
pub fn start_ws(store: AppStore) {
    if store.ws_connected.get_untracked() || store.ws_connecting.get_untracked() {
        return;
    }
    let Some(token) = store.token.get_untracked() else { return };
    let gen = store.ws_gen.get_untracked();
    store.ws_connecting.set(true);
    wasm_bindgen_futures::spawn_local(async move {
        let url = ws_url(&token);
        let ws = match WebSocket::open(&url) {
            Ok(w) => w,
            Err(e) => {
                if store.ws_gen.get_untracked() == gen {
                    store.ws_connecting.set(false);
                    store.notify(format!("WebSocket 连接失败，稍后自动重试: {e:?}"));
                    schedule_reconnect(store, gen);
                }
                return;
            }
        };
        let (write, mut read) = ws.split();
        WS_WRITE.with(|w| *w.borrow_mut() = Some(write));
        while let Some(msg) = read.next().await {
            match msg {
                Ok(Message::Text(text)) => handle_server_text(&store, &text, gen),
                Ok(Message::Bytes(bytes)) => {
                    if let Ok(text) = String::from_utf8(bytes) {
                        handle_server_text(&store, &text, gen);
                    }
                }
                Err(_) => break,
            }
        }
        // Connection closed (or superseded by a reconnect).
        if store.ws_gen.get_untracked() == gen {
            WS_WRITE.with(|w| *w.borrow_mut() = None);
            store.ws_connected.set(false);
            store.ws_connecting.set(false);
            schedule_reconnect(store, gen);
        }
    });
}

/// Schedule an automatic reconnect with exponential backoff (1 s → 2 s → … → 15 s max, ±25% jitter).
/// Cancelled implicitly if the connection generation changes (manual reconnect / logout).
fn schedule_reconnect(store: AppStore, gen: u32) {
    if store.token.get_untracked().is_none() {
        return;
    }
    let base = store.reconnect_delay_ms.get_untracked().clamp(500, 15_000);
    let next = (base.saturating_mul(2)).min(15_000);
    store.reconnect_delay_ms.set(next);
    let jitter = (js_sys::Math::random() * 0.5 * base as f64) as u32;
    let delay = base + jitter;
    // Show "连接中…" while a retry is pending (also prevents duplicate timers).
    store.ws_connecting.set(true);
    let cb = Closure::once_into_js(move || {
        if store.ws_gen.get_untracked() != gen {
            return; // superseded by a manual reconnect or logout
        }
        if store.token.get_untracked().is_none() {
            store.ws_connecting.set(false);
            return;
        }
        ws_reconnect(store);
    });
    if let Some(win) = web_sys::window() {
        let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(cb.unchecked_ref(), delay as i32);
    }
}

/// Drop the current socket and open a fresh one (re-subscribes to the open session).
pub fn ws_reconnect(store: AppStore) {
    store.ws_gen.update(|g| *g += 1);
    WS_WRITE.with(|w| *w.borrow_mut() = None);
    store.ws_connected.set(false);
    store.ws_connecting.set(false);
    start_ws(store);
}

fn handle_server_text(store: &AppStore, text: &str, gen: u32) {
    if store.ws_gen.get_untracked() != gen {
        return;
    }
    let msg: ServerMessage = match serde_json::from_str(text) {
        Ok(m) => m,
        Err(e) => {
            store.notify(format!("协议解析失败: {e}"));
            return;
        }
    };
    match msg {
        ServerMessage::Hello { device, server } => {
            store.ws_connected.set(true);
            store.ws_connecting.set(false);
            store.reconnect_delay_ms.set(1000);
            store.me.set(Some(device));
            store.server.set(Some(server));
            // Re-subscribe to the open session after a (re)connect.
            if let Some(sid) = store.current_sub.get_untracked() {
                subscribe_session(&sid);
            }
        }
        ServerMessage::Pong { .. } => {}
        ServerMessage::Error { message } => store.notify(message),
        ServerMessage::Response { id, ok, result, error } => {
            if let Some(sid) = id.strip_prefix("sub:") {
                if !ok {
                    store.notify(format!("订阅会话失败: {}", error.unwrap_or_default()));
                    return;
                }
                if store.current_sub.get_untracked().as_deref() != Some(sid) {
                    return; // stale subscription response
                }
                if let Ok(parsed) = serde_json::from_value::<SubscribeResult>(result.unwrap_or(Value::Null)) {
                    store.detail.set(Some(parsed.session));
                    store.merge_events(parsed.events);
                }
            } else if id.starts_with("send:") || id.starts_with("approve:") || id.starts_with("int:") || id.starts_with("stop:")
            {
                if !ok {
                    store.notify(format!("操作失败: {}", error.unwrap_or_default()));
                }
            }
        }
        ServerMessage::Event { session_id, seq, ts, event } => {
            match &event {
                SessionEvent::StatusChanged { status } => {
                    apply_status(store, &session_id, *status);
                }
                _ => {}
            }
            if store.current_sub.get_untracked().as_deref() == Some(session_id.as_str()) {
                store.merge_events([EventEnvelope { session_id: session_id.clone(), seq, ts, event }]);
                if let Some(mut d) = store.detail.get_untracked() {
                    if d.id == session_id && seq > d.last_seq {
                        d.last_seq = seq;
                        store.detail.set(Some(d));
                    }
                }
            }
        }
        ServerMessage::SessionUpdated { session } => {
            store.upsert_session(session.clone());
            if store.current_sub.get_untracked().as_deref() == Some(session.id.as_str()) {
                store.detail.set(Some(session));
            }
        }
    }
}

fn apply_status(store: &AppStore, session_id: &str, status: SessionStatus) {
    let mut list = store.sessions.get_untracked();
    let mut changed = false;
    for s in list.iter_mut() {
        if s.id == session_id && s.status != status {
            s.status = status;
            changed = true;
        }
    }
    if changed {
        store.sessions.set(list);
    }
    if let Some(mut d) = store.detail.get_untracked() {
        if d.id == session_id && d.status != status {
            d.status = status;
            store.detail.set(Some(d));
        }
    }
}

// ---------------------------------------------------------------------------
// Outbound
// ---------------------------------------------------------------------------

/// Queue a protocol message on the socket. Returns false when not connected.
pub fn ws_send(msg: &ClientMessage) -> bool {
    let Ok(text) = serde_json::to_string(msg) else { return false };
    let connected = WS_WRITE.with(|w| w.borrow().is_some());
    if !connected {
        return false;
    }
    wasm_bindgen_futures::spawn_local(async move {
        let taken = WS_WRITE.with(|w| w.borrow_mut().take());
        if let Some(mut write) = taken {
            let _ = write.send(Message::Text(text)).await;
            WS_WRITE.with(|w| {
                let mut slot = w.borrow_mut();
                if slot.is_none() {
                    *slot = Some(write);
                }
            });
        }
    });
    true
}

fn send_request(id: String, method: &str, params: Value) -> bool {
    ws_send(&ClientMessage::Request { id, method: method.to_string(), params })
}

pub fn subscribe_session(session_id: &str) -> bool {
    send_request(
        format!("sub:{session_id}"),
        methods::SESSION_SUBSCRIBE,
        json!({ "session_id": session_id, "since_seq": 0 }),
    )
}

pub fn ws_send_text(session_id: &str, text: &str) -> bool {
    send_request(
        format!("send:{session_id}"),
        methods::SESSION_SEND,
        json!({ "session_id": session_id, "text": text }),
    )
}

#[allow(dead_code)]
pub fn ws_interrupt(session_id: &str) -> bool {
    send_request(format!("int:{session_id}"), methods::SESSION_INTERRUPT, json!({ "session_id": session_id }))
}

#[allow(dead_code)]
pub fn ws_stop(session_id: &str) -> bool {
    send_request(format!("stop:{session_id}"), methods::SESSION_STOP, json!({ "session_id": session_id }))
}

pub fn ws_approval(session_id: &str, request_id: &str, decision: &str) -> bool {
    send_request(
        format!("approve:{request_id}"),
        methods::APPROVAL_RESPOND,
        json!({ "session_id": session_id, "request_id": request_id, "decision": decision }),
    )
}