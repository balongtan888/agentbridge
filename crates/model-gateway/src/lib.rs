//! Model Gateway.
//!
//! Manages LLM provider configuration (OpenAI, Anthropic, Gemini, DeepSeek,
//! Qwen, any OpenAI-compatible endpoint, custom):
//!
//! * provider CRUD with API keys encrypted at rest (AES-256-GCM via `SecretBox`),
//! * live model listing (`GET {base_url}/models`) and connectivity tests,
//! * simple routing (pick an enabled provider by id or by kind).
//!
//! Model API access is kept strictly separate from agent CLI authorization:
//! an API key stored here is never used to authenticate an agent CLI session.

use std::sync::Arc;
use std::time::{Duration, Instant};

use agentbridge_protocol::{ProviderKind, ProviderRequest, ProviderTestResult, ProviderView};
use agentbridge_security::{hint_secret, SecretBox};
use agentbridge_storage::{now_iso, ProviderRow, StorageError, Store};

#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    #[error("provider not found: {0}")]
    NotFound(String),
    #[error("invalid provider configuration: {0}")]
    Invalid(String),
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("security error: {0}")]
    Security(#[from] agentbridge_security::SecurityError),
    #[error("request failed: {0}")]
    Http(String),
    #[error("provider returned {status}: {message}")]
    Upstream { status: u16, message: String },
}

#[derive(Debug, Clone)]
pub struct Route {
    pub provider: ProviderView,
    pub base_url: String,
    pub model: Option<String>,
}

/// Upper bound for a provider `/models` response body. A compromised or
/// misbehaving endpoint must not be able to exhaust host memory with one reply.
const MAX_PROVIDER_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

pub struct ModelGateway {
    store: Arc<Store>,
    secret_box: Arc<SecretBox>,
    http: reqwest::Client,
}

impl ModelGateway {
    pub fn new(store: Arc<Store>, secret_box: Arc<SecretBox>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("AgentBridge/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            store,
            secret_box,
            http,
        }
    }

    pub async fn list(&self) -> Result<Vec<ProviderView>, GatewayError> {
        Ok(self
            .store
            .list_providers()
            .await?
            .iter()
            .map(|p| p.to_view())
            .collect())
    }

    pub async fn get(&self, id: &str) -> Result<ProviderView, GatewayError> {
        let row = self
            .store
            .get_provider(id)
            .await?
            .ok_or_else(|| GatewayError::NotFound(id.to_string()))?;
        Ok(row.to_view())
    }

