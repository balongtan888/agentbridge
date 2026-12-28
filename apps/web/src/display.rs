//! Builds renderable transcript items from the raw event timeline.

use agentbridge_protocol::*;

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    User { key: String, text: String },
    Assistant { key: String, text: String },
    Reasoning { key: String, text: String },
    Plan { key: String, steps: Vec<PlanStep> },
    Tool { key: String, name: String, title: String, detail: Option<String>, status: ToolStatus, output: Option<String> },
    Approval { key: String, request_id: String, kind: ApprovalKind, title: String, detail: Option<String>, resolved: Option<String> },
    FileChange { key: String, path: String, change: String, diff: Option<String> },
    Notice { key: String, text: String },
    Error { key: String, text: String },
    TurnEnd { key: String, status: String, error: Option<String> },
}

impl Item {
    pub fn key(&self) -> String {
        match self {
            Item::User { key, .. }
            | Item::Assistant { key, .. }
            | Item::Reasoning { key, .. }
            | Item::Plan { key, .. }
            | Item::Tool { key, .. }
            | Item::Approval { key, .. }
            | Item::FileChange { key, .. }
            | Item::Notice { key, .. }
            | Item::Error { key, .. }
            | Item::TurnEnd { key, .. } => key.clone(),
        }
    }
}

/// Compress a session's event stream into display items.
pub fn build_items(events: &[EventEnvelope]) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    for env in events {
        let seq = env.seq;
        match &env.event {
            SessionEvent::UserMessage { text } => {
                items.push(Item::User { key: format!("u{seq}"), text: text.clone() });
            }
            SessionEvent::AgentMessageDelta { text } => {
                if let Some(Item::Assistant { text: t, .. }) = items.last_mut() {
                    t.push_str(text);
                } else {
                    items.push(Item::Assistant { key: format!("a{seq}"), text: text.clone() });
                }
            }
            SessionEvent::AgentMessage { text } => match items.last_mut() {
                Some(Item::Assistant { text: t, .. }) => {
                    if text == t || text.is_empty() {
                        // Already streamed via deltas.
                    } else if text.starts_with(t.as_str()) {
                        *t = text.clone();
                    } else {
                        items.push(Item::Assistant { key: format!("a{seq}"), text: text.clone() });
                    }
                }
                _ => items.push(Item::Assistant { key: format!("a{seq}"), text: text.clone() }),
            },
            SessionEvent::ReasoningDelta { text } => {
                if let Some(Item::Reasoning { text: t, .. }) = items.last_mut() {
                    t.push_str(text);
                } else {
                    items.push(Item::Reasoning { key: format!("r{seq}"), text: text.clone() });
                }
            }
            SessionEvent::Plan { steps } => {
                items.push(Item::Plan { key: format!("p{seq}"), steps: steps.clone() });
            }
            SessionEvent::ToolCall { tool_call_id, name, title, detail, status, .. } => {
                items.push(Item::Tool {
                    key: format!("t{tool_call_id}"),
                    name: name.clone(),
                    title: title.clone(),
                    detail: detail.clone(),
                    status: *status,
                    output: None,
                });
            }
            SessionEvent::ToolCallUpdate { tool_call_id, status, output, exit_code } => {
                let target = format!("t{tool_call_id}");
                let mut found = false;
                for it in items.iter_mut().rev() {
                    if let Item::Tool { key, status: st, output: out, .. } = it {
                        if *key == target {
                            *st = *status;
                            if let Some(o) = output {
                                *out = Some(o.clone());
                            }
                            if let Some(code) = exit_code {
                                if *code != 0 {
                                    let text = out.get_or_insert_with(String::new);
                                    if !text.contains("[exit code") {
                                        if !text.is_empty() && !text.ends_with('\n') {
                                            text.push('\n');
                                        }
                                        text.push_str(&format!("[exit code {code}]"));
                                    }
                                }
                            }
                            found = true;
                            break;
                        }
                    }
                }
                if !found {
                    items.push(Item::Tool {
                        key: target,
                        name: "tool".into(),
                        title: tool_call_id.clone(),
                        detail: None,
                        status: *status,
                        output: output.clone(),
                    });
                }
            }
            SessionEvent::CommandOutput { tool_call_id, text } => {
                if let Some(tid) = tool_call_id {
                    let target = format!("t{tid}");
                    for it in items.iter_mut().rev() {
                        if let Item::Tool { key, output, .. } = it {
                            if *key == target {
                                output.get_or_insert_with(String::new).push_str(text);
                                break;
                            }
                        }
                    }
                }
            }
            SessionEvent::ApprovalRequest { request_id, kind, title, detail, .. } => {
                items.push(Item::Approval {
                    key: format!("ap{request_id}"),
                    request_id: request_id.clone(),
                    kind: *kind,
                    title: title.clone(),
                    detail: detail.clone(),
                    resolved: None,
                });
            }
            SessionEvent::ApprovalResolved { request_id, decision, .. } => {
                for it in items.iter_mut().rev() {
                    if let Item::Approval { request_id: rid, resolved, .. } = it {
                        if rid == request_id {
                            *resolved = Some(decision.as_str().to_string());
                            break;
                        }
                    }
                }
            }
            SessionEvent::FileChange { path, change, diff } => {
                items.push(Item::FileChange { key: format!("f{seq}"), path: path.clone(), change: change.clone(), diff: diff.clone() });
            }
            SessionEvent::TurnCompleted { status, error, .. } => {
                // Any approval that never got an explicit decision belongs to a finished turn.
                for it in items.iter_mut().rev() {
                    if let Item::Approval { resolved, .. } = it {
                        if resolved.is_none() {
                            *resolved = Some("expired".into());
                        }
                    }
                }
                items.push(Item::TurnEnd { key: format!("e{seq}"), status: status.clone(), error: error.clone() });
            }
            SessionEvent::Notice { message } => {
                items.push(Item::Notice { key: format!("n{seq}"), text: message.clone() });
            }
            SessionEvent::Error { message } => {
                items.push(Item::Error { key: format!("x{seq}"), text: message.clone() });
            }
            SessionEvent::TurnStarted { .. } | SessionEvent::Usage { .. } | SessionEvent::StatusChanged { .. } => {}
        }
    }
    items
}

/// Approvals still awaiting a decision.
pub fn pending_approvals(events: &[EventEnvelope]) -> Vec<(String, ApprovalKind, String, Option<String>)> {
    let mut open: Vec<(String, ApprovalKind, String, Option<String>)> = Vec::new();
    for env in events {
        match &env.event {
            SessionEvent::ApprovalRequest { request_id, kind, title, detail, .. } => {
                open.push((request_id.clone(), *kind, title.clone(), detail.clone()));
            }
            SessionEvent::ApprovalResolved { request_id, .. } => {
                open.retain(|(rid, ..)| rid != request_id);
            }
            SessionEvent::TurnCompleted { .. } => open.clear(),
            _ => {}
        }
    }
    open
}

/// Latest reported usage in the timeline (for a compact footer).
pub fn last_usage(events: &[EventEnvelope]) -> Option<(Option<u64>, Option<u64>, Option<f64>)> {
    events.iter().rev().find_map(|e| match &e.event {
        SessionEvent::Usage { input_tokens, output_tokens, cost_usd, .. } => Some((*input_tokens, *output_tokens, *cost_usd)),
        _ => None,
    })
}