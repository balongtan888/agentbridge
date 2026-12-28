//! Optional smoke tests against the *real* agent CLIs installed on the machine.
//!
//! These tests perform only the handshake level (process spawn, protocol
//! `initialize` / `session/new` / `thread/start`) and never call a model, so
//! they need no API credentials and cost nothing. When a CLI is not installed
//! the corresponding test prints a notice and passes.
//!
//! Overrides: `AGENTBRIDGE_REAL_CODEX` / `AGENTBRIDGE_REAL_OPENCODE` (binary path).
//! Set `AGENTBRIDGE_REAL_TURN=1` to additionally run one real model turn on
//! acp:opencode (network + provider quota required; takes up to two minutes).

use std::path::PathBuf;
use std::time::Duration;

use agentbridge_integration_tests::*;
use agentbridge_protocol::*;
use serde_json::{json, Value};

fn find_binary(env_key: &str, name: &str) -> Option<PathBuf> {
    if let Ok(v) = std::env::var(env_key) {
        let v = v.trim().to_string();
        if !v.is_empty() {
            let p = PathBuf::from(&v);
            return p.is_file().then_some(p);
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

async fn agent_entry(server: &TestServer, token: &str, kind: &str) -> Value {
    let (code, value) = server.get(token, "/api/v1/agents").await;
    assert_eq!(code, 200, "list agents failed: {value}");
    let list = value["agents"]
        .as_array()
        .cloned()
        .or_else(|| value.as_array().cloned())
        .expect("agents array");
    list.into_iter()
        .find(|a| a["kind"] == kind)
        .unwrap_or_else(|| panic!("adapter {kind} not listed"))
}

async fn wait_handshake(
    server: &TestServer,
    token: &str,
    session_id: &str,
    timeout: Duration,
) -> SessionView {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let (code, v) = server.get(token, &format!("/api/v1/sessions/{session_id}")).await;
        assert_eq!(code, 200, "get session failed: {v}");
        let view: SessionView = serde_json::from_value(v).unwrap();
        if view.status == SessionStatus::Idle && view.external_id.is_some() {
            return view;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "handshake did not finish in time: {view:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn real_codex_app_server_handshake() {
    let Some(bin) = find_binary("AGENTBRIDGE_REAL_CODEX", "codex") else {
        eprintln!("[skip] real codex CLI not found on PATH; set AGENTBRIDGE_REAL_CODEX to run this test");
        return;
    };
    eprintln!("[real-cli] testing codex binary: {}", bin.display());

    // Keep the real Codex CLI's user state out of the developer's home directory.
    let codex_home = tempfile::tempdir().unwrap();
    std::env::set_var("CODEX_HOME", codex_home.path());

    let opts = TestOptions {
        codex_bin: Some(bin.to_string_lossy().to_string()),
        claude_bin: None,
        opencode_bin: None,
        custom_agents: Vec::new(),
        web_dir: None,
        public_url: None,
        rate_limit: false,
    };
    let server = TestServer::start(opts).await;
    let paired = server.pair("真机验收").await;
    let token = paired.token.clone();

    // 1. The adapter is detected as installed with a probed version.
    let codex = agent_entry(&server, &token, "codex").await;
    assert_eq!(
        codex["available"], true,
        "real codex must be detected as available: {codex}"
    );
    let version = codex["version"].as_str().unwrap_or("");
    assert!(!version.is_empty(), "codex --version should be probed: {codex}");
    eprintln!("[real-cli] codex version: {version}");

    // 2. Creating a session performs the real app-server handshake (initialize → thread/start).
    let workspace = server.workspace.path().join("real-codex");
    std::fs::create_dir_all(&workspace).unwrap();
    let (code, created) = server
        .post(
            &token,
            "/api/v1/sessions",
            json!({"agent": "codex", "cwd": workspace.to_string_lossy(), "title": "真实 Codex 握手"}),
        )
        .await;
    assert_eq!(code, 201, "create real codex session failed: {created}");
    let session: SessionView = serde_json::from_value(created).unwrap();

    // 3. The supervisor finishes the handshake: Idle + agent-native thread id.
    let view = wait_handshake(&server, &token, &session.id, Duration::from_secs(30)).await;
    assert!(view.live, "session should be live after handshake");
    let external = view.external_id.clone().unwrap();
    assert!(!external.is_empty());
    eprintln!("[real-cli] real codex thread id: {external}");

    // 4. The recorder captured a coherent startup timeline.
    let (code, page) = server
        .get(
            &token,
            &format!("/api/v1/sessions/{}/events?since_seq=0", session.id),
        )
        .await;
    assert_eq!(code, 200);
    let events: Vec<EventEnvelope> = serde_json::from_value(page["events"].clone()).unwrap();
    assert!(!events.is_empty(), "startup events should be recorded");
    assert_monotonic_seq(&events);

    // 5. Stopping terminates the real codex app-server process.
    let (code, stopped) = server
        .post(
            &token,
            &format!("/api/v1/sessions/{}/stop", session.id),
            json!({}),
        )
        .await;
    assert_eq!(code, 200, "stop failed: {stopped}");
    let (code, after) = server
        .get(&token, &format!("/api/v1/sessions/{}", session.id))
        .await;
    assert_eq!(code, 200);
    let stopped: SessionView = serde_json::from_value(after).unwrap();
    assert_eq!(stopped.status, SessionStatus::Stopped);
    assert!(!stopped.live);
}

#[tokio::test]
async fn real_opencode_acp_handshake() {
    let Some(bin) = find_binary("AGENTBRIDGE_REAL_OPENCODE", "opencode") else {
        eprintln!(
            "[skip] real opencode CLI not found on PATH; set AGENTBRIDGE_REAL_OPENCODE to run this test"
        );
        return;
    };
    eprintln!("[real-cli] testing opencode binary: {}", bin.display());

    let opts = TestOptions {
        codex_bin: None,
        claude_bin: None,
        opencode_bin: Some(bin.to_string_lossy().to_string()),
        custom_agents: Vec::new(),
        web_dir: None,
        public_url: None,
        rate_limit: false,
    };
    let server = TestServer::start(opts).await;
    let paired = server.pair("真机验收").await;
    let token = paired.token.clone();

    let opencode = agent_entry(&server, &token, "acp:opencode").await;
    assert_eq!(
        opencode["available"], true,
        "real opencode must be detected: {opencode}"
    );
    let version = opencode["version"].as_str().unwrap_or("");
    assert!(
        !version.is_empty(),
        "opencode --version should be probed: {opencode}"
    );
    eprintln!("[real-cli] opencode version: {version}");

    // Real ACP handshake: spawn `opencode acp`, initialize, session/new.
    let workspace = server.workspace.path().join("real-opencode");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("hello.txt"), "hello from agentbridge\n").unwrap();
    let (code, created) = server
        .post(
            &token,
            "/api/v1/sessions",
            json!({"agent": "acp:opencode", "cwd": workspace.to_string_lossy(), "title": "真实 OpenCode 握手"}),
        )
        .await;
    assert_eq!(code, 201, "create real opencode session failed: {created}");
    let session: SessionView = serde_json::from_value(created).unwrap();

    let view = wait_handshake(&server, &token, &session.id, Duration::from_secs(40)).await;
    assert!(view.live);
    let external = view.external_id.clone().unwrap();
    assert!(
        external.starts_with("ses_"),
        "ACP session id should come from opencode: {external}"
    );
    eprintln!("[real-cli] real opencode session id: {external}");

    // Optional: one real model turn, opt-in via env (needs network/provider quota).
    if std::env::var("AGENTBRIDGE_REAL_TURN").ok().as_deref() == Some("1") {
        let (code, accepted) = server
            .post(
                &token,
                &format!("/api/v1/sessions/{}/messages", session.id),
                json!({"text": "Reply with exactly one word: pong"}),
            )
            .await;
        assert_eq!(code, 200, "send failed: {accepted}");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(150);
        loop {
            let (_, page) = server
                .get(
                    &token,
                    &format!("/api/v1/sessions/{}/events?since_seq=0", session.id),
                )
                .await;
            let events: Vec<EventEnvelope> = serde_json::from_value(page["events"].clone()).unwrap();
            let text = event_text(&events);
            if events
                .iter()
                .any(|e| matches!(e.event, SessionEvent::TurnCompleted { .. }))
            {
                eprintln!("[real-cli] real opencode turn reply: {text:?}");
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "real opencode turn timed out; partial reply: {text:?}"
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    let (code, stopped) = server
        .post(
            &token,
            &format!("/api/v1/sessions/{}/stop", session.id),
            json!({}),
        )
        .await;
    assert_eq!(code, 200, "stop failed: {stopped}");
}
