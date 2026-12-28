#!/usr/bin/env python3
import sys, json, os

if "--version" in sys.argv:
    print("codex-cli 0.0.0-fake")
    sys.exit(0)

state = {"thread_seq": 0, "approvals": {}}

def send(obj):
    print(json.dumps(obj), flush=True)

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        send({"id": mid, "result": {"userAgent": "fake-codex/0.0.1"}})
        continue
    if method == "initialized":
        continue
    if method == "thread/start":
        state["thread_seq"] += 1
        tid = "thr_" + str(state["thread_seq"])
        send({"id": mid, "result": {"thread": {"id": tid, "cwd": params.get("cwd"), "status": {"type": "idle"}}}})
        continue
    if method == "thread/resume":
        send({"id": mid, "result": {"thread": {"id": params.get("threadId"), "status": {"type": "idle"}}}})
        continue
    if method == "turn/start":
        tid = params.get("threadId")
        text = params["input"][0]["text"]
        turn = "turn_1"
        send({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": turn, "status": "inProgress", "items": []}}})
        # Respond to turn/start right away like the real app-server does; approval
        # requests and item events are streamed afterwards.
        send({"id": mid, "result": {"turn": {"id": turn, "status": "inProgress", "items": []}}})
        if "approve me" in text:
            # emit a command item + approval request, wait for the decision synchronously
            item_id = "item_cmd_1"
            send({"method": "item/started", "params": {"threadId": tid, "turnId": turn, "item": {
                "id": item_id, "type": "commandExecution", "command": "rm -rf build", "cwd": "/tmp", "status": "inProgress"}}})
            send({"id": 9001, "method": "item/commandExecution/requestApproval",
                  "params": {"threadId": tid, "turnId": turn, "itemId": item_id, "command": "rm -rf build", "cwd": "/tmp"}})
            # block until the response arrives on stdin
            for l2 in sys.stdin:
                m2 = json.loads(l2)
                if m2.get("id") == 9001:
                    decision = m2.get("result", {}).get("decision", "decline")
                    break
            send({"method": "item/commandExecution/outputDelta", "params": {"threadId": tid, "turnId": turn, "itemId": item_id, "delta": "deleted\n"}})
            send({"method": "item/completed", "params": {"threadId": tid, "turnId": turn, "item": {
                "id": item_id, "type": "commandExecution", "command": "rm -rf build", "status": "completed" if decision == "accept" else "declined",
                "aggregatedOutput": "deleted\n", "exitCode": 0 if decision == "accept" else 1}}})
            send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn, "status": "completed", "items": []}}})
            continue
        if "interrupt me" in text:
            # wait for turn/interrupt then complete as interrupted
            for l2 in sys.stdin:
                m2 = json.loads(l2)
                if m2.get("method") == "turn/interrupt":
                    send({"id": m2.get("id"), "result": {}})
                    send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn, "status": "interrupted", "items": []}}})
                    break
            continue
        # normal streaming turn
        for chunk in ["Hello", ", ", "world"]:
            send({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": turn, "itemId": "item_msg_1", "delta": chunk}})
        send({"method": "item/completed", "params": {"threadId": tid, "turnId": turn, "item": {
            "id": "item_msg_1", "type": "agentMessage", "text": "Hello, world"}}})
        send({"method": "thread/tokenUsage/updated", "params": {"threadId": tid, "turnId": turn,
              "tokenUsage": {"last": {"inputTokens": 10, "outputTokens": 5, "totalTokens": 15, "cachedInputTokens": 0, "reasoningOutputTokens": 0},
                             "total": {"inputTokens": 10, "outputTokens": 5, "totalTokens": 15, "cachedInputTokens": 0, "reasoningOutputTokens": 0}}}})
        send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn, "status": "completed", "items": []}}})
        continue
