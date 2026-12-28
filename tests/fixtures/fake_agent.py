#!/usr/bin/env python3
import os, sys, json

prompt = os.environ.get("AGENTBRIDGE_PROMPT", "")
resume = os.environ.get("AGENTBRIDGE_RESUME_ID", "")
print(json.dumps({"type": "session_id", "id": "cust-sess-1"}), flush=True)
if "interrupt" in prompt:
    print(json.dumps({"type": "text", "text": "working..."}), flush=True)
    import time
    time.sleep(30)
    sys.exit(0)
print(json.dumps({"type": "text", "text": "echo: " + prompt}), flush=True)
print(json.dumps({"type": "tool_call", "id": "t1", "name": "grep", "title": "search", "kind": "search"}), flush=True)
print(json.dumps({"type": "tool_result", "id": "t1", "status": "completed", "output": "found 2"}), flush=True)
print("plain line output", flush=True)
print(json.dumps({"type": "done", "status": "completed"}), flush=True)
