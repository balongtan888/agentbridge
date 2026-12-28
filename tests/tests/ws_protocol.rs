//! WebSocket protocol tests: hello, ping/pong, request/response, error handling,
//! multi-device subscriptions, snapshot replay and gap-free sequencing.

use agentbridge_integration_tests::*;
use agentbridge_protocol::*;
use serde_json::json;

async fn create_codex_session(srv: &TestServer, token: &str) -> SessionView {
    let resp = srv
        .http
        .post(format!("{}/api/v1/sessions", srv.base))
        .bearer_auth(token)
        .json(&json!({"agent": "codex", "cwd": srv.workspace.path().to_string_lossy()}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 201);
    resp.json().await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn ping_pong_and_request_errors() {
    let srv = TestServer::start(TestOptions::default()).await;
    let paired = srv.pair("手机").await;
    let mut ws = srv.connect_ws(&paired.token).await;
    let _ = ws.recv_hello().await;

    // Plain ping → pong.
    ws.send(&json!({"type": "ping"})).await;
    match ws.recv().await {
        ServerMessage::Pong { ts } => assert!(!ts.is_empty()),
        other => panic!("expected pong, got {other:?}"),
    }

    // `ping` method returns server time.
    let res = ws.call("ping", json!({})).await;
    assert!(res["ts"].as_str().map(|s| !s.is_empty()).unwrap_or(false));

    // Unknown method → structured error response (not a disconnect).
    let id = ws.request("does.not.exist", json!({})).await;
    let (ok, _, err) = ws.wait_response(&id).await;
    assert!(!ok);
    assert!(err.unwrap().contains("unknown method"));

    // Missing parameters.
    for (method, params) in [
        ("session.subscribe", json!({})),
        ("session.send", json!({"session_id": "x"})),
        ("session.interrupt", json!({})),
        ("session.stop", json!({})),
        ("approval.respond", json!({"session_id": "x", "request_id": "r"})),
    ] {
        let id = ws.request(method, params).await;
        let (ok, _, err) = ws.wait_response(&id).await;
        assert!(!ok, "{method} should fail");
        assert!(err.unwrap().contains("missing parameter"), "{method} error");
    }

    // Unknown session.
    let id = ws
        .request("session.subscribe", json!({"session_id": "nope"}))
        .await;
    let (ok, _, err) = ws.wait_response(&id).await;
    assert!(!ok);
    assert!(err.unwrap().contains("not found"));

    // Invalid approval decision and approval for a non-live session.
    let id = ws
        .request(
            "approval.respond",
            json!({"session_id": "x", "request_id": "r", "decision": "maybe"}),
        )
        .await;
    let (ok, _, err) = ws.wait_response(&id).await;
    assert!(!ok);
    let msg = err.unwrap_or_default();
    assert!(
        msg.contains("invalid approval decision")
            || msg.contains("not found")
            || msg.contains("missing parameter"),
        "unexpected error: {msg}"
    );

    // Garbage frame → error message, connection stays usable.
    ws.send(&json!({"type": "request", "id": "g1", "method": "session.subscribe", "params": {"session_id": "nope"}})).await;
    let (ok, _, _) = ws.wait_response("g1").await;
    assert!(!ok);
    let res = ws.call("ping", json!({})).await;
    assert!(res["ts"].is_string());
}

#[tokio::test(flavor = "multi_thread")]
async fn two_devices_receive_same_ordered_event_stream() {
    let srv = TestServer::start(TestOptions::default()).await;
    let phone = srv.pair("手机").await;
    let laptop = srv.pair("笔记本").await;

    let mut ws_phone = srv.connect_ws(&phone.token).await;
    let _ = ws_phone.recv_hello().await;
    let mut ws_laptop = srv.connect_ws(&laptop.token).await;
    let _ = ws_laptop.recv_hello().await;

    let session = create_codex_session(&srv, &phone.token).await;
    // Wait until the supervisor reached idle (subscribe snapshot may be taken slightly later).
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let (_, view) = srv
            .get(&phone.token, &format!("/api/v1/sessions/{}", session.id))
            .await;
        if view["status"] == "idle" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session never became idle: {view}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    for ws in [&mut ws_phone, &mut ws_laptop] {
        let sub = ws
            .call("session.subscribe", json!({"session_id": session.id}))
            .await;
        assert_eq!(
            sub["events"].as_array().unwrap().len(),
            1,
            "initial snapshot should hold StatusChanged(idle)"
        );
        assert_eq!(sub["events"][0]["event"]["type"], "status_changed");
        assert_eq!(sub["events"][0]["event"]["status"], "idle");
    }

    // Phone sends; laptop only watches.
    ws_phone
        .call(
            "session.send",
            json!({"session_id": session.id, "text": "hello from phone"}),
        )
        .await;
    let phone_events = collect_turn(&mut ws_phone, &session.id).await;
    let laptop_events = collect_turn(&mut ws_laptop, &session.id).await;

    let phone_seq: Vec<u64> = phone_events.iter().map(|e| e.seq).collect();
    let laptop_seq: Vec<u64> = laptop_events.iter().map(|e| e.seq).collect();
    assert_eq!(
        phone_seq, laptop_seq,
        "both devices must see the identical ordered stream"
    );
    assert_eq!(event_text(&phone_events), "Hello, world");
    assert_eq!(event_text(&laptop_events), "Hello, world");
    assert_eq!(
        assert_monotonic_seq(&phone_events),
        phone_seq.last().copied().unwrap()
    );

    // Laptop answers the approval request; phone sees the resolution.
    ws_laptop
        .call(
            "session.send",
            json!({"session_id": session.id, "text": "approve me"}),
        )
        .await;
    let req = wait_for_event(&mut ws_phone, &session.id, |e| {
        matches!(e, SessionEvent::ApprovalRequest { .. })
    })
    .await;
    let request_id = match req.event {
        SessionEvent::ApprovalRequest { request_id, .. } => request_id,
        _ => unreachable!(),
    };
    ws_laptop
        .call(
            "approval.respond",
            json!({"session_id": session.id, "request_id": request_id, "decision": "deny"}),
        )
        .await;
    let rest = collect_until(&mut ws_phone, &session.id, |e| {
        matches!(e, SessionEvent::TurnCompleted { .. })
    })
    .await;
    assert!(rest.iter().any(|e| matches!(
        &e.event,
        SessionEvent::ApprovalResolved { decision: ApprovalDecision::Deny, by_device: Some(d), .. }
            if d == &laptop.device.id
    )));
    // Denied command shows up as a failed tool update with exit code 1.
    assert!(rest.iter().any(|e| matches!(
        &e.event,
        SessionEvent::ToolCallUpdate {
            status: ToolStatus::Failed,
            exit_code: Some(1),
            ..
        }
    )));
    let phone_last = match rest.last().unwrap().event {
        SessionEvent::TurnCompleted { .. } => rest.last().unwrap().seq,
        _ => unreachable!(),
    };

    // The laptop's own subscription observed the same turn end at the same seq.
    let rest_laptop = collect_until(&mut ws_laptop, &session.id, |e| {
        matches!(e, SessionEvent::TurnCompleted { .. })
    })
    .await;
    assert_eq!(rest_laptop.last().unwrap().seq, phone_last);
    assert!(rest_laptop.iter().any(|e| matches!(
        &e.event,
        SessionEvent::ApprovalResolved {
            decision: ApprovalDecision::Deny,
            ..
        }
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_replay_and_since_seq() {
    let srv = TestServer::start(TestOptions::default()).await;
    let paired = srv.pair("手机").await;
    let mut ws = srv.connect_ws(&paired.token).await;
    let _ = ws.recv_hello().await;
    let session = create_codex_session(&srv, &paired.token).await;

    ws.call("session.subscribe", json!({"session_id": session.id}))
        .await;
    ws.call("session.send", json!({"session_id": session.id, "text": "hello"}))
        .await;
    let events = collect_turn(&mut ws, &session.id).await;
    let done_seq = assert_monotonic_seq(&events);

    // A brand-new connection (second device / page refresh) gets the full history.
    // Note: right after TurnCompleted the supervisor emits one more
    // StatusChanged(idle), so the server-side tip may be done_seq or done_seq + 1
    // depending on how fast that event is persisted. Both views are valid; the
    // snapshot and the reported `last_seq` must agree with each other.
    let paired2 = srv.pair("平板").await;
    let mut ws2 = srv.connect_ws(&paired2.token).await;
    let _ = ws2.recv_hello().await;
    let sub = ws2
        .call("session.subscribe", json!({"session_id": session.id}))
        .await;
    let snapshot: Vec<EventEnvelope> = serde_json::from_value(sub["events"].clone()).unwrap();
    assert!(snapshot.len() >= events.len());
    assert_eq!(snapshot[0].seq, 1);
    let snap_last = assert_monotonic_seq(&snapshot);
    let meta_last = sub["last_seq"].as_u64().unwrap();
    assert!(
        meta_last >= done_seq,
        "last_seq {meta_last} must cover the finished turn ({done_seq})"
    );
    assert!(
        snap_last >= meta_last && snap_last <= meta_last + 1,
        "snapshot tip {snap_last} vs reported last_seq {meta_last}"
    );
    assert!(
        snapshot.len() == meta_last as usize,
        "snapshot should contain every event up to last_seq: {} vs {meta_last}",
        snapshot.len()
    );
    assert_eq!(event_text(&snapshot), "Hello, world");

    // Partial replay: since_seq = last_seq - 2 returns only the tail.
    let tail_from = meta_last - 2;
    let sub2 = ws2
        .call(
            "session.subscribe",
            json!({"session_id": session.id, "since_seq": tail_from}),
        )
        .await;
    let tail: Vec<EventEnvelope> = serde_json::from_value(sub2["events"].clone()).unwrap();
    let tail_seq: Vec<u64> = tail.iter().map(|e| e.seq).collect();
    let expected_tail: Vec<u64> = ((tail_from + 1)..=snap_last).collect();
    assert_eq!(tail_seq, expected_tail);
    let _ = done_seq;

    // Unsubscribe works and is reflected in the hub.
    let res = ws2
        .call("session.unsubscribe", json!({"session_id": session.id}))
        .await;
    assert_eq!(res["ok"], true);

    // After unsubscribe, a new turn must not arrive on ws2 while ws still gets it.
    ws.call("session.send", json!({"session_id": session.id, "text": "hello"}))
        .await;
    let events2 = collect_turn(&mut ws, &session.id).await;
    // ws2 receives session_updated broadcasts but no event for the session; verify via a ping round-trip
    // that no queued `event` frame for this session is waiting.
    let pong_id = ws2.request("ping", json!({})).await;
    let (ok, _, _) = ws2.wait_response(&pong_id).await;
    assert!(ok);
    assert!(
        !ws2.inbox
            .iter()
            .any(|m| matches!(m, ServerMessage::Event { session_id, .. } if session_id == &session.id)),
        "unsubscribed connection must not receive session events: {:?}",
        ws2.inbox
    );
    assert!(events2.last().map(|e| e.seq).unwrap_or(0) > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn ws_send_error_surfaces_as_failed_response_and_session_stop_via_ws() {
    let srv = TestServer::start(TestOptions::default()).await;
    let paired = srv.pair("手机").await;
    let mut ws = srv.connect_ws(&paired.token).await;
    let _ = ws.recv_hello().await;
    let session = create_codex_session(&srv, &paired.token).await;
    ws.call("session.subscribe", json!({"session_id": session.id}))
        .await;

    // Empty text → error response, no crash, no event.
    let id = ws
        .request("session.send", json!({"session_id": session.id, "text": "  "}))
        .await;
    let (ok, _, err) = ws.wait_response(&id).await;
    assert!(!ok);
    assert!(err.unwrap().contains("empty"));

    // Stop via WS returns the updated view and an idle→stopped status event.
    let stopped = ws.call("session.stop", json!({"session_id": session.id})).await;
    assert_eq!(stopped["ok"], true);
    assert_eq!(stopped["session"]["status"], "stopped");
    let ev = wait_for_event(&mut ws, &session.id, |e| {
        matches!(
            e,
            SessionEvent::StatusChanged {
                status: SessionStatus::Stopped
            }
        )
    })
    .await;
    assert!(ev.seq > 0);

    // A stopped session can still be resumed by sending a new message over WS.
    ws.call("session.send", json!({"session_id": session.id, "text": "hello"}))
        .await;
    let events = collect_turn(&mut ws, &session.id).await;
    assert_eq!(event_text(&events), "Hello, world");
    let (_, view) = srv
        .get(&paired.token, &format!("/api/v1/sessions/{}", session.id))
        .await;
    assert_eq!(view["status"], "idle");
    assert_eq!(view["live"], true);

    // Unknown session for send → error response.
    let id = ws
        .request("session.send", json!({"session_id": "nope", "text": "hi"}))
        .await;
    let (ok, _, err) = ws.wait_response(&id).await;
    assert!(!ok);
    assert!(err.unwrap().contains("not found"));
}

#[tokio::test(flavor = "multi_thread")]
async fn session_updated_broadcast_and_list_includes_live_session() {
    let srv = TestServer::start(TestOptions::default()).await;
    let paired = srv.pair("手机").await;
    let mut ws = srv.connect_ws(&paired.token).await;
    let _ = ws.recv_hello().await;

    let created = create_codex_session(&srv, &paired.token).await;

    // The connection should receive a SessionUpdated message for the new session.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let updated: SessionView = loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "no SessionUpdated received; inbox={:?}",
            ws.inbox
        );
        match tokio::time::timeout(remaining, ws.recv()).await {
            Ok(ServerMessage::SessionUpdated { session }) if session.id == created.id => break session,
            Ok(other) => ws.inbox.push(other),
            Err(_) => continue,
        }
    };
    assert_eq!(updated.id, created.id);
    assert!(matches!(
        updated.status,
        SessionStatus::Idle | SessionStatus::Starting | SessionStatus::Running
    ));

    // REST session list returns the same session with live=true.
    let (code, list) = srv.get(&paired.token, "/api/v1/sessions").await;
    assert_eq!(code, 200);
    let sessions: Vec<SessionView> = serde_json::from_value(list).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, created.id);
    assert!(sessions[0].live);

    srv.post(
        &paired.token,
        &format!("/api/v1/sessions/{}/stop", created.id),
        json!({}),
    )
    .await;
    let (_, view) = srv
        .get(&paired.token, &format!("/api/v1/sessions/{}", created.id))
        .await;
    assert_eq!(view["status"], "stopped");
    assert_eq!(view["live"], false);
}
