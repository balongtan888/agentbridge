//! REST client built on `gloo-net` (fetch API).

use leptos::prelude::*;

use gloo_net::http::{Request, RequestBuilder};
use serde::de::DeserializeOwned;
use serde::Serialize;

use agentbridge_protocol::*;

use crate::store::{AppStore, Route};
use crate::ws;

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

// ---------------------------------------------------------------------------
// Browser storage & URL helpers
// ---------------------------------------------------------------------------

pub fn storage_get(key: &str) -> Option<String> {
    let storage = web_sys::window()?.local_storage().ok()??;
    storage.get_item(key).ok()?
}

pub fn storage_set(key: &str, value: &str) {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.set_item(key, value);
    }
}

pub fn storage_remove(key: &str) {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.remove_item(key);
    }
}

/// Read a query-string parameter such as `?pair=ABCD-EFGH`.
pub fn query_param(name: &str) -> Option<String> {
    let search = web_sys::window()?.location().search().ok()?;
    for part in search.trim_start_matches('?').split('&') {
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        if k == name && !v.is_empty() {
            return Some(v.to_string());
        }
    }
    None
}

/// Clear credentials and return to the pairing screen.
pub fn logout(store: AppStore) {
    storage_remove("agentbridge_token");
    store.ws_gen.update(|g| *g += 1);
    store.ws_connected.set(false);
    store.ws_connecting.set(false);
    store.current_sub.set(None);
    store.detail.set(None);
    store.events.set(Vec::new());
    store.sessions.set(Vec::new());
    store.devices.set(Vec::new());
    store.providers.set(Vec::new());
    store.projects.set(Vec::new());
    store.usage.set(None);
    store.me.set(None);
    store.token.set(None);
    store.route.set(Route::Sessions);
}

// ---------------------------------------------------------------------------
// Core request helpers
// ---------------------------------------------------------------------------

fn with_auth(builder: RequestBuilder, token: Option<&str>) -> RequestBuilder {
    match token {
        Some(t) => builder.header("Authorization", &format!("Bearer {t}")),
        None => builder,
    }
}

fn error_from_body(status: u16, body: &str) -> ApiError {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(m) = v.pointer("/error/message").and_then(|m| m.as_str()) {
            return ApiError { status, message: m.to_string() };
        }
    }
    let text = body.trim();
    if text.is_empty() {
        ApiError { status, message: format!("HTTP {status}") }
    } else {
        ApiError { status, message: format!("HTTP {status}: {}", crate::format::truncate(text, 160)) }
    }
}

async fn handle<T: DeserializeOwned>(resp: gloo_net::http::Response) -> Result<T, ApiError> {
    let status = resp.status();
    let text = resp.text().await.map_err(|e| ApiError { status: 0, message: format!("读取响应失败: {e}") })?;
    if (200..300).contains(&status) {
        serde_json::from_str::<T>(&text).map_err(|e| ApiError { status, message: format!("解析响应失败: {e}") })
    } else {
        Err(error_from_body(status, &text))
    }
}

fn net_err(e: gloo_net::Error) -> ApiError {
    ApiError { status: 0, message: format!("网络错误: {e}") }
}

pub async fn api_get<T: DeserializeOwned>(token: Option<&str>, path: &str) -> Result<T, ApiError> {
    let resp = with_auth(Request::get(path), token).send().await.map_err(net_err)?;
    handle(resp).await
}

pub async fn api_post<B: Serialize, T: DeserializeOwned>(token: Option<&str>, path: &str, body: &B) -> Result<T, ApiError> {
    let builder = with_auth(Request::post(path), token);
    let req = builder.json(body).map_err(|e| ApiError { status: 0, message: format!("请求序列化失败: {e}") })?;
    let resp = req.send().await.map_err(net_err)?;
    handle(resp).await
}

pub async fn api_post_empty<T: DeserializeOwned>(token: Option<&str>, path: &str) -> Result<T, ApiError> {
    let resp = with_auth(Request::post(path), token).send().await.map_err(net_err)?;
    handle(resp).await
}

