//! Restart / crash-recovery test: a daemon that dies while one session is idle
//! and another is mid-turn must recover both on the next boot (stale sessions
//! marked stopped, history preserved, agent-native ids reused for resume), and
//! paired devices must keep working across the restart.

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use agentbridge_api::{build_router, spawn_event_pump, AppState, SharedState};
use agentbridge_core::{Config, Core};
use agentbridge_integration_tests::*;
use agentbridge_protocol::*;
use serde_json::{json, Value};

/// A server running on its own dedicated Tokio runtime in a separate OS thread.
/// Dropping the runtime simulates the daemon process exiting abruptly: all
/// connection tasks, session supervisors and child agent processes are killed.
struct IsolatedServer {
    state: SharedState,
    addr: SocketAddr,
    base: String,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl IsolatedServer {
    fn start(data_dir: &Path, workspace: &Path, codex_bin: &str) -> Self {
        let mut cfg = Config::for_data_dir(data_dir);
        cfg.workspace_roots = vec![workspace.to_path_buf()];
        cfg.codex_bin = codex_bin.to_string();
        cfg.claude_bin = "/nonexistent/claude".into();
        cfg.opencode_bin = "/nonexistent/opencode".into();
        cfg.gemini_bin = "/nonexistent/gemini".into();
        cfg.qwen_bin = "/nonexistent/qwen".into();
        cfg.custom_agents = Vec::new();
        cfg.rate_limit = false;

        let (boot_tx, boot_rx) = std::sync::mpsc::channel::<Result<(SharedState, SocketAddr), String>>();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("agentbridge-isolated".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .unwrap();
                rt.block_on(async move {
                    let core = match Core::init(cfg).await {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = boot_tx.send(Err(format!("core init: {e}")));
                            return;
                        }
                    };
                    let state = AppState::new(core);
                    spawn_event_pump(state.clone());
                    let app = build_router(state.clone());
                    let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
                        Ok(l) => l,
                        Err(e) => {
                            let _ = boot_tx.send(Err(format!("bind: {e}")));
                            return;
                        }
                    };
                    let addr = listener.local_addr().unwrap();
                    let _ = boot_tx.send(Ok((state.clone(), addr)));
                    tokio::select! {
                        // Graceful shutdown only ends `block_on`; dropping the runtime right
                        // after kills every remaining task/child like a process crash would.
                        _ = shutdown_rx => {}
                        _ = axum::serve(listener, app) => {}
                    }
                });
                drop(rt);
            })
            .unwrap();
        let (state, addr) = boot_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("server boot timed out")
            .expect("server boot failed");
        Self {
            state,
            addr,
            base: format!("http://{addr}"),
            shutdown: Some(shutdown_tx),
            thread: Some(thread),
        }
    }

    fn stop(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

async fn http_json(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (u16, Value) {
    let mut req = client.request(method, url);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req.send().await.expect("http request");
    let status = resp.status().as_u16();
    let value = resp.json().await.unwrap_or(Value::Null);
    (status, value)
}

/// Wait until the session is idle AND its timeline ends with the matching
/// `StatusChanged(idle)` event (the supervisor persists the status before it
/// appends that event, so checking the status alone can race ahead of history).
async fn wait_idle(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    session_id: &str,
) -> (SessionView, Vec<EventEnvelope>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let (code, v) = http_json(
            client,
            reqwest::Method::GET,
            &format!("{base}/api/v1/sessions/{session_id}"),
            Some(token),
            None,
        )
        .await;
        assert_eq!(code, 200, "get session: {v}");
        let view: SessionView = serde_json::from_value(v).unwrap();
        let (code, page) = http_json(
            client,
            reqwest::Method::GET,
            &format!("{base}/api/v1/sessions/{session_id}/events?since_seq=0&limit=2000"),
            Some(token),
            None,
        )
        .await;
        assert_eq!(code, 200, "list events: {page}");
        let events: Vec<EventEnvelope> = serde_json::from_value(page["events"].clone()).unwrap();
        let ended_idle = matches!(
            events.last().map(|e| &e.event),
            Some(SessionEvent::StatusChanged {
                status: SessionStatus::Idle
            })
        );
        if view.status == SessionStatus::Idle
            && ended_idle
            && events.last().map(|e| e.seq) == Some(view.last_seq)
        {
            return (view, events);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session did not become idle: {view:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_recovery_resumes_sessions_and_keeps_devices() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("probe.txt"), "hello crash recovery\n").unwrap();
    let fake = fixture("fake_codex.py");
    let client = reqwest::Client::new();

    // ---------------- boot #1 -------------------------------------------------
    let server = IsolatedServer::start(data_dir.path(), workspace.path(), &fake);
    let pairing = server.state.core.create_pairing().await.unwrap();
    let (code, paired_v) = http_json(
        &client,
        reqwest::Method::POST,
        &format!("{}/api/v1/pair", server.base),
        None,
        Some(json!({"code": pairing.code, "device_name": "重启测试手机", "device_kind": "web"})),
    )
    .await;
    assert_eq!(code, 200, "pair failed: {paired_v}");
    let paired: PairResponse = serde_json::from_value(paired_v).unwrap();
    let token = paired.token.clone();

    // Session A: completed a turn (idle at crash time).
    let (code, a_v) = http_json(
        &client,
        reqwest::Method::POST,
        &format!("{}/api/v1/sessions", server.base),
        Some(&token),
        Some(json!({"agent": "codex", "cwd": workspace.path().to_string_lossy(), "title": "重启前已空闲"})),
    )
    .await;
    assert_eq!(code, 201, "create A failed: {a_v}");
    let session_a: SessionView = serde_json::from_value(a_v).unwrap();

    let mut ws = Ws::connect(server.addr, &token).await;
    let _ = ws.recv_hello().await;
    ws.call("session.subscribe", json!({"session_id": session_a.id}))
        .await;
    ws.call(
        "session.send",
        json!({"session_id": session_a.id, "text": "hello"}),
    )
    .await;
    let events = collect_turn(&mut ws, &session_a.id).await;
    assert_eq!(event_text(&events), "Hello, world");
    let (a_view, events_before) = wait_idle(&client, &server.base, &token, &session_a.id).await;
    let a_external = a_view.external_id.clone().expect("codex thread id");
    assert!(a_external.starts_with("thr_"));
    let a_last_seq_at_crash = a_view.last_seq;
    assert_eq!(assert_monotonic_seq(&events_before), a_last_seq_at_crash);

    // Session B: mid-turn when the daemon dies (fake codex waits for turn/interrupt).
    let (code, b_v) = http_json(
        &client,
        reqwest::Method::POST,
        &format!("{}/api/v1/sessions", server.base),
        Some(&token),
        Some(json!({"agent": "codex", "cwd": workspace.path().to_string_lossy(), "title": "重启时运行中"})),
    )
    .await;
    assert_eq!(code, 201, "create B failed: {b_v}");
    let session_b: SessionView = serde_json::from_value(b_v).unwrap();
    ws.call("session.subscribe", json!({"session_id": session_b.id}))
        .await;
    ws.call(
        "session.send",
        json!({"session_id": session_b.id, "text": "interrupt me"}),
    )
    .await;
    let started = wait_for_event(&mut ws, &session_b.id, |e| {
        matches!(e, SessionEvent::TurnStarted { .. })
    })
    .await;
    assert!(started.seq > 0);
    let (_, b_view) = http_json(
        &client,
        reqwest::Method::GET,
        &format!("{}/api/v1/sessions/{}", server.base, session_b.id),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        b_view["status"], "running",
        "session B should be running at crash time"
    );
    let b_external = b_view["external_id"].as_str().expect("B thread id").to_string();

    // Simulate the daemon process dying: close the client socket and drop the runtime.
    drop(ws);
    server.stop();
    let _ = &client; // keep the HTTP client across the restart

    // ---------------- boot #2 (same data dir, same workspace) ----------------
    let server = IsolatedServer::start(data_dir.path(), workspace.path(), &fake);

    // The previously paired token still authenticates.
    let (code, me) = http_json(
        &client,
        reqwest::Method::GET,
        &format!("{}/api/v1/me", server.base),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(code, 200, "old token must survive a restart: {me}");
    assert_eq!(me["device"]["name"], "重启测试手机");

    // Both stale sessions were recovered as `stopped` (no live process).
    let (code, sessions_v) = http_json(
        &client,
        reqwest::Method::GET,
        &format!("{}/api/v1/sessions", server.base),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(code, 200);
    let sessions: Vec<SessionView> = serde_json::from_value(sessions_v).unwrap();
    assert_eq!(sessions.len(), 2);
    for s in &sessions {
        assert_eq!(
            s.status,
            SessionStatus::Stopped,
            "stale session {} should be stopped after recovery",
            s.id
        );
        assert!(!s.live);
    }
    let a_after: SessionView = sessions.iter().find(|s| s.id == session_a.id).unwrap().clone();
    let b_after: SessionView = sessions.iter().find(|s| s.id == session_b.id).unwrap().clone();
    assert_eq!(a_after.external_id.as_deref(), Some(a_external.as_str()));
    assert_eq!(b_after.external_id.as_deref(), Some(b_external.as_str()));
    assert_eq!(
        a_after.last_seq, a_last_seq_at_crash,
        "history must be preserved across restart"
    );

    // Full event history for session A is intact.
    let (code, page_after) = http_json(
        &client,
        reqwest::Method::GET,
        &format!(
            "{}/api/v1/sessions/{}/events?since_seq=0&limit=2000",
            server.base, session_a.id
        ),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(code, 200);
    let events_after: Vec<EventEnvelope> = serde_json::from_value(page_after["events"].clone()).unwrap();
    assert_eq!(
        events_after, events_before,
        "persisted timeline must be identical after restart"
    );

    // Reconnect and resume session A: the codex thread is resumed via thread/resume.
    let mut ws = Ws::connect(server.addr, &token).await;
    let _ = ws.recv_hello().await;
    let sub = ws
        .call("session.subscribe", json!({"session_id": session_a.id}))
        .await;
    assert_eq!(sub["last_seq"], a_last_seq_at_crash);
    assert_eq!(sub["events"].as_array().unwrap().len(), events_before.len());

    ws.call(
        "session.send",
        json!({"session_id": session_a.id, "text": "hello after restart"}),
    )
    .await;
    let events = collect_turn(&mut ws, &session_a.id).await;
    assert_eq!(
        event_text(&events),
        "Hello, world",
        "resumed turn must work: {events:?}"
    );
    assert_eq!(
        events[0].seq,
        a_last_seq_at_crash + 1,
        "new events must continue the sequence"
    );
    assert_monotonic_seq(&events);
    let (a_resumed, _) = wait_idle(&client, &server.base, &token, &session_a.id).await;
    assert!(a_resumed.live);
    assert_eq!(
        a_resumed.external_id.as_deref(),
        Some(a_external.as_str()),
        "resume must not create a new thread"
    );

    // Session B (interrupted by the crash) also resumes on demand.
    ws.call("session.subscribe", json!({"session_id": session_b.id}))
        .await;
    ws.call(
        "session.send",
        json!({"session_id": session_b.id, "text": "hello"}),
    )
    .await;
    let events = collect_turn(&mut ws, &session_b.id).await;
    assert_eq!(
        event_text(&events),
        "Hello, world",
        "session B must resume after crash: {events:?}"
    );
    let (b_resumed, _) = wait_idle(&client, &server.base, &token, &session_b.id).await;
    assert!(b_resumed.live);
    assert_eq!(b_resumed.external_id.as_deref(), Some(b_external.as_str()));

    // Workspace files still browsable through the resumed session.
    let (code, listing) = http_json(
        &client,
        reqwest::Method::GET,
        &format!("{}/api/v1/sessions/{}/files", server.base, session_a.id),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(code, 200);
    assert!(listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["name"] == "probe.txt"));

    drop(ws);
    server.stop();
}
