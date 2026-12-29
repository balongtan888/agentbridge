//! AgentBridge HTTP + WebSocket API (Axum).
//!
//! * REST under `/api/v1/...` — pairing, devices, agents, projects, sessions,
//!   events, diff/files, providers, usage, audit.
//! * `GET /ws?token=...` — realtime channel (`Hello`, `Response`, `Event`,
//!   `SessionUpdated`, `Pong`).
//! * Static web client (if `web_dir` is configured), SPA fallback to `index.html`.
//!
//! Authentication: `Authorization: Bearer <device token>` for REST, `?token=`
//! (or the same header) for the WebSocket. Pairing is the only unauthenticated
//! state-changing endpoint and is protected by a single-use expiring code plus
//! a strict rate limit.

pub mod error;
pub mod rest;
pub mod ws;

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{DefaultBodyLimit, FromRequestParts};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap};
use axum::routing::{delete, get, patch, post};
use axum::Router;
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};

use agentbridge_core::Core;
use agentbridge_protocol::ServerMessage;
use agentbridge_storage::DeviceRow;
use agentbridge_transport::{Hub, Quota, RateLimiter};

use crate::error::ApiError;

pub struct AppState {
    pub core: Arc<Core>,
    pub hub: Arc<Hub>,
    /// Per-device request bucket for authenticated endpoints.
    pub limiter: Arc<RateLimiter>,
    /// Stricter bucket for brute-force-sensitive endpoints (pairing codes, pairing attempts).
    pub sensitive: Arc<RateLimiter>,
    pub started: Instant,
}

pub type SharedState = Arc<AppState>;

impl AppState {
    pub fn new(core: Arc<Core>) -> SharedState {
        Arc::new(AppState {
            core,
            hub: Arc::new(Hub::new()),
            limiter: Arc::new(RateLimiter::new(Quota::new(60, 20.0))),
            sensitive: Arc::new(RateLimiter::new(Quota::sensitive(10, Duration::from_secs(60)))),
            started: Instant::now(),
        })
    }
}

/// Extractor that resolves the bearer token to an active device.
pub struct AuthDevice(pub DeviceRow);

impl FromRequestParts<SharedState> for AuthDevice {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &SharedState) -> Result<Self, Self::Rejection> {
        let token = bearer_token(&parts.headers)
            .ok_or_else(|| ApiError::Unauthorized("missing bearer token".into()))?;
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
        Ok(AuthDevice(device))
    }
}

/// Extract a bearer token from the `Authorization` header.
pub fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let token = value.trim();
    // Byte-slice via `get` so a malformed non-ASCII header returns `None`
    // instead of panicking on a non-char-boundary index.
    let prefix = token.get(..7)?;
    if !prefix.eq_ignore_ascii_case("bearer ") {
        return None;
    }
    let token = token.get(7..)?.trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

/// Client identity for rate limiting unauthenticated requests.
///
/// Forwarded-IP headers are only honored when `trust_proxy` is explicitly
/// enabled; otherwise any client could rotate `X-Forwarded-For` to bypass the
/// pairing-attempt rate limit. Without a trusted proxy all direct clients
/// share the safer global `direct` bucket.
pub fn client_key(headers: &HeaderMap, trust_proxy: bool) -> String {
    if trust_proxy {
        if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            if let Some(first) = xff.split(',').next().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                return first.to_string();
            }
        }
        if let Some(real) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            return real.to_string();
        }
    }
    "direct".to_string()
}

