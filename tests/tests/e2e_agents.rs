//! End-to-end flows for the Claude Code, ACP (OpenCode/Gemini/Qwen) and Custom
//! CLI adapters over the real REST + WebSocket stack, driven by the fake
//! protocol fixtures shipped with the test suite.

use agentbridge_integration_tests::*;
use agentbridge_protocol::*;
use serde_json::{json, Value};

async fn new_ws_session(srv: &TestServer, agent: &str) -> (PairResponse, Ws, SessionView) {
    let paired = srv.pair("测试手机").await;
    let mut ws = srv.connect_ws(&paired.token).await;
    let _ = ws.recv_hello().await;
    let resp = srv
        .http
        .post(format!("{}/api/v1/sessions", srv.base))
        .bearer_auth(&paired.token)
        .json(&json!({
            "agent": agent,
            "cwd": srv.workspace.path().to_string_lossy(),
        }))
        .send()
        .await
        .expect("create session");
    let code = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(code, 201, "create {agent} session failed: {body}");
    let session: SessionView = serde_json::from_value(body).unwrap();
    let sub = ws
        .call("session.subscribe", json!({"session_id": session.id}))
        .await;
    assert_eq!(sub["session"]["id"], session.id.as_str());
    (paired, ws, session)
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_full_flow() {
    let srv = TestServer::start(TestOptions::default()).await;
    let (paired, mut ws, session) = new_ws_session(&srv, "claude-code").await;
    assert_eq!(session.agent, "claude-code");
    assert_eq!(session.agent_name, "Anthropic Claude Code");

    // Normal turn: streamed deltas + authoritative message + usage.
    ws.call("session.send", json!({"session_id": session.id, "text": "hello"}))
        .await;
    let events = collect_turn(&mut ws, &session.id).await;
    assert_eq!(event_text(&events), "Hello, world");
    assert!(events
        .iter()
        .any(|e| matches!(&e.event, SessionEvent::AgentMessage { text } if text == "Hello, world")));
    assert!(events.iter().any(|e| matches!(
        &e.event,
        SessionEvent::Usage { input_tokens: Some(12), output_tokens: Some(4), cost_usd: Some(c), .. } if (*c - 0.002).abs() < 1e-9
    )));
    match events.last().unwrap().event.clone() {
        SessionEvent::TurnCompleted { status, .. } => assert_eq!(status, "completed"),
        other => panic!("expected TurnCompleted, got {other:?}"),
    }
    assert_monotonic_seq(&events);

    let (_, view) = srv
        .get(&paired.token, &format!("/api/v1/sessions/{}", session.id))
        .await;
    assert_eq!(view["external_id"], "sess_fake_1");
    assert_eq!(view["status"], "idle");

    // Approval answered over REST: approval request → allow → tool call + result.
    ws.call(
        "session.send",
        json!({"session_id": session.id, "text": "approve me"}),
    )
    .await;
    let req = wait_for_event(&mut ws, &session.id, |e| {
        matches!(e, SessionEvent::ApprovalRequest { .. })
    })
    .await;
    let (request_id, kind) = match req.event {
        SessionEvent::ApprovalRequest { request_id, kind, .. } => (request_id, kind),
        _ => unreachable!(),
    };
    assert_eq!(kind, ApprovalKind::Command);
    let (code, ack) = srv
        .post(
            &paired.token,
            &format!("/api/v1/sessions/{}/approvals/{request_id}", session.id),
            json!({"decision": "allow"}),
        )
        .await;
    assert_eq!(code, 200, "approval respond failed: {ack}");
    let rest = collect_until(&mut ws, &session.id, |e| {
        matches!(e, SessionEvent::TurnCompleted { .. })
    })
    .await;
    assert!(rest.iter().any(|e| matches!(
        &e.event,
        SessionEvent::ApprovalResolved {
            decision: ApprovalDecision::Allow,
            ..
        }
    )));
    assert!(rest.iter().any(|e| matches!(
        &e.event,
        SessionEvent::ToolCall { name, kind: ToolKind::Command, .. } if name == "Bash"
    )));
    assert!(rest.iter().any(|e| matches!(
        &e.event,
        SessionEvent::ToolCallUpdate { status: ToolStatus::Completed, output: Some(o), .. } if o == "hi"
    )));
    assert!(matches!(
        rest.last().unwrap().event,
        SessionEvent::TurnCompleted { .. }
    ));

    // Interrupt answered over REST.
    ws.call(
        "session.send",
        json!({"session_id": session.id, "text": "interrupt me"}),
    )
    .await;
    let delta = wait_for_event(&mut ws, &session.id, |e| {
        matches!(e, SessionEvent::AgentMessageDelta { .. })
    })
    .await;
    assert!(matches!(&delta.event, SessionEvent::AgentMessageDelta { text } if text == "working..."));
    let (code, ack) = srv
        .post(
            &paired.token,
            &format!("/api/v1/sessions/{}/interrupt", session.id),
            json!({}),
        )
        .await;
    assert_eq!(code, 200, "interrupt failed: {ack}");
    let rest = collect_until(&mut ws, &session.id, |e| {
        matches!(e, SessionEvent::TurnCompleted { .. })
    })
    .await;
    match rest.last().unwrap().event.clone() {
        SessionEvent::TurnCompleted { status, .. } => assert_eq!(status, "completed"),
        other => panic!("expected TurnCompleted, got {other:?}"),
    }

    // Usage endpoint aggregated the reported tokens/cost.
    let (code, usage) = srv.get(&paired.token, "/api/v1/usage").await;
    assert_eq!(code, 200);
    assert!(usage["total_requests"].as_u64().unwrap() >= 2);
    assert!(usage["input_tokens"].as_u64().unwrap() >= 12);
    assert!(usage["cost_usd"].as_f64().unwrap() >= 0.002);
    assert!(usage["rows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["agent"] == "claude-code"));
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_full_flow() {
    let srv = TestServer::start(TestOptions::default()).await;
    let (paired, mut ws, session) = new_ws_session(&srv, "acp:opencode").await;
    assert_eq!(session.agent, "acp:opencode");
    assert!(session.agent_name.contains("OpenCode"));

    // Normal turn.
    ws.call("session.send", json!({"session_id": session.id, "text": "hello"}))
        .await;
    let events = collect_turn(&mut ws, &session.id).await;
    assert_eq!(event_text(&events), "Hello from ACP");
    assert!(events
        .iter()
        .any(|e| matches!(e.event, SessionEvent::TurnCompleted { .. })));
    match events.last().unwrap().event.clone() {
        SessionEvent::TurnCompleted { status, .. } => assert_eq!(status, "completed"),
        other => panic!("expected TurnCompleted, got {other:?}"),
    }
    let (_, view) = srv
        .get(&paired.token, &format!("/api/v1/sessions/{}", session.id))
        .await;
    assert_eq!(view["external_id"], "ses_fake");

    // Permission request → allow → tool call/update + message mentioning allow_once.
    ws.call(
        "session.send",
        json!({"session_id": session.id, "text": "approve me"}),
    )
    .await;
    let req = wait_for_event(&mut ws, &session.id, |e| {
        matches!(e, SessionEvent::ApprovalRequest { .. })
    })
    .await;
    let (request_id, kind) = match req.event {
        SessionEvent::ApprovalRequest { request_id, kind, .. } => (request_id, kind),
        _ => unreachable!(),
    };
    assert_eq!(kind, ApprovalKind::Command);
    ws.call(
        "approval.respond",
        json!({"session_id": session.id, "request_id": request_id, "decision": "allow"}),
    )
    .await;
    let rest = collect_until(&mut ws, &session.id, |e| {
        matches!(e, SessionEvent::TurnCompleted { .. })
    })
    .await;
    assert!(rest.iter().any(|e| matches!(
        &e.event,
        SessionEvent::ToolCall {
            kind: ToolKind::Command,
            ..
        }
    )));
    assert!(rest.iter().any(|e| matches!(
        &e.event,
        SessionEvent::ToolCallUpdate { status: ToolStatus::Completed, output: Some(o), .. } if o == "hi"
    )));
    let text = event_text(&rest);
    assert!(
        text.contains("allow_once"),
        "expected chosen permission echoed, got {text:?}"
    );
    match rest.last().unwrap().event.clone() {
        SessionEvent::TurnCompleted { status, .. } => assert_eq!(status, "completed"),
        other => panic!("expected TurnCompleted, got {other:?}"),
    }

    // Interrupt: session/cancel → stopReason cancelled → interrupted.
    ws.call(
        "session.send",
        json!({"session_id": session.id, "text": "interrupt me"}),
    )
    .await;
    let delta = wait_for_event(&mut ws, &session.id, |e| {
        matches!(e, SessionEvent::AgentMessageDelta { .. })
    })
    .await;
    assert!(matches!(&delta.event, SessionEvent::AgentMessageDelta { text } if text == "working..."));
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
}

#[tokio::test(flavor = "multi_thread")]
async fn custom_cli_adapter_flow() {
    let srv = TestServer::start(TestOptions::default()).await;
    let (paired, mut ws, session) = new_ws_session(&srv, "custom:fake").await;
    assert_eq!(session.agent, "custom:fake");
    assert_eq!(session.agent_name, "fake");

    ws.call("session.send", json!({"session_id": session.id, "text": "hello"}))
        .await;
    let events = collect_turn(&mut ws, &session.id).await;
    assert_eq!(event_text(&events), "echo: hello\nplain line output\n");
    assert!(events.iter().any(|e| matches!(
        &e.event,
        SessionEvent::ToolCall { tool_call_id, name, kind: ToolKind::Search, title, .. }
            if tool_call_id == "t1" && name == "grep" && title == "search"
    )));
    assert!(events.iter().any(|e| matches!(
        &e.event,
        SessionEvent::ToolCallUpdate { tool_call_id, status: ToolStatus::Completed, output: Some(o), .. }
            if tool_call_id == "t1" && o == "found 2"
    )));
    match events.last().unwrap().event.clone() {
        SessionEvent::TurnCompleted { status, .. } => assert_eq!(status, "completed"),
        other => panic!("expected TurnCompleted, got {other:?}"),
    }
    let (_, view) = srv
        .get(&paired.token, &format!("/api/v1/sessions/{}", session.id))
        .await;
    assert_eq!(view["external_id"], "cust-sess-1");

    // Interrupt kills the long-running child process.
    ws.call(
        "session.send",
        json!({"session_id": session.id, "text": "please interrupt"}),
    )
    .await;
    let delta = wait_for_event(&mut ws, &session.id, |e| {
        matches!(e, SessionEvent::AgentMessageDelta { .. })
    })
    .await;
    assert!(matches!(&delta.event, SessionEvent::AgentMessageDelta { text } if text == "working..."));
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
    // The session is still alive and usable after the interrupt.
    ws.call("session.send", json!({"session_id": session.id, "text": "again"}))
        .await;
    let events = collect_turn(&mut ws, &session.id).await;
    assert_eq!(event_text(&events), "echo: again\nplain line output\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_endpoint_lists_all_builtin_and_custom_adapters() {
    let srv = TestServer::start(TestOptions::default()).await;
    let paired = srv.pair("手机").await;
    let (code, agents) = srv.get(&paired.token, "/api/v1/agents").await;
    assert_eq!(code, 200);
    let agents: Vec<AgentProbeView> = serde_json::from_value(agents).unwrap();
    let kinds: Vec<&str> = agents.iter().map(|a| a.kind.as_str()).collect();
    for expected in [
        "codex",
        "claude-code",
        "acp:opencode",
        "acp:gemini",
        "acp:qwen",
        "custom:fake",
    ] {
        assert!(
            kinds.contains(&expected),
            "missing adapter {expected} in {kinds:?}"
        );
    }
    let codex = agents.iter().find(|a| a.kind == "codex").unwrap();
    assert!(
        codex.available,
        "fake codex fixture should be detected: {codex:?}"
    );
    assert!(codex.capabilities.approvals && codex.capabilities.streaming && codex.capabilities.resume);

    let custom = agents.iter().find(|a| a.kind == "custom:fake").unwrap();
    assert!(custom.available);
    assert!(!custom.capabilities.approvals);
    assert!(custom.capabilities.interrupt);

    // gemini/qwen bins are deliberately missing in tests.
    let gemini = agents.iter().find(|a| a.kind == "acp:gemini").unwrap();
    assert!(!gemini.available);
}
