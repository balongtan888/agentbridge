//! REST handlers (`/api/v1/...`).

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Html;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use agentbridge_protocol::*;

use crate::error::ApiError;
use crate::{bearer_token, client_key, AuthDevice, SharedState};

// ---------------------------------------------------------------------------
// Query / response helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct EventsQuery {
    pub since_seq: Option<u64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct PathQuery {
    pub path: Option<String>,
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct SessionListQuery {
    pub q: Option<String>,
    pub status: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    pub limit: Option<u32>,
}

fn check_sensitive(state: &SharedState, key: &str) -> Result<(), ApiError> {
    if state.core.config.rate_limit {
        if let Err(wait) = state.sensitive.check(key) {
            return Err(ApiError::TooManyRequests(wait.as_secs().max(1)));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Public endpoints
// ---------------------------------------------------------------------------

pub async fn health(State(state): State<SharedState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "status": "ok",
        "service": SERVER_NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "protocol_version": PROTOCOL_VERSION,
        "uptime_secs": state.started.elapsed().as_secs(),
    }))
}

pub async fn server_info(State(state): State<SharedState>, headers: HeaderMap) -> Json<ServerInfo> {
    let paired = match bearer_token(&headers) {
        Some(token) => state.core.devices.authenticate(&token).await.is_ok(),
        None => false,
    };
    Json(state.core.server_info(paired).await)
}

pub async fn pair(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(req): Json<PairRequest>,
) -> Result<Json<PairResponse>, ApiError> {
    check_sensitive(
        &state,
        &format!("pair:{}", client_key(&headers, state.core.config.trust_proxy)),
    )?;
    if req.device_name.trim().is_empty() {
        return Err(ApiError::BadRequest("device_name is required".into()));
    }
    let kind = req.device_kind.as_deref().unwrap_or("web");
    let paired = state
        .core
        .devices
        .complete_pairing(&req.code, &req.device_name, kind)
        .await
        .map_err(ApiError::from)?;
    state
        .core
        .audit(
            Some(&paired.device.id),
            "device.paired",
            &format!("{} ({})", paired.device.name, paired.device.kind),
        )
        .await;
    let device = paired.device.to_view(Some(&paired.device.id));
    let server = state.core.server_info(true).await;
    Ok(Json(PairResponse {
        token: paired.token,
        device,
        server,
    }))
}

/// Fallback page shown when the web client has not been built/served.
pub async fn placeholder() -> Html<&'static str> {
    Html(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>AgentBridge</title>
<style>body{font-family:system-ui,-apple-system,sans-serif;max-width:38rem;margin:12vh auto;padding:0 1.25rem;color:#0f172a;line-height:1.6}code,pre{background:#f1f5f9;border-radius:6px;padding:.15rem .35rem}pre{padding:1rem;overflow:auto}</style></head>
<body><h1>AgentBridge server is running</h1>
<p>The web client is not built yet. Build it with <code>scripts/build-web.sh</code> and start the server with <code>--web-dir apps/web/dist</code> (or set <code>AGENTBRIDGE_WEB_DIR</code>).</p>
<p>API health: <code>GET /api/v1/health</code> · WebSocket: <code>GET /ws?token=…</code></p>
<p>Pair a phone with <code>agentbridge-server pair-code</code>.</p></body></html>"#,
    )
}

// ---------------------------------------------------------------------------
// Self / devices
// ---------------------------------------------------------------------------

pub async fn me(State(state): State<SharedState>, auth: AuthDevice) -> Json<Value> {
    let device = auth.0;
    Json(json!({
        "device": device.to_view(Some(&device.id)),
        "server": state.core.server_info(true).await,
    }))
}

pub async fn list_devices(
    State(state): State<SharedState>,
    auth: AuthDevice,
) -> Result<Json<Vec<DeviceView>>, ApiError> {
    let rows = state.core.devices.list().await?;
    Ok(Json(rows.iter().map(|d| d.to_view(Some(&auth.0.id))).collect()))
}

pub async fn revoke_device(
    State(state): State<SharedState>,
    auth: AuthDevice,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let revoked = state.core.devices.revoke(&id).await?;
    if !revoked {
        return Err(ApiError::NotFound(format!("device {id}")));
    }
    state.core.audit(Some(&auth.0.id), "device.revoked", &id).await;
    Ok(Json(json!({ "revoked": true, "id": id })))
}

pub async fn create_pairing_code(
    State(state): State<SharedState>,
    auth: AuthDevice,
) -> Result<Json<PairingCodeView>, ApiError> {
    check_sensitive(&state, &format!("paircode:{}", auth.0.id))?;
    let view = state.core.create_pairing().await?;
    state
        .core
        .audit(
            Some(&auth.0.id),
            "pairing.created",
            &format!("expires_at={}", view.expires_at),
        )
        .await;
    Ok(Json(view))
}

// ---------------------------------------------------------------------------
// Agents / projects
// ---------------------------------------------------------------------------

pub async fn list_agents(State(state): State<SharedState>, _auth: AuthDevice) -> Json<Vec<AgentProbeView>> {
    Json(state.core.adapters.probe_all().await)
}

pub async fn list_projects(
    State(state): State<SharedState>,
    _auth: AuthDevice,
) -> Result<Json<Vec<Project>>, ApiError> {
    Ok(Json(state.core.list_projects().await?))
}

pub async fn create_project(
    State(state): State<SharedState>,
    auth: AuthDevice,
    Json(req): Json<CreateProjectRequest>,
) -> Result<(StatusCode, Json<Project>), ApiError> {
    let project = state.core.create_project(req).await?;
    state
        .core
        .audit(
            Some(&auth.0.id),
            "project.created",
            &format!("{} {}", project.id, project.path),
        )
        .await;
    Ok((StatusCode::CREATED, Json(project)))
}

pub async fn delete_project(
    State(state): State<SharedState>,
    auth: AuthDevice,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let deleted = state.core.delete_project(&id).await?;
    if !deleted {
        return Err(ApiError::NotFound(format!("project {id}")));
    }
    state.core.audit(Some(&auth.0.id), "project.deleted", &id).await;
    Ok(Json(json!({ "deleted": true, "id": id })))
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

pub async fn list_sessions(
    State(state): State<SharedState>,
    _auth: AuthDevice,
    Query(query): Query<SessionListQuery>,
) -> Result<Json<Vec<SessionView>>, ApiError> {
    Ok(Json(
        state
            .core
            .sessions
            .list_sessions_filtered(
                query.q.as_deref(),
                query.status.as_deref(),
                query.limit,
            )
            .await?,
    ))
}

pub async fn create_session(
    State(state): State<SharedState>,
    auth: AuthDevice,
    Json(req): Json<CreateSessionRequest>,
) -> Result<(StatusCode, Json<SessionView>), ApiError> {
    let view = state.core.create_session(req).await?;
    state
        .core
        .audit(
            Some(&auth.0.id),
            "session.created",
            &format!("{} agent={} cwd={}", view.id, view.agent, view.cwd),
        )
        .await;
    Ok((StatusCode::CREATED, Json(view)))
}

pub async fn get_session(
    State(state): State<SharedState>,
    _auth: AuthDevice,
    Path(id): Path<String>,
) -> Result<Json<SessionView>, ApiError> {
    Ok(Json(state.core.sessions.get_session(&id).await?))
}

pub async fn delete_session(
    State(state): State<SharedState>,
    auth: AuthDevice,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    state.core.sessions.delete_session(&id).await?;
    state.core.audit(Some(&auth.0.id), "session.deleted", &id).await;
    Ok(Json(json!({ "deleted": true, "id": id })))
}

pub async fn stop_session(
    State(state): State<SharedState>,
    _auth: AuthDevice,
    Path(id): Path<String>,
) -> Result<Json<SessionView>, ApiError> {
    Ok(Json(state.core.sessions.stop_session(&id).await?))
}

pub async fn interrupt_session(
    State(state): State<SharedState>,
    _auth: AuthDevice,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    state.core.sessions.interrupt(&id).await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn send_message(
    State(state): State<SharedState>,
    _auth: AuthDevice,
    Path(id): Path<String>,
    Json(req): Json<SendMessageRequest>,
) -> Result<Json<Value>, ApiError> {
    state.core.sessions.send_message(&id, &req.text).await?;
    Ok(Json(json!({ "ok": true, "queued": true })))
}

pub async fn respond_approval(
    State(state): State<SharedState>,
    auth: AuthDevice,
    Path((id, request_id)): Path<(String, String)>,
    Json(req): Json<ApprovalDecisionRequest>,
) -> Result<Json<Value>, ApiError> {
    state
        .core
        .sessions
        .respond_approval(&id, &request_id, req.decision, Some(auth.0.id.clone()))
        .await?;
    state
        .core
        .audit(
            Some(&auth.0.id),
            "approval.responded",
            &format!(
                "session={id} request={request_id} decision={}",
                req.decision.as_str()
            ),
        )
        .await;
    Ok(Json(json!({ "ok": true })))
}

pub async fn list_events(
    State(state): State<SharedState>,
    _auth: AuthDevice,
    Path(id): Path<String>,
    Query(query): Query<EventsQuery>,
) -> Result<Json<EventPage>, ApiError> {
    let page = state
        .core
        .sessions
        .list_events(
            &id,
            query.since_seq.unwrap_or(0),
            query.limit.unwrap_or(200).clamp(1, 2000),
        )
        .await?;
    Ok(Json(page))
}

pub async fn session_diff(
    State(state): State<SharedState>,
    _auth: AuthDevice,
    Path(id): Path<String>,
) -> Result<Json<GitDiffView>, ApiError> {
    let session = state.core.sessions.get_session(&id).await?;
    Ok(Json(state.core.workspace.git_overview(&session.cwd).await?))
}

pub async fn session_files(
    State(state): State<SharedState>,
    _auth: AuthDevice,
    Path(id): Path<String>,
    Query(query): Query<PathQuery>,
) -> Result<Json<FileListing>, ApiError> {
    let session = state.core.sessions.get_session(&id).await?;
    let path = query.path.unwrap_or_default();
    Ok(Json(
        state.core.workspace.list_dir(&path, Some(&session.cwd)).await?,
    ))
}

pub async fn session_file_content(
    State(state): State<SharedState>,
    _auth: AuthDevice,
    Path(id): Path<String>,
    Query(query): Query<PathQuery>,
) -> Result<Json<FileContent>, ApiError> {
    let session = state.core.sessions.get_session(&id).await?;
    let path = query
        .path
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| ApiError::BadRequest("path is required".into()))?;
    let max = state
        .core
        .config
        .max_file_bytes
        .min(query.max_bytes.unwrap_or(usize::MAX).max(1));
    Ok(Json(
        state
            .core
            .workspace
            .read_file(&path, Some(&session.cwd), max)
            .await?,
    ))
}

// ---------------------------------------------------------------------------
// Model gateway
// ---------------------------------------------------------------------------

pub async fn list_providers(
    State(state): State<SharedState>,
    _auth: AuthDevice,
) -> Result<Json<Vec<ProviderView>>, ApiError> {
    Ok(Json(state.core.gateway.list().await?))
}

pub async fn create_provider(
    State(state): State<SharedState>,
    auth: AuthDevice,
    Json(req): Json<ProviderRequest>,
) -> Result<(StatusCode, Json<ProviderView>), ApiError> {
    let view = state.core.gateway.create(req).await?;
    state
        .core
        .audit(
            Some(&auth.0.id),
            "provider.created",
            &format!("{} {} ({})", view.id, view.name, view.base_url),
        )
        .await;
    Ok((StatusCode::CREATED, Json(view)))
}

pub async fn update_provider(
    State(state): State<SharedState>,
    auth: AuthDevice,
    Path(id): Path<String>,
    Json(req): Json<ProviderRequest>,
) -> Result<Json<ProviderView>, ApiError> {
    let view = state.core.gateway.update(&id, req).await?;
    state
        .core
        .audit(
            Some(&auth.0.id),
            "provider.updated",
            &format!("{} {}", view.id, view.name),
        )
        .await;
    Ok(Json(view))
}

pub async fn delete_provider(
    State(state): State<SharedState>,
    auth: AuthDevice,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let deleted = state.core.gateway.delete(&id).await?;
    if !deleted {
        return Err(ApiError::NotFound(format!("provider {id}")));
    }
    state.core.audit(Some(&auth.0.id), "provider.deleted", &id).await;
    Ok(Json(json!({ "deleted": true, "id": id })))
}

pub async fn test_provider(
    State(state): State<SharedState>,
    auth: AuthDevice,
    Path(id): Path<String>,
) -> Result<Json<ProviderTestResult>, ApiError> {
    let result = state.core.gateway.test(&id).await?;
    state
        .core
        .audit(
            Some(&auth.0.id),
            "provider.tested",
            &format!("{id} ok={} models={}", result.ok, result.models.len()),
        )
        .await;
    Ok(Json(result))
}

pub async fn provider_models(
    State(state): State<SharedState>,
    _auth: AuthDevice,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let models = state.core.gateway.fetch_models(&id).await?;
    Ok(Json(json!({ "provider_id": id, "models": models })))
}

// ---------------------------------------------------------------------------
// Observability
// ---------------------------------------------------------------------------

pub async fn usage(
    State(state): State<SharedState>,
    _auth: AuthDevice,
) -> Result<Json<UsageSummary>, ApiError> {
    Ok(Json(
        state
            .core
            .store
            .usage_summary()
            .await
            .map_err(agentbridge_core::CoreError::from)?,
    ))
}

pub async fn audit(
    State(state): State<SharedState>,
    _auth: AuthDevice,
    Query(query): Query<AuditQuery>,
) -> Result<Json<Vec<AuditEntry>>, ApiError> {
    let limit = query.limit.unwrap_or(100).clamp(1, 1000);
    Ok(Json(
        state
            .core
            .store
            .list_audit(limit)
            .await
            .map_err(agentbridge_core::CoreError::from)?,
    ))
}
