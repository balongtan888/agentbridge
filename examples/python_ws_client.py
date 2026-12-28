#!/usr/bin/env python3
"""AgentBridge WebSocket 最小客户端示例（依赖 `pip install websockets`，Python 3.9+）。

功能：
  1. 用配对码兑换设备 Token（如果没有现成 Token）；
  2. 建立 /ws 连接并读取 hello；
  3. `session.subscribe` 打开已有会话（或 `session.send` 新建？——不，本示例需要已有 session id）；
  4. `session.send` 发一条消息，实时打印事件；遇到审批请求按 --approval 自动回答；
  5. 收到 `turn_completed` 后退出。

用法：
  python3 examples/python_ws_client.py --base http://127.0.0.1:8642 --code ABCD-EFGH --session <id> "hello"
  python3 examples/python_ws_client.py --base http://127.0.0.1:8642 --token <device-token> --session <id> "hello"
  # 不带 --session 时会自动新建一个 codex 会话（工作目录 = 当前目录或 --cwd）：
  python3 examples/python_ws_client.py --base http://127.0.0.1:8642 --code ABCD-EFGH --agent codex --cwd /tmp/proj "hello"
"""
from __future__ import annotations

import argparse
import asyncio
import json
import sys
import urllib.request

try:
    import websockets
except ImportError:  # pragma: no cover
    print("请先安装依赖：pip install websockets", file=sys.stderr)
    sys.exit(1)


def http_json(method: str, url: str, body=None, token: str | None = None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("content-type", "application/json")
    if token:
        req.add_header("authorization", f"Bearer {token}")
    with urllib.request.urlopen(req, timeout=30) as resp:
        return json.loads(resp.read().decode())


def api_base(base: str) -> str:
    return base.rstrip("/")


def ws_base(base: str) -> str:
    b = base.rstrip("/")
    if b.startswith("https://"):
        return "wss://" + b[len("https://"):]
    if b.startswith("http://"):
        return "ws://" + b[len("http://"):]
    return b


async def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", default="http://127.0.0.1:8642")
    ap.add_argument("--code", help="一次性配对码（无 --token 时使用）")
    ap.add_argument("--token", help="已有设备 Token")
    ap.add_argument("--session", help="已有会话 id；不给则新建")
    ap.add_argument("--agent", default="codex", help="新建会话使用的 Agent kind")
    ap.add_argument("--cwd", default=None, help="新建会话的工作目录（默认当前目录）")
    ap.add_argument("--approval", default="allow", choices=["allow", "deny", "cancel"], help="遇到审批时自动回答")
    ap.add_argument("prompt", nargs="?", default="say hello in one short sentence")
    args = ap.parse_args()

    base = api_base(args.base)
    token = args.token
    if not token:
        if not args.code:
            print("需要 --token 或 --code", file=sys.stderr)
            return 2
        paired = http_json("POST", f"{base}/api/v1/pair", {"code": args.code, "device_name": "python-ws-example", "device_kind": "cli"})
        token = paired["token"]
        print(f"paired device: {paired['device']['id']}")

    sid = args.session
    if not sid:
        import os
        cwd = args.cwd or os.getcwd()
        sess = http_json("POST", f"{base}/api/v1/sessions", {"agent": args.agent, "cwd": cwd, "title": "python ws example"}, token)
        sid = sess["id"]
        print(f"created session: {sid} status={sess['status']}")
        # 等握手完成
        for _ in range(80):
            view = http_json("GET", f"{base}/api/v1/sessions/{sid}", token=token)
            if view["status"] == "idle":
                break
            if view["status"] == "error":
                print("handshake failed:", view, file=sys.stderr)
                return 1
            await asyncio.sleep(0.25)
        print(f"session ready: external_id={view.get('external_id')}")

    url = f"{ws_base(args.base)}/ws?token={token}"
    async with websockets.connect(url, max_size=8 * 1024 * 1024) as ws:
        hello = json.loads(await ws.recv())
        print(f"hello: server={hello.get('server', {}).get('version')} device={hello.get('device', {}).get('name')}")

        next_id = 0

        async def call(method, params):
            nonlocal next_id
            next_id += 1
            rid = f"py-{next_id}"
            await ws.send(json.dumps({"type": "request", "id": rid, "method": method, "params": params}))
            return rid

        # 请求与事件会交错到达，所以用统一读循环 + 待处理请求表。
        pending = {}

        async def reader():
            while True:
                msg = json.loads(await ws.recv())
                kind = msg.get("type")
                if kind == "response":
                    fut = pending.pop(msg.get("id"), None)
                    if fut and not fut.done():
                        fut.set_result(msg)
                elif kind == "event":
                    ev = msg["event"]
                    t = ev.get("type")
                    if t in ("agent_message_delta", "reasoning_delta"):
                        print(ev.get("text", ""), end="", flush=True)
                    elif t in ("agent_message",):
                        print(f"\n[agent_message] {ev.get('text','')}")
                    elif t == "tool_call":
                        print(f"\n[tool_call] {ev.get('title') or ev.get('name')} ({ev.get('kind')})")
                    elif t == "tool_call_update":
                        print(f"[tool_call_update] {ev.get('tool_call_id')} -> {ev.get('status')}")
                    elif t == "command_output":
                        print(f"[command_output] {ev.get('text','')}", end="")
                    elif t == "approval_request":
                        print(f"\n[approval_request] {ev.get('title')} -> auto {args.approval}")
                        rid = f"ap-{msg['seq']}"
                        pending[rid] = asyncio.get_running_loop().create_future()
                        await ws.send(json.dumps({"type": "request", "id": rid, "method": "approval.respond",
                                                  "params": {"session_id": sid, "request_id": ev["request_id"], "decision": args.approval}}))
                    elif t == "turn_completed":
                        print(f"\n[turn_completed] status={ev.get('status')} error={ev.get('error')}")
                        return
                    elif t == "error":
                        print(f"\n[error] {ev.get('message')}")
                    elif t == "status_changed":
                        print(f"[status] {ev.get('status')}")
                elif kind == "session_updated":
                    s = msg.get("session", {})
                    print(f"[session_updated] status={s.get('status')} live={s.get('live')}")
                elif kind == "error":
                    print(f"\n[ws error] {msg.get('message')}")
                # pong / 其它帧忽略

        task = asyncio.create_task(reader())
        rid = f"sub-1"
        pending[rid] = asyncio.get_running_loop().create_future()
        await ws.send(json.dumps({"type": "request", "id": rid, "method": "session.subscribe", "params": {"session_id": sid, "since_seq": 0}}))
        sub = await pending[rid]
        print(f"subscribed: {len(sub.get('result', {}).get('events', []))} events, last_seq={sub.get('result', {}).get('last_seq')}")

        rid = f"snd-1"
        pending[rid] = asyncio.get_running_loop().create_future()
        await ws.send(json.dumps({"type": "request", "id": rid, "method": "session.send", "params": {"session_id": sid, "text": args.prompt}}))
        resp = await pending[rid]
        if not resp.get("ok"):
            print("send failed:", resp.get("error"), file=sys.stderr)
            task.cancel()
            return 1

        await task  # reader 在 turn_completed 时返回
    return 0


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))