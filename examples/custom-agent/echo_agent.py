#!/usr/bin/env python3
"""AgentBridge custom adapter 示例：一个遵循 stdout 迷你协议的最小 Agent。

用法（通过 custom_agents 模板调用）：
    python3 echo_agent.py "<prompt>"
或依赖环境变量 AGENTBRIDGE_PROMPT / AGENTBRIDGE_RESUME_ID。

stdout 每行一个事件（见 docs/ADAPTERS.md §2.4）：
  {"type":"session_id","id":"echo-1"}                    设置可恢复的会话 id
  {"type":"text","text":"..."}                           流式增量文本
  {"type":"tool_call","id":"t1","name":"uppercase","title":"uppercase prompt","kind":"other"}
  {"type":"tool_result","id":"t1","status":"completed","output":"..."}
  {"type":"done","status":"completed"}
"""
import json
import os
import sys
import time

def emit(obj):
    print(json.dumps(obj, ensure_ascii=False), flush=True)

def main() -> int:
    prompt = sys.argv[1] if len(sys.argv) > 1 else os.environ.get("AGENTBRIDGE_PROMPT", "")
    resume_id = os.environ.get("AGENTBRIDGE_RESUME_ID", "")
    if not prompt:
        emit({"type": "error", "message": "empty prompt"})
        return 1

    # 第一次运行时告知会话 id；之后 AgentBridge 会在后续回合通过 AGENTBRIDGE_RESUME_ID 传回。
    if not resume_id:
        emit({"type": "session_id", "id": "echo-1"})
    else:
        emit({"type": "text", "text": f"[resumed {resume_id}]\n"})

    emit({"type": "tool_call", "id": "t1", "name": "uppercase", "title": "uppercase prompt", "kind": "other"})
    time.sleep(0.05)
    upper = prompt.upper()
    emit({"type": "tool_result", "id": "t1", "status": "completed", "output": upper})

    emit({"type": "text", "text": "echo: "})
    for ch in prompt:
        emit({"type": "text", "text": ch})
        time.sleep(0.005)
    emit({"type": "message", "text": f"echo: {prompt}"})
    emit({"type": "done", "status": "completed"})
    return 0

if __name__ == "__main__":
    sys.exit(main())
