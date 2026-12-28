#!/usr/bin/env bash
# AgentBridge 端到端走查脚本（curl + python3 解析 JSON，无其他依赖）。
#
# 前置：服务端已启动，例如：
#   agentbridge-server serve --bind 127.0.0.1:8642 --web-dir apps/web/dist --workspace /tmp/ab-demo/ws
# 用法：
#   ./examples/curl-walkthrough.sh <配对码> [Agent kind] [工作目录]
#   BASE_URL=http://127.0.0.1:8642 ./examples/curl-walkthrough.sh ABCD-EFGH codex /tmp/ab-demo/ws
#
# 流程：配对拿 Token → 查看 Agent 探测结果 → 建会话并等握手完成 → 发一条消息
#       → 轮询事件直到 TurnCompleted → 打印事件时间线。
set -euo pipefail

BASE_URL="${BASE_URL:-http://127.0.0.1:8642}"
CODE="${1:-${AGENTBRIDGE_PAIR_CODE:-}}"
AGENT="${2:-codex}"
CWD="${3:-$PWD}"
PROMPT="${PROMPT:-say hello in one short sentence}"

if [[ -z "$CODE" ]]; then
  echo "usage: $0 <pair-code> [agent-kind] [cwd]" >&2
  echo "  (也可用环境变量 AGENTBRIDGE_PAIR_CODE 提供配对码)" >&2
  exit 1
fi
command -v curl >/dev/null || { echo "curl not found" >&2; exit 1; }
command -v python3 >/dev/null || { echo "python3 not found (used to parse JSON)" >&2; exit 1; }

jget() { python3 -c "import sys,json;d=json.load(sys.stdin);
for k in sys.argv[1].split('.'):
    d = d[int(k)] if isinstance(d, list) and k.lstrip('-').isdigit() else d.get(k)
    if d is None: break
print('' if d is None else d)" "$1"; }

echo "==> 1. 配对：POST $BASE_URL/api/v1/pair"
PAIR_JSON="$(curl -sS -X POST "$BASE_URL/api/v1/pair" \
  -H 'content-type: application/json' \
  -d "$(python3 -c 'import json,sys; print(json.dumps({"code": sys.argv[1], "device_name": "curl-walkthrough", "device_kind": "cli"}))' "$CODE")")"
TOKEN="$(printf '%s' "$PAIR_JSON" | jget token 2>/dev/null || true)"
if [[ -z "$TOKEN" ]]; then
  echo "配对失败，响应：$PAIR_JSON" >&2
  exit 1
fi
echo "    token = ${TOKEN:0:8}…（只显示前 8 位）"
AUTH=(-H "authorization: Bearer $TOKEN")

echo "==> 2. Agent 探测：GET /api/v1/agents"
AGENTS_JSON="$(curl -sS "$BASE_URL/api/v1/agents" "${AUTH[@]}")"
printf '%s' "$AGENTS_JSON" | python3 -c "import sys,json
for a in json.load(sys.stdin):
    print('    %-14s available=%-5s version=%s' % (a['kind'], a['available'], a.get('version')))"

echo "==> 3. 建会话：POST /api/v1/sessions (agent=$AGENT, cwd=$CWD)"
SESSION_JSON="$(curl -sS -X POST "$BASE_URL/api/v1/sessions" "${AUTH[@]}" \
  -H 'content-type: application/json' \
  -d "$(python3 -c 'import json,sys; print(json.dumps({"agent": sys.argv[1], "cwd": sys.argv[2], "title": "curl walkthrough"}))' "$AGENT" "$CWD")")"
SID="$(printf '%s' "$SESSION_JSON" | jget id 2>/dev/null || true)"
if [[ -z "$SID" ]]; then
  echo "建会话失败，响应：$SESSION_JSON" >&2
  exit 1
fi
echo "    session id = $SID"

echo "==> 4. 等握手完成（status=idle）"
for _ in $(seq 1 60); do
  VIEW="$(curl -sS "$BASE_URL/api/v1/sessions/$SID" "${AUTH[@]}")"
  STATUS="$(printf '%s' "$VIEW" | jget status)"
  PROJECTION="$(printf '%s' "$VIEW" | jget external_id)"
  if [[ "$STATUS" == "idle" ]]; then break; fi
  if [[ "$STATUS" == "error" ]]; then echo "握手失败：$VIEW" >&2; exit 1; fi
  sleep 0.25
done
echo "    status=$STATUS external_id=$PROJECTION"

echo "==> 5. 发消息：POST /api/v1/sessions/$SID/messages"
curl -sS -X POST "$BASE_URL/api/v1/sessions/$SID/messages" "${AUTH[@]}" \
  -H 'content-type: application/json' \
  -d "$(python3 -c 'import json,sys; print(json.dumps({"text": sys.argv[1]}))' "$PROMPT")"
echo

echo "==> 6. 轮询事件直到 TurnCompleted"
EVENTS_JSON=""
for _ in $(seq 1 120); do
  EVENTS_JSON="$(curl -sS "$BASE_URL/api/v1/sessions/$SID/events?since_seq=0&limit=2000" "${AUTH[@]}")"
  DONE="$(printf '%s' "$EVENTS_JSON" | python3 -c "import sys,json
evs=json.load(sys.stdin)['events']
print('yes' if any(e['event'].get('type')=='turn_completed' for e in evs) else 'no')")"
  if [[ "$DONE" == "yes" ]]; then break; fi
  sleep 0.5
done

printf '%s' "$EVENTS_JSON" | python3 -c "import sys,json
page=json.load(sys.stdin)
for e in page['events']:
    ev=e['event']; t=ev.get('type')
    if t=='agent_message_delta': line=repr(ev.get('text',''))
    elif t=='agent_message': line=repr(ev.get('text',''))
    elif t=='tool_call': line='%s (%s)' % (ev.get('title') or ev.get('name'), ev.get('kind'))
    elif t=='tool_call_update': line='%s %s' % (ev.get('tool_call_id'), ev.get('status'))
    elif t=='approval_request': line='%s: %s' % (ev.get('kind'), ev.get('title'))
    elif t=='turn_completed': line='status=%s' % ev.get('status')
    elif t=='status_changed': line=ev.get('status')
    else: line=''
    print('    #%-3s %-22s %s' % (e['seq'], t, line))
print('--- final status: %s, last_seq: %s' % (page['events'][-1]['event'].get('status','') if page['events'] else '', page.get('last_seq')))"

echo "==> 7. 停止并删除会话"
curl -sS -X POST "$BASE_URL/api/v1/sessions/$SID/stop" "${AUTH[@]}" >/dev/null || true
curl -sS -X DELETE "$BASE_URL/api/v1/sessions/$SID" "${AUTH[@]}" >/dev/null || true
echo "done."