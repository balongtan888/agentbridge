//! WebSocket endpoint `/ws?token=<device token>`.
//!
//! Protocol (JSON text frames, see `agentbridge_protocol`):
//! * server → client: `hello`, `response`, `event`, `session_updated`, `pong`, `error`
//! * client → server: `ping`, or `request {id, method, params}` with methods
//!   `ping`, `session.subscribe`, `session.unsubscribe`, `session.send`,
//!   `session.interrupt`, `session.stop`, `approval.respond`.
//!
//! Replay vs. live race: `session.subscribe` first registers the subscription,
//! then snapshots persisted events `since_seq..` and returns them in the
//! response. Live events may arrive both in the snapshot and on the live
//! stream; clients deduplicate by `seq` (strictly increasing per session).

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};

use agentbridge_protocol::*;
use agentbridge_storage::{now_iso, DeviceRow};
use agentbridge_transport::ConnId;

use crate::error::ApiError;
use crate::{bearer_token, SharedState};

#[derive(Debug, Deserialize)]
pub struct WsQuery {
    pub token: Option<String>,
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<SharedState>,
    Query(query): Query<WsQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let token = query
        .token
        .filter(|t| !t.is_empty())
        .or_else(|| bearer_token(&headers))
        .ok_or_else(|| ApiError::Unauthorized("missing token".into()))?;
    let device = state
        .core
        .devices
        .authenticate(&token)
        .await
        .map_err(ApiError::from)?;
    if state.core.config.rate_limit {
        if let Err(wait) = state.limiter.check(&device.id) {
            return Err(ApiError::TooManyRequests(wait.as_secs().max(1)));
        }
    }
    let _ = state.core.devices.touch(&device.id).await;
    let max = 512 * 1024;
    Ok(ws
        .max_message_size(max)
        .max_frame_size(max)
        .on_upgrade(move |socket| handle_socket(socket, state, device)))
}

async fn handle_socket(socket: WebSocket, state: SharedState, device: DeviceRow) {
    let (mut sink, mut stream) = socket.split();
    let (conn_id, mut out_rx) = state.hub.register(Some(device.id.clone()));

    let hello = ServerMessage::Hello {
        device: device.to_view(Some(&device.id)),
        server: state.core.server_info(true).await,
    };
    state.hub.send_to(conn_id, hello);

    let mut write_task = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let text = match serde_json::to_string(&msg) {
                Ok(t) => t,
                Err(_) => continue,
            };
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let mut write_done = false;

    loop {
        tokio::select! {
            _ = &mut write_task => {
                write_done = true;
                break;
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        handle_text(&state, conn_id, &device.id, text.as_str()).await;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }

    state.hub.unregister(conn_id);
    if !write_done {
        let _ = write_task.await;
    }
    tracing::debug!(target: "agentbridge::ws", "connection closed conn={conn_id}");
}

fn send(state: &SharedState, conn_id: ConnId, msg: ServerMessage) {
    state.hub.send_to(conn_id, msg);
}

async fn handle_text(state: &SharedState, conn_id: ConnId, device_id: &str, text: &str) {
    let msg: ClientMessage = match serde_json::from_str(text) {
        Ok(m) => m,
        Err(e) => {
            send(
                state,
                conn_id,
                ServerMessage::Error {
                    message: format!("invalid message: {e}"),
                },
            );
            return;
        }
    };
    match msg {
        ClientMessage::Ping => {
            send(state, conn_id, ServerMessage::Pong { ts: now_iso() });
        }
        ClientMessage::Request { id, method, params } => {
            match dispatch(state, conn_id, device_id, &method, &params).await {
                Ok(result) => send(state, conn_id, ServerMessage::response_ok(id, result)),
                Err(e) => send(state, conn_id, ServerMessage::response_err(id, e.message())),
            }
        }
    }
}

async fn dispatch(
    state: &SharedState,
    conn_id: ConnId,
    device_id: &str,
    method: &str,
    params: &Value,
) -> Result<Value, ApiError> {
    match method {
        methods::PING => Ok(json!({ "ts": now_iso() })),

        methods::SESSION_SUBSCRIBE => {
            let session_id = param_str(params, "session_id")?;
            let since_seq = params.get("since_seq").and_then(|v| v.as_u64()).unwrap_or(0);
            let session = state.core.sessions.get_session(&session_id).await?;
            // Subscribe before snapshotting so events produced after the snapshot are not missed.
            state.hub.subscribe(conn_id, &session_id);
            let page = state
                .core
                .sessions
                .list_events(&session_id, since_seq, 2000)
                .await?;
            Ok(json!({
                "session": session,
                "events": page.events,
                "last_seq": page.last_seq,
            }))
        }

        methods::SESSION_UNSUBSCRIBE => {
            let session_id = param_str(params, "session_id")?;
            state.hub.unsubscribe(conn_id, &session_id);
            Ok(json!({ "ok": true }))
        }

        methods::SESSION_SEND => {
            let session_id = param_str(params, "session_id")?;
            let text = param_str(params, "text")?;
            state.core.sessions.send_message(&session_id, &text).await?;
            Ok(json!({ "ok": true }))
        }

        methods::SESSION_INTERRUPT => {
            let session_id = param_str(params, "session_id")?;
            state.core.sessions.interrupt(&session_id).await?;
            Ok(json!({ "ok": true }))
        }

        methods::SESSION_STOP => {
            let session_id = param_str(params, "session_id")?;
            let view = state.core.sessions.stop_session(&session_id).await?;
            Ok(json!({ "ok": true, "session": view }))
        }

        methods::APPROVAL_RESPOND => {
            let session_id = param_str(params, "session_id")?;
            let request_id = param_str(params, "request_id")?;
            let decision_str = param_str(params, "decision")?;
            let decision = parse_decision(&decision_str)?;
            state
                .core
                .sessions
                .respond_approval(&session_id, &request_id, decision, Some(device_id.to_string()))
                .await?;
            state
                .core
                .audit(
                    Some(device_id),
                    "approval.responded",
                    &format!(
                        "session={session_id} request={request_id} decision={}",
                        decision.as_str()
                    ),
                )
                .await;
            Ok(json!({ "ok": true }))
        }

        other => Err(ApiError::BadRequest(format!("unknown method: {other}"))),
    }
}

fn param_str(params: &Value, key: &str) -> Result<String, ApiError> {
    params
        .get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| ApiError::BadRequest(format!("missing parameter: {key}")))
}

fn parse_decision(input: &str) -> Result<ApprovalDecision, ApiError> {
    match input.trim().to_ascii_lowercase().as_str() {
        "allow" | "accept" | "approve" => Ok(ApprovalDecision::Allow),
        "deny" | "reject" | "decline" => Ok(ApprovalDecision::Deny),
        "cancel" => Ok(ApprovalDecision::Cancel),
        other => Err(ApiError::BadRequest(format!(
            "invalid approval decision: {other}"
        ))),
    }
}
