# 示例

| 文件 | 说明 |
| --- | --- |
| `config.json` | `~/.agentbridge/config.json` 的字段示例（含 `custom_agents`） |
| `curl-walkthrough.sh` | 纯 curl + python3 的端到端走查：配对 → 探测 Agent → 建会话 → 发消息 → 轮询事件 → 清理 |
| `python_ws_client.py` | 使用 `websockets` 库的 WebSocket 客户端示例：实时打印事件、自动回答审批 |
| `custom-agent/echo_agent.py` | 自定义 CLI Agent 示例：实现 custom 适配器的 stdout JSON 迷你协议 |

## 快速体验

```bash
# 1) 启动服务（终端 A）；首次启动会输出配对码 XXXX-XXXX
cargo run -p agentbridge-server -- serve --bind 127.0.0.1:8642 --web-dir apps/web/dist --workspace /tmp/ab-demo

# 2) curl 走查（终端 B）
./examples/curl-walkthrough.sh ABCD-EFGH codex /tmp/ab-demo

# 3) Python WebSocket 示例（需要 pip install websockets；自动新建会话）
python3 examples/python_ws_client.py --base http://127.0.0.1:8642 --code ABCD-EFGH --agent codex --cwd /tmp/ab-demo "hello"
```

> 配对码是一次性的：每个示例脚本都会消耗一个配对码。可以提前多生成几个，或在服务启动时查看终端输出的新码，或已配对后调用 `POST /api/v1/devices/pairing-code`（在手机端「设备」页也有按钮）。

## 使用自定义 Agent 示例

1. 把 `config.json` 中的 `custom_agents[0].template` 里的路径改成 `echo_agent.py` 的绝对路径，并复制到 `~/.agentbridge/config.json`（或用环境变量 `AGENTBRIDGE_CUSTOM_AGENTS='[{"name":"echo","template":"python3 /abs/path/echo_agent.py {prompt}"}]'`）。
2. 重启服务后 `GET /api/v1/agents` 会多出 `kind: "custom:echo"`，`available: true`。
3. 新建会话时 `agent` 填 `custom:echo`，发消息后即可看到流式文本、工具调用事件与 `external_id: "echo-1"`；第二回合模板会通过 `AGENTBRIDGE_RESUME_ID` 收到 `echo-1`。

## curl 直接调用（不使用脚本）

```bash
BASE=http://127.0.0.1:8642
# 配对
TOKEN=$(curl -sS -X POST $BASE/api/v1/pair -H 'content-type: application/json' \
  -d '{"code":"ABCD-EFGH","device_name":"my-cli"}' | python3 -c 'import sys,json;print(json.load(sys.stdin)["token"])')

# 看 Agent
curl -sS $BASE/api/v1/agents -H "authorization: Bearer $TOKEN" | python3 -m json.tool

# 建会话（cwd 必须是 workspace roots 之内已存在的目录）
SID=$(curl -sS -X POST $BASE/api/v1/sessions -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '{"agent":"codex","cwd":"/tmp/ab-demo"}' \
  | python3 -c 'import sys,json;print(json.load(sys.stdin)["id"])')

# 发消息
curl -sS -X POST $BASE/api/v1/sessions/$SID/messages -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '{"text":"hello"}'

# 看事件
curl -sS "$BASE/api/v1/sessions/$SID/events?since_seq=0" -H "authorization: Bearer $TOKEN" | python3 -m json.tool
```

更完整的接口说明见 [`docs/API.md`](../docs/API.md)。