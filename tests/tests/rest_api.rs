//! REST API surface tests: public endpoints, pairing, auth, devices, projects,
//! workspace file/diff endpoints, session lifecycle validation, model gateway
//! providers (with a mock upstream), usage and audit.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use agentbridge_integration_tests::*;
use agentbridge_protocol::*;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

type SeenHeaders = Arc<Mutex<HashMap<String, String>>>;

async fn spawn_mock_upstream() -> (String, SeenHeaders) {
    let seen: SeenHeaders = Arc::new(Mutex::new(HashMap::new()));
    async fn models(State(seen): State<SeenHeaders>, headers: HeaderMap) -> Json<Value> {
        let mut map = seen.lock().unwrap();
        for (k, v) in headers.iter() {
            if let Ok(v) = v.to_str() {
                map.insert(k.as_str().to_ascii_lowercase(), v.to_string());
            }
        }
        Json(json!({"object": "list", "data": [{"id": "model-a"}, {"id": "model-b"}]}))
    }
    let app = Router::new()
        .route("/v1/models", get(models))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/v1"), seen)
}

#[tokio::test(flavor = "multi_thread")]
async fn public_endpoints_and_pairing() {
    let srv = TestServer::start(TestOptions::default()).await;

    // health
    let resp = srv
        .http
        .get(format!("{}/api/v1/health", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let health: Value = resp.json().await.unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["service"], "AgentBridge");
    assert_eq!(health["protocol_version"], 1);

    // server info before any pair
    let (code, info) = srv.get("", "/api/v1/server/info").await;
    assert_eq!(code, 200);
    assert_eq!(info["paired"], false);
    assert_eq!(info["has_devices"], false);
    assert_eq!(info["name"], "AgentBridge");

    // invalid pairing code → 401
    let body = json!({"code": "AAAA-BBBB", "device_name": "手机"});
    let resp = srv
        .http
        .post(format!("{}/api/v1/pair", srv.base))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 401);

    // empty device name → 400
    let pairing = srv.state.core.create_pairing().await.unwrap();
    assert!(
        pairing.url.contains(&format!("?pair={}", pairing.code)),
        "pair url: {}",
        pairing.url
    );
    assert!(
        pairing.qr_svg.as_deref().unwrap_or("").contains("<svg"),
        "pairing should include an SVG QR code"
    );
    let resp = srv
        .http
        .post(format!("{}/api/v1/pair", srv.base))
        .json(&json!({"code": pairing.code, "device_name": "   "}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 400);

    // The code must still be usable after the rejected attempt (we never consumed it), case-insensitive.
    let messy = pairing.code.to_lowercase().replace('-', " ");
    let resp = srv
        .http
        .post(format!("{}/api/v1/pair", srv.base))
        .json(&json!({"code": messy, "device_name": "我的手机", "device_kind": "web"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let paired: PairResponse = resp.json().await.unwrap();
    assert_eq!(paired.device.name, "我的手机");
    assert!(paired.server.paired && paired.server.has_devices);

    // Same single-use code cannot be reused.
    let resp = srv
        .http
        .post(format!("{}/api/v1/pair", srv.base))
        .json(&json!({"code": pairing.code, "device_name": "第二台"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 401);

    // server info reflects paired state via bearer token
    let resp = srv
        .http
        .get(format!("{}/api/v1/server/info", srv.base))
        .bearer_auth(&paired.token)
        .send()
        .await
        .unwrap();
    let info: Value = resp.json().await.unwrap();
    assert_eq!(info["paired"], true);
    assert_eq!(info["has_devices"], true);

    // me endpoint
    let (code, me) = srv.get(&paired.token, "/api/v1/me").await;
    assert_eq!(code, 200);
    assert_eq!(me["device"]["id"], paired.device.id.as_str());
    assert_eq!(me["device"]["is_current"], true);
    assert_eq!(me["server"]["paired"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_required_for_private_endpoints() {
    let srv = TestServer::start(TestOptions::default()).await;
    for path in [
        "/api/v1/me",
        "/api/v1/devices",
        "/api/v1/agents",
        "/api/v1/projects",
        "/api/v1/sessions",
        "/api/v1/providers",
        "/api/v1/usage",
        "/api/v1/audit",
    ] {
        let (code, _) = srv.get("", path).await;
        assert_eq!(code, 401, "GET {path} without token");
        let (code, _) = srv.get("definitely-not-a-token", path).await;
        assert_eq!(code, 401, "GET {path} with bogus token");
    }
    // Pairing code endpoint is also private.
    let (code, _) = srv.post("", "/api/v1/devices/pairing-code", json!({})).await;
    assert_eq!(code, 401);
    // WebSocket without token is rejected.
    let res = tokio_tungstenite::connect_async(format!("ws://{}/ws", srv.addr)).await;
    assert!(res.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_code_endpoint_and_multi_device() {
    let srv = TestServer::start(TestOptions::default()).await;
    let first = srv.pair("手机").await;
    let (code, view) = srv
        .post(&first.token, "/api/v1/devices/pairing-code", json!({}))
        .await;
    assert_eq!(code, 200);
    let view: PairingCodeView = serde_json::from_value(view).unwrap();
    assert_eq!(view.code.len(), 9, "code should be XXXX-XXXX, got {}", view.code);
    assert!(view.url.ends_with(&format!("/?pair={}", view.code)));
    assert!(view.qr_svg.as_deref().unwrap().contains("<svg"));
    assert!(!view.expires_at.is_empty());

    // Pair a second device with the generated code.
    let resp = srv
        .http
        .post(format!("{}/api/v1/pair", srv.base))
        .json(&json!({"code": view.code, "device_name": "平板", "device_kind": "mobile"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let second: PairResponse = resp.json().await.unwrap();
    assert_eq!(second.device.kind, "mobile");

    let (_, list) = srv.get(&first.token, "/api/v1/devices").await;
    let devices: Vec<DeviceView> = serde_json::from_value(list).unwrap();
    assert_eq!(devices.len(), 2);
    let current: Vec<&DeviceView> = devices.iter().filter(|d| d.is_current).collect();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].id, first.device.id);

    // Revoking a non-existent device → 404.
    let status = srv
        .http
        .delete(format!("{}/api/v1/devices/nope", srv.base))
        .bearer_auth(&first.token)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    assert_eq!(status, 404);
    // Revoking the second device works and is idempotent (second call → not found).
    let status = srv
        .http
        .delete(format!("{}/api/v1/devices/{}", srv.base, second.device.id))
        .bearer_auth(&first.token)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    assert_eq!(status, 200);
    let status = srv
        .http
        .delete(format!("{}/api/v1/devices/{}", srv.base, second.device.id))
        .bearer_auth(&first.token)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    assert_eq!(status, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn projects_workspace_files_and_diff() {
    let srv = TestServer::start(TestOptions::default()).await;
    let paired = srv.pair("手机").await;
    let ws_root = srv.workspace.path();

    // Prepare a project directory with files inside the workspace.
    let proj_dir = ws_root.join("demo");
    std::fs::create_dir_all(proj_dir.join("src")).unwrap();
    std::fs::write(proj_dir.join("README.md"), "# Demo project\nhello agentbridge\n").unwrap();
    std::fs::write(proj_dir.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(proj_dir.join("binary.dat"), [0u8, 1, 2, 3, 4]).unwrap();

    // Create project (POST → 201).
    let resp = srv
        .http
        .post(format!("{}/api/v1/projects", srv.base))
        .bearer_auth(&paired.token)
        .json(&json!({"name": "演示项目", "path": proj_dir.to_string_lossy()}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 201);
    let project: Project = resp.json().await.unwrap();
    assert_eq!(project.name, "演示项目");

    // Outside the workspace root → 403.
    let (code, _) = srv
        .post(
            &paired.token,
            "/api/v1/projects",
            json!({"name": "越界", "path": "/etc"}),
        )
        .await;
    assert_eq!(code, 403);

    let (_, list) = srv.get(&paired.token, "/api/v1/projects").await;
    assert_eq!(list.as_array().unwrap().len(), 1);

    // Create a session from the project id.
    let resp = srv
        .http
        .post(format!("{}/api/v1/sessions", srv.base))
        .bearer_auth(&paired.token)
        .json(&json!({"agent": "codex", "project_id": project.id}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 201);
    let session: SessionView = resp.json().await.unwrap();
    assert_eq!(session.project_id.as_deref(), Some(project.id.as_str()));
    assert_eq!(
        std::fs::canonicalize(&session.cwd).unwrap(),
        std::fs::canonicalize(&proj_dir).unwrap()
    );

    // File listing at the session root.
    let (code, listing) = srv
        .get(&paired.token, &format!("/api/v1/sessions/{}/files", session.id))
        .await;
    assert_eq!(code, 200);
    let listing: FileListing = serde_json::from_value(listing).unwrap();
    assert_eq!(listing.path, ".");
    let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"README.md") && names.contains(&"src") && names.contains(&"binary.dat"));
    let src = listing.entries.iter().find(|e| e.name == "src").unwrap();
    assert!(src.is_dir);

    // Subdirectory listing.
    let path_q = urlencode("src");
    let (code, sub) = srv
        .get(
            &paired.token,
            &format!("/api/v1/sessions/{}/files?path={path_q}", session.id),
        )
        .await;
    assert_eq!(code, 200);
    let sub: FileListing = serde_json::from_value(sub).unwrap();
    assert_eq!(sub.entries.len(), 1);
    assert_eq!(sub.entries[0].path, "src/main.rs");

    // File content + truncation.
    let path_q = urlencode("README.md");
    let (code, content) = srv
        .get(
            &paired.token,
            &format!("/api/v1/sessions/{}/files/content?path={path_q}", session.id),
        )
        .await;
    assert_eq!(code, 200);
    let content: FileContent = serde_json::from_value(content).unwrap();
    assert!(content.content.contains("hello agentbridge"));
    assert!(!content.truncated);
    let (code, truncated) = srv
        .get(
            &paired.token,
            &format!(
                "/api/v1/sessions/{}/files/content?path={path_q}&max_bytes=5",
                session.id
            ),
        )
        .await;
    assert_eq!(code, 200);
    let truncated: FileContent = serde_json::from_value(truncated).unwrap();
    assert!(truncated.truncated);
    assert_eq!(truncated.content.len(), 5);

    // Binary file rejected (400), missing path (400), missing file (404).
    let (code, _) = srv
        .get(
            &paired.token,
            &format!("/api/v1/sessions/{}/files/content?path=binary.dat", session.id),
        )
        .await;
    assert_eq!(code, 400);
    let (code, _) = srv
        .get(
            &paired.token,
            &format!("/api/v1/sessions/{}/files/content", session.id),
        )
        .await;
    assert_eq!(code, 400);
    let (code, _) = srv
        .get(
            &paired.token,
            &format!("/api/v1/sessions/{}/files/content?path=missing.txt", session.id),
        )
        .await;
    assert_eq!(code, 404);

    // Path traversal attempts are rejected (403).
    for bad in ["../../etc/passwd", "/etc/passwd", "src/../../../etc/passwd"] {
        let q = urlencode(bad);
        let (code, body) = srv
            .get(
                &paired.token,
                &format!("/api/v1/sessions/{}/files?path={q}", session.id),
            )
            .await;
        assert_eq!(code, 403, "listing {bad}: {body}");
        let (code, body) = srv
            .get(
                &paired.token,
                &format!("/api/v1/sessions/{}/files/content?path={q}", session.id),
            )
            .await;
        assert_eq!(code, 403, "reading {bad}: {body}");
    }

    // Git overview (only when git is installed).
    if std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok()
    {
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&proj_dir)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "AgentBridge Test"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "initial"]);
        std::fs::write(
            proj_dir.join("README.md"),
            "# Demo project\nhello agentbridge\nchanged line\n",
        )
        .unwrap();
        std::fs::write(proj_dir.join("new_file.txt"), "brand new\n").unwrap();

        let (code, diff) = srv
            .get(&paired.token, &format!("/api/v1/sessions/{}/diff", session.id))
            .await;
        assert_eq!(code, 200, "diff endpoint failed: {diff}");
        let diff: GitDiffView = serde_json::from_value(diff).unwrap();
        assert!(diff.branch.is_some(), "branch should be detected: {diff:?}");
        assert!(diff
            .status
            .iter()
            .any(|s| s.path == "README.md" && s.status.contains('M')));
        assert!(diff
            .status
            .iter()
            .any(|s| s.path == "new_file.txt" && s.status.contains('?')));
        assert!(diff.diff.contains("+changed line"), "diff: {}", diff.diff);
        assert!(!diff.truncated);
    }

    // Delete project → gone; delete project again → 404; delete session → gone.
    let resp = srv
        .http
        .delete(format!("{}/api/v1/projects/{}", srv.base, project.id))
        .bearer_auth(&paired.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let resp = srv
        .http
        .delete(format!("{}/api/v1/projects/{}", srv.base, project.id))
        .bearer_auth(&paired.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 404);
    let resp = srv
        .http
        .delete(format!("{}/api/v1/sessions/{}", srv.base, session.id))
        .bearer_auth(&paired.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let (code, _) = srv
        .get(&paired.token, &format!("/api/v1/sessions/{}", session.id))
        .await;
    assert_eq!(code, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn session_validation_errors() {
    let srv = TestServer::start(TestOptions::default()).await;
    let paired = srv.pair("手机").await;
    let ws_path = srv.workspace.path().to_string_lossy().to_string();

    // Unknown adapter → 400.
    let (code, _) = srv
        .post(
            &paired.token,
            "/api/v1/sessions",
            json!({"agent": "no-such-agent", "cwd": ws_path}),
        )
        .await;
    assert_eq!(code, 400);
    // Missing cwd/project → 400.
    let (code, _) = srv
        .post(&paired.token, "/api/v1/sessions", json!({"agent": "codex"}))
        .await;
    assert_eq!(code, 400);
    // cwd outside workspace roots → 403.
    let (code, _) = srv
        .post(
            &paired.token,
            "/api/v1/sessions",
            json!({"agent": "codex", "cwd": "/etc"}),
        )
        .await;
    assert_eq!(code, 403);
    // Non-existent directory inside the workspace → 400.
    let missing = srv.workspace.path().join("missing-dir");
    let (code, _) = srv
        .post(
            &paired.token,
            "/api/v1/sessions",
            json!({"agent": "codex", "cwd": missing.to_string_lossy()}),
        )
        .await;
    assert_eq!(code, 400);
    // Unknown project id → 404.
    let (code, _) = srv
        .post(
            &paired.token,
            "/api/v1/sessions",
            json!({"agent": "codex", "project_id": "nope"}),
        )
        .await;
    assert_eq!(code, 404);
    // Unknown session for every session-scoped endpoint → 404.
    for (method, path) in [
        ("GET", "/api/v1/sessions/nope".to_string()),
        ("GET", "/api/v1/sessions/nope/events".to_string()),
        ("GET", "/api/v1/sessions/nope/diff".to_string()),
        ("GET", "/api/v1/sessions/nope/files".to_string()),
        ("POST", "/api/v1/sessions/nope/stop".to_string()),
        ("POST", "/api/v1/sessions/nope/interrupt".to_string()),
    ] {
        let (code, _) = if method == "GET" {
            srv.get(&paired.token, &path).await
        } else {
            srv.post(&paired.token, &path, json!({})).await
        };
        assert_eq!(code, 404, "{method} {path}");
    }
    // Sending an empty message → 400.
    let resp = srv
        .http
        .post(format!("{}/api/v1/sessions", srv.base))
        .bearer_auth(&paired.token)
        .json(&json!({"agent": "codex", "cwd": ws_path}))
        .send()
        .await
        .unwrap();
    let session: SessionView = resp.json().await.unwrap();
    let (code, _) = srv
        .post(
            &paired.token,
            &format!("/api/v1/sessions/{}/messages", session.id),
            json!({"text": "   "}),
        )
        .await;
    assert_eq!(code, 400);
    // Interrupting when idle must not crash the server (either accepted or a client error).
    let (code, _) = srv
        .post(
            &paired.token,
            &format!("/api/v1/sessions/{}/interrupt", session.id),
            json!({}),
        )
        .await;
    assert!(
        code == 200 || code == 400 || code == 409,
        "unexpected status {code}"
    );
    srv.post(
        &paired.token,
        &format!("/api/v1/sessions/{}/stop", session.id),
        json!({}),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn providers_crud_test_and_fetch_models() {
    let srv = TestServer::start(TestOptions::default()).await;
    let paired = srv.pair("手机").await;
    let (mock_url, seen) = spawn_mock_upstream().await;

    // Create with an API key — the key must never be echoed back.
    let resp = srv
        .http
        .post(format!("{}/api/v1/providers", srv.base))
        .bearer_auth(&paired.token)
        .json(&json!({
            "name": "本地兼容上游",
            "kind": "open_ai_compatible",
            "base_url": mock_url,
            "api_key": "sk-test-secret-1234567890",
            "enabled": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 201);
    let raw = resp.text().await.unwrap();
    assert!(
        !raw.contains("sk-test-secret-1234567890"),
        "API key leaked in response: {raw}"
    );
    let created: ProviderView = serde_json::from_str(&raw).unwrap();
    assert_eq!(created.name, "本地兼容上游");
    assert_eq!(created.kind, ProviderKind::OpenAiCompatible);
    assert!(created.has_api_key);
    let hint = created.api_key_hint.clone().unwrap();
    assert!(
        hint.ends_with("7890") && !hint.contains("secret"),
        "unexpected hint {hint}"
    );

    // Test connectivity → upstream receives bearer auth, models discovered and persisted.
    let (code, tested) = srv
        .post(
            &paired.token,
            &format!("/api/v1/providers/{}/test", created.id),
            json!({}),
        )
        .await;
    assert_eq!(code, 200);
    let tested: ProviderTestResult = serde_json::from_value(tested).unwrap();
    assert!(tested.ok, "provider test failed: {}", tested.message);
    assert_eq!(tested.models, vec!["model-a".to_string(), "model-b".to_string()]);
    {
        let headers = seen.lock().unwrap();
        assert_eq!(
            headers.get("authorization").map(String::as_str),
            Some("Bearer sk-test-secret-1234567890")
        );
    }
    // /models endpoint proxies the listing.
    let (code, models) = srv
        .get(&paired.token, &format!("/api/v1/providers/{}/models", created.id))
        .await;
    assert_eq!(code, 200);
    assert_eq!(models["models"], json!(["model-a", "model-b"]));

    // The discovered models are persisted on the provider view.
    let (_, list) = srv.get(&paired.token, "/api/v1/providers").await;
    let providers: Vec<ProviderView> = serde_json::from_value(list).unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].models.len(), 2);

    // PATCH: rename + disable, keep the existing key when api_key is omitted.
    let resp = srv
        .http
        .patch(format!("{}/api/v1/providers/{}", srv.base, created.id))
        .bearer_auth(&paired.token)
        .json(&json!({"name": "改名后的上游", "kind": "open_ai_compatible", "enabled": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let updated: ProviderView = resp.json().await.unwrap();
    assert_eq!(updated.name, "改名后的上游");
    assert!(!updated.enabled);
    assert!(updated.has_api_key);
    assert_eq!(updated.base_url, created.base_url);

    // Anthropic kind uses x-api-key + anthropic-version instead of bearer auth.
    let resp = srv
        .http
        .post(format!("{}/api/v1/providers", srv.base))
        .bearer_auth(&paired.token)
        .json(&json!({"name": "Anthropic 代理", "kind": "anthropic", "base_url": mock_url, "api_key": "sk-ant-key"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 201);
    let anthropic: ProviderView = resp.json().await.unwrap();
    seen.lock().unwrap().clear();
    let (code, tested) = srv
        .post(
            &paired.token,
            &format!("/api/v1/providers/{}/test", anthropic.id),
            json!({}),
        )
        .await;
    assert_eq!(code, 200);
    assert_eq!(tested["ok"], true);
    {
        let headers = seen.lock().unwrap();
        assert_eq!(headers.get("x-api-key").map(String::as_str), Some("sk-ant-key"));
        assert_eq!(
            headers.get("anthropic-version").map(String::as_str),
            Some("2023-06-01")
        );
        assert!(headers.get("authorization").is_none());
    }

    // Bad provider payloads.
    let (code, _) = srv
        .post(
            &paired.token,
            "/api/v1/providers",
            json!({"name": " ", "kind": "open_ai_compatible", "base_url": mock_url}),
        )
        .await;
    assert_eq!(code, 400);
    let (code, _) = srv
        .post(
            &paired.token,
            "/api/v1/providers",
            json!({"name": "没有地址", "kind": "open_ai_compatible"}),
        )
        .await;
    assert_eq!(code, 400);
    let (code, _) = srv
        .post(&paired.token, "/api/v1/providers/nope/test", json!({}))
        .await;
    assert_eq!(code, 404);

    // Delete both providers.
    for id in [&created.id, &anthropic.id] {
        let status = srv
            .http
            .delete(format!("{}/api/v1/providers/{id}", srv.base))
            .bearer_auth(&paired.token)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16();
        assert_eq!(status, 200);
    }
    let (_, list) = srv.get(&paired.token, "/api/v1/providers").await;
    assert!(list.as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_log_records_security_relevant_actions() {
    let srv = TestServer::start(TestOptions::default()).await;
    let paired = srv.pair("手机").await;
    let (code, _) = srv
        .post(&paired.token, "/api/v1/devices/pairing-code", json!({}))
        .await;
    assert_eq!(code, 200);
    let (code, audit) = srv.get(&paired.token, "/api/v1/audit?limit=50").await;
    assert_eq!(code, 200);
    let entries: Vec<AuditEntry> = serde_json::from_value(audit).unwrap();
    let actions: Vec<&str> = entries.iter().map(|e| e.action.as_str()).collect();
    assert!(actions.contains(&"device.paired"), "audit actions: {actions:?}");
    assert!(actions.contains(&"pairing.created"), "audit actions: {actions:?}");
    assert!(entries.iter().all(|e| !e.ts.is_empty()));
}

fn urlencode(input: &str) -> String {
    let mut out = String::new();
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}