pub async fn api_patch<B: Serialize, T: DeserializeOwned>(token: Option<&str>, path: &str, body: &B) -> Result<T, ApiError> {
    let builder = with_auth(Request::patch(path), token);
    let req = builder.json(body).map_err(|e| ApiError { status: 0, message: format!("请求序列化失败: {e}") })?;
    let resp = req.send().await.map_err(net_err)?;
    handle(resp).await
}

pub async fn api_delete<T: DeserializeOwned>(token: Option<&str>, path: &str) -> Result<T, ApiError> {
    let resp = with_auth(Request::delete(path), token).send().await.map_err(net_err)?;
    handle(resp).await
}

// ---------------------------------------------------------------------------
// Data refresh helpers (each spawns its own task and updates the store)
// ---------------------------------------------------------------------------

fn token_of(store: AppStore) -> Option<String> {
    store.token.get_untracked()
}

fn fail(store: AppStore, e: ApiError, what: &str) {
    if e.status == 401 {
        logout(store);
        store.notify("登录已失效，请重新配对");
    } else {
        store.notify(format!("{what}失败: {}", e.message));
    }
}

pub fn refresh_all(store: AppStore) {
    wasm_bindgen_futures::spawn_local(async move {
        let Some(token) = token_of(store) else { return };
        match api_get::<serde_json::Value>(Some(&token), "/api/v1/me").await {
            Ok(v) => {
                if let Ok(dev) = serde_json::from_value::<DeviceView>(v["device"].clone()) {
                    store.me.set(Some(dev));
                }
                if let Ok(srv) = serde_json::from_value::<ServerInfo>(v["server"].clone()) {
                    store.server.set(Some(srv));
                }
            }
            Err(e) => {
                if e.status == 401 {
                    logout(store);
                    store.notify("登录已失效，请重新配对");
                    return;
                }
            }
        }
        refresh_sessions(store);
        refresh_devices(store);
        refresh_providers(store);
        refresh_projects(store);
        refresh_agents(store);
        refresh_usage(store);
    });
}

pub fn refresh_sessions(store: AppStore) {
    wasm_bindgen_futures::spawn_local(async move {
        let Some(token) = token_of(store) else { return };
        match api_get::<Vec<SessionView>>(Some(&token), "/api/v1/sessions").await {
            Ok(list) => store.sessions.set(list),
            Err(e) => fail(store, e, "加载会话"),
        }
    });
}

pub fn refresh_agents(store: AppStore) {
    wasm_bindgen_futures::spawn_local(async move {
        let Some(token) = token_of(store) else { return };
        match api_get::<Vec<AgentProbeView>>(Some(&token), "/api/v1/agents").await {
            Ok(list) => store.agents.set(list),
            Err(e) => fail(store, e, "探测 Agent"),
        }
    });
}

pub fn refresh_devices(store: AppStore) {
    wasm_bindgen_futures::spawn_local(async move {
        let Some(token) = token_of(store) else { return };
        match api_get::<Vec<DeviceView>>(Some(&token), "/api/v1/devices").await {
            Ok(list) => store.devices.set(list),
            Err(e) => fail(store, e, "加载设备"),
        }
    });
}

pub fn refresh_providers(store: AppStore) {
    wasm_bindgen_futures::spawn_local(async move {
        let Some(token) = token_of(store) else { return };
        match api_get::<Vec<ProviderView>>(Some(&token), "/api/v1/providers").await {
            Ok(list) => store.providers.set(list),
            Err(e) => fail(store, e, "加载模型供应商"),
        }
    });
}

pub fn refresh_projects(store: AppStore) {
    wasm_bindgen_futures::spawn_local(async move {
        let Some(token) = token_of(store) else { return };
        match api_get::<Vec<Project>>(Some(&token), "/api/v1/projects").await {
            Ok(list) => store.projects.set(list),
            Err(e) => fail(store, e, "加载项目"),
        }
    });
}

pub fn refresh_usage(store: AppStore) {
    wasm_bindgen_futures::spawn_local(async move {
        let Some(token) = token_of(store) else { return };
        match api_get::<UsageSummary>(Some(&token), "/api/v1/usage").await {
            Ok(summary) => store.usage.set(Some(summary)),
            Err(e) => fail(store, e, "加载用量"),
        }
    });
}

#[allow(dead_code)]
fn _keep_ws_used() {
    let _ = ws::ws_url("x");
}