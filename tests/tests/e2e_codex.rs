//! End-to-end acceptance flow for the Codex adapter (fake app-server fixture):
//! pair → WS hello → create session → subscribe → normal turn → approval →
//! interrupt → stop → resume → event replay → device revoke.

use agentbridge_integration_tests::*;
use agentbridge_protocol::*;
use serde_json::{json, Value};

async fn create_session(srv: &TestServer, token: &str, agent: &str, title: &str) -> SessionView {
    let resp = srv
        .http
        .post(format!("{}/api/v1/sessions", srv.base))
        .bearer_auth(token)
        .json(&json!({
            "agent": agent,
            "cwd": srv.workspace.path().to_string_lossy(),
            "title": title,
        }))
        .send()
        .await
        .expect("create session request");
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.expect("create session json");
    assert_eq!(status, 201, "create session failed: {body}");
    serde_json::from_value(body).expect("session view")
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_full_flow_over_websocket() {
    let srv = TestServer::start(TestOptions::default()).await;
    let paired = srv.pair("测试手机").await;
    assert_eq!(paired.device.name, "测试手机");
    assert!(paired.device.is_current);
    assert!(paired.server.paired);
    assert!(paired.server.has_devices);
    assert!(paired.token.len() >= 32);

    let mut ws = srv.connect_ws(&paired.token).await;
    let (device, info) = ws.recv_hello().await;
    assert_eq!(device.id, paired.device.id);
    assert_eq!(device.kind, "web");
    assert!(info.paired);
    assert_eq!(info.name, "AgentBridge");

    // ---- create session over REST ------------------------------------------
    let session = create_session(&srv, &paired.token, "codex", "Codex 端到端").await;
    assert_eq!(session.agent, "codex");
    assert_eq!(session.agent_name, "OpenAI Codex CLI");
    assert_eq!(session.title, "Codex 端到端");
    assert!(session.live, "supervisor should be attached right after creation");

    // ---- subscribe: snapshot + live events ---------------------------------
    let sub = ws
        .call("session.subscribe", json!({"session_id": session.id}))
        .await;
    assert_eq!(sub["session"]["id"], session.id.as_str());
    assert!(sub["events"].is_array());
    assert!(sub["last_seq"].is_u64());
    let since_after_subscribe = sub["last_seq"].as_u64().unwrap();

    // ---- turn 1: normal streaming turn ---------------------------------------
    let resp = ws
        .call("session.send", json!({"session_id": session.id, "text": "hello"}))
        .await;
    assert_eq!(resp["ok"], true);
    let events = collect_turn(&mut ws, &session.id).await;
    assert_eq!(event_text(&events), "Hello, world");
    assert!(events
        .iter()
        .any(|e| matches!(&e.event, SessionEvent::UserMessage { text } if text == "hello")));
    assert!(events
        .iter()
        .any(|e| matches!(&e.event, SessionEvent::TurnStarted { .. })));
    assert!(events
        .iter()
        .any(|e| matches!(&e.event, SessionEvent::AgentMessage { text } if text == "Hello, world")));
    assert!(events.iter().any(|e| matches!(
        &e.event,
        SessionEvent::Usage {
            total_tokens: Some(15),
            input_tokens: Some(10),
            output_tokens: Some(5),
            ..
        }
    )));
    assert!(events.iter().any(|e| matches!(
        &e.event,
        SessionEvent::StatusChanged {
            status: SessionStatus::Running
        }
    )));
    match events.last().unwrap().event.clone() {
        SessionEvent::TurnCompleted { status, error, .. } => {
            assert_eq!(status, "completed");
            assert!(error.is_none());
        }
        other => panic!("expected TurnCompleted last, got {other:?}"),
    }
    let first_turn_last_seq = assert_monotonic_seq(&events);
    // A raw client may see the last snapshot event once more as a live frame
    // (subscribe registers before snapshotting; the web client dedupes by seq).
    // The turn itself must still move the sequence strictly past that point.
    assert!(
        first_turn_last_seq > since_after_subscribe,
        "turn must advance beyond the subscribe snapshot point ({since_after_subscribe})"
    );

    // Session view reflects the thread id + idle status after the turn.
    let (code, view) = srv
        .get(&paired.token, &format!("/api/v1/sessions/{}", session.id))
        .await;
    assert_eq!(code, 200);
    assert_eq!(view["status"], "idle");
    assert!(
        view["external_id"].as_str().unwrap_or("").starts_with("thr_"),
        "external id: {}",
        view["external_id"]
    );
    assert!(view["last_seq"].as_u64().unwrap() >= first_turn_last_seq);

    // ---- turn 2: approval flow ----------------------------------------------
    ws.call(
        "session.send",
        json!({"session_id": session.id, "text": "please approve me"}),
    )
    .await;
    let req_env = wait_for_event(&mut ws, &session.id, |e| {
        matches!(e, SessionEvent::ApprovalRequest { .. })
    })
    .await;
    let (request_id, req_kind, req_title) = match req_env.event {
        SessionEvent::ApprovalRequest {
            request_id,
            kind,
            title,
            ..
        } => (request_id, kind, title),
        _ => unreachable!(),
    };
    assert_eq!(req_kind, ApprovalKind::Command);
    assert!(req_title.contains("rm -rf build"), "title: {req_title}");

    // Session must now be waiting for approval.
    let (_, view) = srv
        .get(&paired.token, &format!("/api/v1/sessions/{}", session.id))
        .await;
    assert_eq!(view["status"], "waiting_approval");

    let resp = ws
        .call(
            "approval.respond",
            json!({"session_id": session.id, "request_id": request_id, "decision": "allow"}),
        )
        .await;
    assert_eq!(resp["ok"], true);
    let rest = collect_until(&mut ws, &session.id, |e| {
        matches!(e, SessionEvent::TurnCompleted { .. })
    })
    .await;
    assert!(rest.iter().any(|e| matches!(
        &e.event,
        SessionEvent::ApprovalResolved { decision: ApprovalDecision::Allow, by_device: Some(d), .. } if d == &paired.device.id
    )));
    assert!(rest.iter().any(|e| matches!(
        &e.event,
        SessionEvent::ToolCallUpdate {
            status: ToolStatus::Completed,
            exit_code: Some(0),
            ..
        }
    )));
    assert!(rest
        .iter()
        .any(|e| matches!(e.event, SessionEvent::CommandOutput { .. })));
    match rest.last().unwrap().event.clone() {
        SessionEvent::TurnCompleted { status, .. } => assert_eq!(status, "completed"),
        other => panic!("expected TurnCompleted, got {other:?}"),
    }
    assert_monotonic_seq(&rest);

    // ---- turn 3: interrupt ----------------------------------------------------
    // The fake waits for `turn/interrupt` before finishing, so wait for TurnStarted first.
    ws.call(
        "session.send",
        json!({"session_id": session.id, "text": "interrupt me"}),
    )
    .await;
    let started = wait_for_event(&mut ws, &session.id, |e| {
        matches!(e, SessionEvent::TurnStarted { .. })
    })
    .await;
    assert!(started.seq > 0);
    ws.call("session.interrupt", json!({"session_id": session.id}))
        .await;
    let rest = collect_until(&mut ws, &session.id, |e| {
        matches!(e, SessionEvent::TurnCompleted { .. })
    })
    .await;
    match rest.last().unwrap().event.clone() {
        SessionEvent::TurnCompleted { status, .. } => assert_eq!(status, "interrupted"),
        other => panic!("expected TurnCompleted, got {other:?}"),
    }

    // ---- stop the agent process, then resume through the stored thread id -------
    let stopped = ws.call("session.stop", json!({"session_id": session.id})).await;
    assert_eq!(stopped["ok"], true);
    assert_eq!(stopped["session"]["status"], "stopped");
    assert_eq!(stopped["session"]["live"], false);

    // Drain the StatusChanged(stopped) / SessionUpdated noise.
    let (_, view) = srv
        .get(&paired.token, &format!("/api/v1/sessions/{}", session.id))
        .await;
    assert_eq!(view["status"], "stopped");
    let thread_id = view["external_id"].as_str().unwrap().to_string();

    let (code, _) = srv
        .post(
            &paired.token,
            &format!("/api/v1/sessions/{}/messages", session.id),
            json!({"text": "hello again"}),
        )
        .await;
    assert_eq!(code, 200);
    let events = collect_turn(&mut ws, &session.id).await;
    assert_eq!(
        event_text(&events),
        "Hello, world",
        "resumed turn should stream normally: {events:?}"
    );
    let (_, view) = srv
        .get(&paired.token, &format!("/api/v1/sessions/{}", session.id))
        .await;
    assert_eq!(view["status"], "idle");
    assert_eq!(view["live"], true);
    assert_eq!(
        view["external_id"], thread_id,
        "resume must keep the same agent-native thread id"
    );

    // ---- event replay over REST ------------------------------------------------
    let (code, page) = srv
        .get(
            &paired.token,
            &format!("/api/v1/sessions/{}/events?since_seq=0&limit=2000", session.id),
        )
        .await;
    assert_eq!(code, 200);
    let envelopes: Vec<EventEnvelope> = serde_json::from_value(page["events"].clone()).expect("events page");
    assert!(
        envelopes.len() > 10,
        "expected a rich persisted timeline, got {}",
        envelopes.len()
    );
    let last_seq = page["last_seq"].as_u64().unwrap();
    assert_eq!(assert_monotonic_seq(&envelopes), last_seq);
    assert_eq!(envelopes[0].seq, 1);
    assert!(matches!(
        envelopes[0].event,
        SessionEvent::StatusChanged {
            status: SessionStatus::Idle
        }
    ));

    let (code, tail) = srv
        .get(
            &paired.token,
            &format!(
                "/api/v1/sessions/{}/events?since_seq={last_seq}&limit=2000",
                session.id
            ),
        )
        .await;
    assert_eq!(code, 200);
    assert!(
        tail["events"].as_array().unwrap().is_empty(),
        "since_seq=last_seq must return no events"
    );

    // ---- device management & revocation ----------------------------------------
    let paired2 = srv.pair("办公电脑").await;
    let (code, list) = srv.get(&paired2.token, "/api/v1/devices").await;
    assert_eq!(code, 200);
    let devices: Vec<DeviceView> = serde_json::from_value(list).unwrap();
    assert_eq!(devices.len(), 2);
    assert_eq!(devices.iter().filter(|d| d.is_current).count(), 1);

    let resp = srv
        .http
        .delete(format!("{}/api/v1/devices/{}", srv.base, paired.device.id))
        .bearer_auth(&paired2.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let (code, _) = srv.get(&paired.token, "/api/v1/me").await;
    assert_eq!(code, 401, "revoked token must stop working");
    let res = tokio_tungstenite::connect_async(format!("ws://{}/ws?token={}", srv.addr, paired.token)).await;
    assert!(res.is_err(), "revoked token must not open a websocket");

    // The session list still works for the remaining device.
    let (code, sessions) = srv.get(&paired2.token, "/api/v1/sessions").await;
    assert_eq!(code, 200);
    assert_eq!(sessions.as_array().unwrap().len(), 1);
}