/// Build the complete Axum router (REST + WebSocket + static web client).
pub fn build_router(state: SharedState) -> Router {
    let api = Router::new()
        // Public
        .route("/api/v1/health", get(rest::health))
        .route("/api/v1/server/info", get(rest::server_info))
        .route("/api/v1/pair", post(rest::pair))
        .route("/ws", get(ws::ws_handler))
        // Device / self
        .route("/api/v1/me", get(rest::me))
        .route("/api/v1/devices", get(rest::list_devices))
        .route("/api/v1/devices/{id}", delete(rest::revoke_device))
        .route("/api/v1/devices/pairing-code", post(rest::create_pairing_code))
        // Agents / projects
        .route("/api/v1/agents", get(rest::list_agents))
        .route(
            "/api/v1/projects",
            get(rest::list_projects).post(rest::create_project),
        )
        .route("/api/v1/projects/{id}", delete(rest::delete_project))
        // Sessions
        .route(
            "/api/v1/sessions",
            get(rest::list_sessions).post(rest::create_session),
        )
        .route(
            "/api/v1/sessions/{id}",
            get(rest::get_session).delete(rest::delete_session),
        )
        .route("/api/v1/sessions/{id}/stop", post(rest::stop_session))
        .route("/api/v1/sessions/{id}/interrupt", post(rest::interrupt_session))
        .route("/api/v1/sessions/{id}/messages", post(rest::send_message))
        .route(
            "/api/v1/sessions/{id}/approvals/{request_id}",
            post(rest::respond_approval),
        )
        .route("/api/v1/sessions/{id}/events", get(rest::list_events))
        .route("/api/v1/sessions/{id}/diff", get(rest::session_diff))
        .route("/api/v1/sessions/{id}/files", get(rest::session_files))
        .route(
            "/api/v1/sessions/{id}/files/content",
            get(rest::session_file_content),
        )
        // Model gateway
        .route(
            "/api/v1/providers",
            get(rest::list_providers).post(rest::create_provider),
        )
        .route(
            "/api/v1/providers/{id}",
            patch(rest::update_provider).delete(rest::delete_provider),
        )
        .route("/api/v1/providers/{id}/test", post(rest::test_provider))
        .route("/api/v1/providers/{id}/models", get(rest::provider_models))
        // Observability
        .route("/api/v1/usage", get(rest::usage))
        .route("/api/v1/audit", get(rest::audit));

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let router = Router::new()
        .merge(api)
        .fallback(rest::placeholder)
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(cors)
        .with_state(state.clone());

    // Serve the compiled web client when available (SPA fallback to index.html).
    match &state.core.config.web_dir {
        Some(dir) if dir.join("index.html").is_file() => {
            let index = dir.join("index.html");
            router.fallback_service(ServeDir::new(dir.clone()).not_found_service(ServeFile::new(index)))
        }
        _ => router,
    }
}

/// Spawns the task that fans persisted session events / session views out to
/// subscribed WebSocket connections. Call once per process.
pub fn spawn_event_pump(state: SharedState) {
    let mut events = state.core.sessions.subscribe_events();
    let mut sessions = state.core.sessions.subscribe_sessions();
    let hub = state.hub.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                ev = events.recv() => match ev {
                    Ok(env) => {
                        hub.broadcast_session(&env.session_id, ServerMessage::from_envelope(&env));
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(target: "agentbridge::api", "event pump lagged, skipped {n} events (clients can resync via since_seq)");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                view = sessions.recv() => match view {
                    Ok(session) => {
                        hub.broadcast_all(ServerMessage::SessionUpdated { session });
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            }
        }
    });
}

/// Serve the API on an already bound listener (no graceful shutdown hook).
pub async fn serve(state: SharedState, listener: TcpListener) -> std::io::Result<()> {
    serve_with_shutdown(state, listener, std::future::pending::<()>()).await
}

/// Serve the API until `shutdown` resolves.
pub async fn serve_with_shutdown<F>(
    state: SharedState,
    listener: TcpListener,
    shutdown: F,
) -> std::io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    spawn_event_pump(state.clone());
    let app = build_router(state);
    axum::serve(listener, app).with_graceful_shutdown(shutdown).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn auth(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_bytes(value.as_bytes()).expect("test header must be valid"),
        );
        headers
    }

    #[test]
    fn bearer_token_parses_valid_header() {
        assert_eq!(
            bearer_token(&auth("Bearer secret-token")).as_deref(),
            Some("secret-token")
        );
        assert_eq!(bearer_token(&auth("bearer   token  ")).as_deref(), Some("token"));
    }

    #[test]
    fn bearer_token_rejects_non_ascii_and_malformed_headers_without_panicking() {
        // Seven bytes land in the middle of a multi-byte UTF-8 character;
        // slicing at byte 7 used to panic before checking the prefix.
        assert_eq!(bearer_token(&auth("éééé")), None);
        assert_eq!(bearer_token(&auth("Bearer")), None);
        assert_eq!(bearer_token(&auth("Basic abc")), None);
        assert_eq!(bearer_token(&auth("Bearer   ")), None);
    }

    #[test]
    fn forwarded_headers_are_ignored_unless_proxy_is_trusted() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.7, 10.0.0.1"),
        );
        assert_eq!(client_key(&headers, false), "direct");
        assert_eq!(client_key(&headers, true), "203.0.113.7");
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("198.51.100.9"));
        assert_eq!(client_key(&headers, false), "direct");
        assert_eq!(client_key(&headers, true), "198.51.100.9");
    }
}