    pub async fn create(&self, req: ProviderRequest) -> Result<ProviderView, GatewayError> {
        let name = req.name.trim().to_string();
        if name.is_empty() {
            return Err(GatewayError::Invalid("name is required".into()));
        }
        let base_url = resolve_base_url(req.kind, req.base_url.as_deref())?;
        let now = now_iso();
        let (api_key_enc, api_key_hint) = match req.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
            Some(key) => {
                let key = key.trim();
                (
                    Some(self.secret_box.encrypt(key.as_bytes())?),
                    Some(hint_secret(key)),
                )
            }
            None => (None, None),
        };
        let row = ProviderRow {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            kind: req.kind,
            base_url,
            api_key_enc,
            api_key_hint,
            models: req.models.unwrap_or_default(),
            enabled: req.enabled.unwrap_or(true),
            created_at: now.clone(),
            updated_at: now,
        };
        self.store.insert_provider(&row).await?;
        Ok(row.to_view())
    }

    pub async fn update(&self, id: &str, req: ProviderRequest) -> Result<ProviderView, GatewayError> {
        let mut row = self
            .store
            .get_provider(id)
            .await?
            .ok_or_else(|| GatewayError::NotFound(id.to_string()))?;
        if !req.name.trim().is_empty() {
            row.name = req.name.trim().to_string();
        }
        let kind_changed = req.kind != row.kind;
        let base_url = match req.base_url.as_deref() {
            Some(raw) => resolve_base_url(req.kind, Some(raw))?,
            // Omitted base_url keeps a custom URL only when the provider kind
            // did not change; switching kinds must pick the new kind's default
            // (or fail for kinds without a default) instead of silently
            // pointing Anthropic/Gemini at the old OpenAI endpoint.
            None if !kind_changed => row.base_url.clone(),
            None => resolve_base_url(req.kind, None)?,
        };
        row.kind = req.kind;
        row.base_url = base_url;
        match req.api_key {
            Some(key) if key.trim().is_empty() => {
                row.api_key_enc = None;
                row.api_key_hint = None;
            }
            Some(key) => {
                let key = key.trim();
                row.api_key_enc = Some(self.secret_box.encrypt(key.as_bytes())?);
                row.api_key_hint = Some(hint_secret(key));
            }
            None => {}
        }
        if let Some(models) = req.models {
            row.models = models;
        }
        if let Some(enabled) = req.enabled {
            row.enabled = enabled;
        }
        row.updated_at = now_iso();
        self.store.save_provider(&row).await?;
        Ok(row.to_view())
    }

    pub async fn delete(&self, id: &str) -> Result<bool, GatewayError> {
        Ok(self.store.delete_provider(id).await?)
    }

    /// Decrypt the stored API key (server-side only; never returned by the API).
    pub async fn decrypted_key(&self, id: &str) -> Result<Option<String>, GatewayError> {
        let row = self
            .store
            .get_provider(id)
            .await?
            .ok_or_else(|| GatewayError::NotFound(id.to_string()))?;
        match row.api_key_enc {
            Some(enc) => {
                let bytes = self.secret_box.decrypt(&enc)?;
                String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|_| GatewayError::Invalid("stored API key is not valid UTF-8".into()))
            }
            None => Ok(None),
        }
    }

    fn apply_auth(
        &self,
        builder: reqwest::RequestBuilder,
        kind: ProviderKind,
        key: Option<&str>,
    ) -> reqwest::RequestBuilder {
        match (kind, key) {
            (ProviderKind::Anthropic, Some(k)) => builder
                .header("x-api-key", k)
                .header("anthropic-version", "2023-06-01"),
            (_, Some(k)) => builder.bearer_auth(k),
            (_, None) => builder,
        }
    }

    /// `GET {base_url}/models` — returns the list of model ids advertised by the provider.
    pub async fn fetch_models(&self, id: &str) -> Result<Vec<String>, GatewayError> {
        let row = self
            .store
            .get_provider(id)
            .await?
            .ok_or_else(|| GatewayError::NotFound(id.to_string()))?;
        let key = self.decrypted_key(id).await?;
        let url = format!("{}/models", row.base_url.trim_end_matches('/'));
        let req = self.apply_auth(self.http.get(&url), row.kind, key.as_deref());
        let mut resp = req.send().await.map_err(|e| GatewayError::Http(e.to_string()))?;
        let status = resp.status();
        if let Some(len) = resp.content_length() {
            if len > MAX_PROVIDER_RESPONSE_BYTES as u64 {
                return Err(GatewayError::Http(format!(
                    "provider response exceeds {MAX_PROVIDER_RESPONSE_BYTES} byte limit"
                )));
            }
        }
        let mut body_bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| GatewayError::Http(e.to_string()))? {
            if body_bytes.len().saturating_add(chunk.len()) > MAX_PROVIDER_RESPONSE_BYTES {
                return Err(GatewayError::Http(format!(
                    "provider response exceeds {MAX_PROVIDER_RESPONSE_BYTES} byte limit"
                )));
            }
            body_bytes.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            let body = String::from_utf8_lossy(&body_bytes);
            return Err(GatewayError::Upstream {
                status: status.as_u16(),
                message: summarize_error(&body),
            });
        }
        let json: serde_json::Value = serde_json::from_slice(&body_bytes)
            .map_err(|e| GatewayError::Http(format!("invalid JSON from provider: {e}")))?;
        Ok(extract_model_ids(&json))
    }

    /// Test connectivity + list models, and persist the discovered models on success.
    pub async fn test(&self, id: &str) -> Result<ProviderTestResult, GatewayError> {
        let started = Instant::now();
        let result = self.fetch_models(id).await;
        let latency_ms = started.elapsed().as_millis() as u64;
        match result {
            Ok(models) => {
                if let Some(mut row) = self.store.get_provider(id).await? {
                    if !models.is_empty() {
                        row.models = models.clone();
                        row.updated_at = now_iso();
                        let _ = self.store.save_provider(&row).await;
                    }
                }
                Ok(ProviderTestResult {
                    ok: true,
                    message: format!("Connected — {} models available", models.len()),
                    latency_ms,
                    models,
                })
            }
            // A missing provider is a caller error, not a failed connectivity test.
            Err(GatewayError::NotFound(id)) => Err(GatewayError::NotFound(id)),
            Err(e) => Ok(ProviderTestResult {
                ok: false,
                message: e.to_string(),
                latency_ms,
                models: vec![],
            }),
        }
    }

    /// Prefer an enabled provider of the exact kind; only fall back to a
    /// generic OpenAI-compatible provider when no exact match exists.
    pub async fn resolve_for_kind(&self, kind: ProviderKind) -> Result<Route, GatewayError> {
        let providers = self.store.list_providers().await?;
        let exact = providers.iter().position(|p| p.enabled && p.kind == kind);
        let fallback = if exact.is_none() && kind != ProviderKind::OpenAiCompatible {
            providers
                .iter()
                .position(|p| p.enabled && p.kind == ProviderKind::OpenAiCompatible)
        } else {
            None
        };
        let row = exact
            .or(fallback)
            .map(|i| providers[i].clone())
            .ok_or_else(|| GatewayError::NotFound(format!("no enabled provider for {}", kind.label())))?;
        Ok(Route {
            base_url: row.base_url.clone(),
            provider: row.to_view(),
            model: None,
        })
    }

    /// Route to a specific provider (must be enabled) with an optional model override.
    pub async fn route(&self, provider_id: &str, model: Option<&str>) -> Result<Route, GatewayError> {
        let row = self
            .store
            .get_provider(provider_id)
            .await?
            .ok_or_else(|| GatewayError::NotFound(provider_id.to_string()))?;
        if !row.enabled {
            return Err(GatewayError::Invalid(format!(
                "provider `{}` is disabled",
                row.name
            )));
        }
        Ok(Route {
            base_url: row.base_url.clone(),
            provider: row.to_view(),
            model: model.map(String::from),
        })
    }
}

