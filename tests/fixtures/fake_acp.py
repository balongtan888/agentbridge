#!/usr/bin/env python3
import sys, json

if "--version" in sys.argv:
    print("1.0.0-fake")
    sys.exit(0)

next_id = 100
pending_perm = None

def send(obj):
    print(json.dumps(obj), flush=True)

def ask_permission():
    global pending_perm
    pending_perm = next_id
    send({"jsonrpc": "2.0", "id": pending_perm, "method": "session/request_permission", "params": {
        "sessionId": "ses_fake",
        "toolCall": {"toolCallId": "call_1", "title": "Run echo hi", "kind": "execute", "status": "pending"},
        "options": [
            {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
            {"optionId": "reject_once", "name": "Reject once", "kind": "reject_once"}
        ]}})

for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": 1,
            "agentCapabilities": {"loadSession": True, "promptCapabilities": {"image": False, "audio": False, "embeddedContext": True},
                                   "sessionCapabilities": {"resume": {}, "close": {}}},
            "agentInfo": {"name": "Fake ACP", "version": "0.0.1"},
            "authMethods": []}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "ses_fake"}})
    elif method == "session/resume":
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/set_config_option":
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/prompt":
        text = params["prompt"][0]["text"]
        sid = params["sessionId"]
        if "approve me" in text:
            ask_permission()
            # wait for the permission response
            for l2 in sys.stdin:
                m2 = json.loads(l2)
                if m2.get("id") == pending_perm:
                    outcome = m2.get("result", {}).get("outcome", {})
                    chosen = outcome.get("optionId", outcome.get("outcome", "?"))
                    break
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                "sessionUpdate": "tool_call", "toolCallId": "call_1", "title": "Run echo hi", "kind": "execute", "status": "in_progress"}}})
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                "sessionUpdate": "tool_call_update", "toolCallId": "call_1", "status": "completed",
                "content": [{"type": "content", "content": {"type": "text", "text": "hi"}}]}}})
            sid_msg = "Approval result: " + str(chosen)
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": sid_msg}}}})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        elif "interrupt me" in text:
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "working..."}}}})
            # wait for session/cancel notification
            for l2 in sys.stdin:
                m2 = json.loads(l2)
                if m2.get("method") == "session/cancel":
                    break
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "cancelled"}})
        else:
            for chunk in ["Hello", " from", " ACP"]:
                send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {
                    "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": chunk}}}})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
