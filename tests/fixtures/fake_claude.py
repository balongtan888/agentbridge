#!/usr/bin/env python3
import sys, json

if "--version" in sys.argv:
    print("2.0.0-fake (Claude Code)")
    sys.exit(0)

state = {"session": "sess_fake_1", "turn": 0}

def send(obj):
    print(json.dumps(obj), flush=True)

def wait_control(subtype):
    for line in sys.stdin:
        line = line.strip()
        if not line: continue
        m = json.loads(line)
        if m.get("type") == "control_request" and m.get("request", {}).get("subtype") == subtype:
            return m
        if m.get("type") == "control_response":
            return m
    return None

for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    if msg.get("type") == "user":
        text = msg["message"]["content"][0]["text"]
        state["turn"] += 1
        send({"type": "system", "subtype": "init", "session_id": state["session"], "model": "claude-fake", "cwd": "/tmp"})
        if "approve me" in text:
            send({"type": "control_request", "request_id": "req_1", "request": {
                "subtype": "can_use_tool", "tool_name": "Bash",
                "input": {"command": "echo hi", "description": "say hi"},
                "tool_use_id": "toolu_1", "decision_reason": "requires approval"}})
            resp = wait_control("can_use_tool")
            behavior = "unknown"
            if resp and resp.get("type") == "control_response":
                behavior = resp["response"]["response"].get("behavior", "unknown")
            send({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "echo hi"}}]}})
            send({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": "hi", "is_error": False}]}})
            send({"type": "result", "subtype": "success", "is_error": False, "result": "done " + behavior,
                  "session_id": state["session"], "total_cost_usd": 0.001,
                  "usage": {"input_tokens": 20, "output_tokens": 5}})
            continue
        if "interrupt me" in text:
            send({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "working..."}}})
            wait_control("interrupt")
            send({"type": "result", "subtype": "success", "is_error": False, "result": "interrupted",
                  "session_id": state["session"], "total_cost_usd": 0.0,
                  "usage": {"input_tokens": 3, "output_tokens": 1}})
            continue
        send({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "Hello"}}})
        send({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": ", world"}}})
        send({"type": "assistant", "message": {"content": [{"type": "text", "text": "Hello, world"}]}})
        send({"type": "result", "subtype": "success", "is_error": False, "result": "Hello, world",
              "session_id": state["session"], "total_cost_usd": 0.002,
              "usage": {"input_tokens": 12, "output_tokens": 4}})