fn resolve_base_url(kind: ProviderKind, provided: Option<&str>) -> Result<String, GatewayError> {
    if let Some(url) = provided.map(|u| u.trim()).filter(|u| !u.is_empty()) {
        let Some(after_scheme) = url
            .strip_prefix("http://")
            .or_else(|| url.strip_prefix("https://"))
        else {
            return Err(GatewayError::Invalid(
                "base_url must start with http:// or https://".into(),
            ));
        };
        if after_scheme.is_empty() || after_scheme.starts_with('/') {
            return Err(GatewayError::Invalid(
                "base_url must include a host after the scheme".into(),
            ));
        }
        let parsed = reqwest::Url::parse(url).map_err(|e| {
            GatewayError::Invalid(format!(
                "base_url must be a valid http:// or https:// URL: {e}"
            ))
        })?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err(GatewayError::Invalid(
                "base_url must be a valid http:// or https:// URL".into(),
            ));
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(GatewayError::Invalid(
                "base_url must not contain a query string or fragment".into(),
            ));
        }
        return Ok(url.trim_end_matches('/').to_string());
    }
    kind.default_base_url()
        .map(String::from)
        .ok_or_else(|| GatewayError::Invalid("base_url is required for this provider kind".into()))
}

fn extract_model_ids(json: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = json.get("data").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                out.push(id.to_string());
            }
        }
    } else if let Some(arr) = json.get("models").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(id) = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(|v| v.as_str())
            {
                out.push(id.to_string());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn summarize_error(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return "empty response".into();
    }
    let snippet: String = trimmed.chars().take(300).collect();
    snippet
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;

    async fn mock_models() -> Json<serde_json::Value> {
        Json(json!({"object":"list","data":[{"id":"model-b"},{"id":"model-a"}]}))
    }

    async fn spawn_mock() -> String {
        let app = Router::new().route("/v1/models", get(mock_models));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}/v1")
    }

    #[tokio::test]
    async fn provider_crud_encryption_and_test() {
        let store = Arc::new(Store::open_in_memory().await.unwrap());
        let sb = Arc::new(SecretBox::new(&[9u8; 32]).unwrap());
        let gw = ModelGateway::new(store.clone(), sb.clone());
        let base = spawn_mock().await;

        let view = gw
            .create(ProviderRequest {
                name: "Mock".into(),
                kind: ProviderKind::OpenAiCompatible,
                base_url: Some(base.clone()),
                api_key: Some("sk-secret-key-123456".into()),
                models: None,
                enabled: None,
            })
            .await
            .unwrap();
        assert!(view.has_api_key);
        assert_eq!(view.api_key_hint.as_deref(), Some("sk-s…3456"));
        assert!(!serde_json::to_string(&view)
            .unwrap()
            .contains("sk-secret-key-123456"));

        // Key is encrypted at rest.
        let row = store.get_provider(&view.id).await.unwrap().unwrap();
        let enc = row.api_key_enc.clone().unwrap();
        assert!(!enc.contains("secret"));
        assert_eq!(
            gw.decrypted_key(&view.id).await.unwrap().as_deref(),
            Some("sk-secret-key-123456")
        );

        let res = gw.test(&view.id).await.unwrap();
        assert!(res.ok, "test failed: {}", res.message);
        assert_eq!(res.models, vec!["model-a".to_string(), "model-b".to_string()]);
        // Models persisted.
        assert_eq!(gw.get(&view.id).await.unwrap().models.len(), 2);

        // routing
        let route = gw.route(&view.id, Some("model-a")).await.unwrap();
        assert_eq!(route.model.as_deref(), Some("model-a"));
        let by_kind = gw.resolve_for_kind(ProviderKind::OpenAiCompatible).await.unwrap();
        assert_eq!(by_kind.provider.id, view.id);

        // update without touching key keeps it; empty key clears it.
        let updated = gw
            .update(
                &view.id,
                ProviderRequest {
                    name: "Mock2".into(),
                    kind: ProviderKind::OpenAiCompatible,
                    base_url: Some(base.clone()),
                    api_key: None,
                    models: None,
                    enabled: Some(false),
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.name, "Mock2");
        assert!(updated.has_api_key);
        assert!(!updated.enabled);
        assert!(gw.route(&view.id, None).await.is_err()); // disabled

        // Switching provider kind without an explicit base_url must adopt
        // the new kind's default instead of keeping the old OpenAI URL.
        let switched = gw
            .update(
                &view.id,
                ProviderRequest {
                    name: "Mock".into(),
                    kind: ProviderKind::Anthropic,
                    base_url: None,
                    api_key: None,
                    models: None,
                    enabled: Some(true),
                },
            )
            .await
            .unwrap();
        assert_eq!(switched.kind, ProviderKind::Anthropic);
        assert_eq!(switched.base_url, "https://api.anthropic.com/v1");
        assert!(switched.has_api_key, "omitted api_key must keep the stored key");

        // A kind without a default URL (Custom) cannot silently reuse the old
        // endpoint when base_url is omitted; the stored provider stays intact.
        let err = gw
            .update(
                &view.id,
                ProviderRequest {
                    name: "Mock".into(),
                    kind: ProviderKind::Custom,
                    base_url: None,
                    api_key: None,
                    models: None,
                    enabled: None,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, GatewayError::Invalid(_)), "{err}");
        let intact = gw.get(&view.id).await.unwrap();
        assert_eq!(intact.kind, ProviderKind::Anthropic);
        assert_eq!(intact.base_url, "https://api.anthropic.com/v1");

        // 404-ish error path: provider pointing at a dead path
        let bad = gw
            .create(ProviderRequest {
                name: "Bad".into(),
                kind: ProviderKind::Custom,
                base_url: Some(format!("{base}/nope")),
                api_key: None,
                models: None,
                enabled: None,
            })
            .await
            .unwrap();
        let res = gw.test(&bad.id).await.unwrap();
        assert!(!res.ok);

        assert!(gw.delete(&view.id).await.unwrap());
        assert!(matches!(gw.get(&view.id).await, Err(GatewayError::NotFound(_))));
    }

    #[test]
    fn base_url_resolution() {
        assert_eq!(
            resolve_base_url(ProviderKind::OpenAi, None).unwrap(),
            "https://api.openai.com/v1"
        );
        assert!(resolve_base_url(ProviderKind::Custom, None).is_err());
        assert!(resolve_base_url(ProviderKind::Custom, Some("ftp://x")).is_err());
        for bad in [
            "http://",
            "https://",
            "https:///v1",
            "http://exa mple.com/v1",
            "https://?x=1",
            "https://example.com/v1?x=1",
            "https://example.com/v1#frag",
        ] {
            assert!(
                resolve_base_url(ProviderKind::Custom, Some(bad)).is_err(),
                "malformed base_url must be rejected: {bad:?}"
            );
        }
        assert_eq!(
            resolve_base_url(ProviderKind::Custom, Some(" https://example.com/v1/// ")).unwrap(),
            "https://example.com/v1"
        );
    }

    #[tokio::test]
    async fn resolve_for_kind_prefers_exact_provider_over_compatible() {
        let store = Arc::new(Store::open_in_memory().await.unwrap());
        let sb = Arc::new(SecretBox::new(&[7u8; 32]).unwrap());
        let gw = ModelGateway::new(store, sb);

        let compatible = gw
            .create(ProviderRequest {
                name: "Compat".into(),
                kind: ProviderKind::OpenAiCompatible,
                base_url: Some("https://compat.example/v1".into()),
                api_key: None,
                models: None,
                enabled: Some(true),
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let anthropic = gw
            .create(ProviderRequest {
                name: "Anthropic".into(),
                kind: ProviderKind::Anthropic,
                base_url: None,
                api_key: None,
                models: None,
                enabled: Some(true),
            })
            .await
            .unwrap();

        let exact = gw.resolve_for_kind(ProviderKind::Anthropic).await.unwrap();
        assert_eq!(exact.provider.id, anthropic.id);
        assert_eq!(exact.base_url, "https://api.anthropic.com/v1");

        let fallback = gw.resolve_for_kind(ProviderKind::Gemini).await.unwrap();
        assert_eq!(fallback.provider.id, compatible.id);
        assert_eq!(fallback.base_url, "https://compat.example/v1");
    }

    #[tokio::test]
    async fn fetch_models_rejects_oversized_provider_response() {
        async fn huge_models() -> String {
            "x".repeat(MAX_PROVIDER_RESPONSE_BYTES + 1024)
        }
        let app = Router::new().route("/models", get(huge_models));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let store = Arc::new(Store::open_in_memory().await.unwrap());
        let sb = Arc::new(SecretBox::new(&[3u8; 32]).unwrap());
        let gw = ModelGateway::new(store, sb);
        let view = gw
            .create(ProviderRequest {
                name: "Huge".into(),
                kind: ProviderKind::Custom,
                base_url: Some(format!("http://{addr}")),
                api_key: None,
                models: None,
                enabled: None,
            })
            .await
            .unwrap();
        let err = gw.fetch_models(&view.id).await.unwrap_err();
        assert!(
            matches!(err, GatewayError::Http(ref m) if m.contains("exceeds")),
            "oversized provider reply must be rejected, got {err:?}"
        );
    }
}
