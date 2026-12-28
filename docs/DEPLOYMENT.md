# 部署指南

AgentBridge 由三个可独立部署的部分组成：

- **agentbridge-server**：运行在「有 Agent CLI、有代码」的那台电脑上的守护进程（REST + WebSocket + 静态 Web 客户端）。
- **agentbridge-relay**：可选的房间式 WebSocket 纯转发中转（独立部署；服务端/手机端自动桥接尚未内置，见 §5 说明与 `ROADMAP.md`）。
- **Web 客户端**（`apps/web/dist`，Leptos WASM 静态文件）：由 `agentbridge-server` 直接托管，不单独部署。

> 安全底线：`agentbridge-server` 的默认监听地址是 `127.0.0.1:8642`，只允许本机访问。把它暴露到公网时**必须**套一层 TLS 反向代理（Caddy / nginx / Tailscale Serve / Cloudflare Tunnel 等），否则设备 Token 与配对码会明文传输。

---

## 1. 直接运行（推荐起步方式）

### 1.1 构建

前置：Rust ≥ 1.85（stable，见根 `Cargo.toml` 的 `rust-version`）、`wasm32-unknown-unknown` 目标与 `wasm-bindgen-cli`（仅构建 Web 客户端需要）。

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130   # 需与 Cargo.lock 中的 wasm-bindgen 版本一致

# 1) 构建 Web 客户端到 apps/web/dist
./scripts/build-web.sh

# 2) 构建服务端与 Relay（release）
cargo build --release -p agentbridge-server -p agentbridge-relay
# 产物：target/release/agentbridge-server、target/release/agentbridge-relay
```

Linux 上若提示缺少 OpenSSL 头文件，本项目使用 `rustls`，一般不需要；仅需 `pkg-config` 与 C 编译器（`ring` 需要）。

### 1.2 首次启动

```bash
./target/release/agentbridge-server serve \
  --bind 127.0.0.1:8642 \
  --web-dir ./apps/web/dist \
  --workspace "$HOME/projects" \
  --workspace "$HOME/work"
```

- 首次启动会在数据目录（默认 `~/.agentbridge`）创建 `agentbridge.db`（SQLite）、`master.key`（权限 0600，AES-256-GCM 主密钥）与 `config.json`（如不存在则写入默认值）。
- 因尚未配对任何设备，终端会打印一次性**配对码**（`XXXX-XXXX`，默认 10 分钟有效）和 ASCII 二维码（若设置了 `public_url` 则二维码内容是 `{public_url}/?pair=CODE`，否则是本机 URL）。
- 打开浏览器访问 `http://127.0.0.1:8642/`，输入配对码并给设备起名，完成配对。配对成功后手机端保存设备 Token（`localStorage`），之后自动进入会话列表。

### 1.3 手机访问

任选一种让手机能访问到 `agentbridge-server` 的方式：

| 方式 | 做法 | 适用场景 |
| --- | --- | --- |
| 局域网直连 | `--bind 0.0.0.0:8642 --public-url http://<电脑局域网 IP>:8642` | 同一 Wi-Fi，家庭/办公室内网 |
| VPN 组网 | Tailscale / WireGuard / ZeroTier 组网后用内网 IP 访问 | 外出也要用且不想暴露公网 |
| 反向代理 + TLS | 见 §3，`--public-url https://agent.example.com` | 有域名，希望 HTTPS 访问 |
| 内网穿透隧道 | cloudflared / frp / Tailscale Funnel 等把本地 8642 暴露为 HTTPS | 手机和电脑都不在同一网络、无法做端口映射 |

手机端配对：用手机浏览器打开配对链接（`{public_url}/?pair=CODE`）或打开站点后手动输入配对码。配对码只能使用一次；过期后在电脑上重新生成：

```bash
agentbridge-server pair-code --data-dir ~/.agentbridge --ttl 600 --public-url https://agent.example.com
```

> `pair-code` 只在服务已运行时有效（配对码保存在内存里）；若服务未运行，直接重启服务即可在终端看到新码。

### 1.4 自检

```bash
curl -s http://127.0.0.1:8642/api/v1/health
curl -s http://127.0.0.1:8642/api/v1/server/info
agentbridge-server doctor --data-dir ~/.agentbridge
```

`doctor` 会检查数据目录、数据库、工作区根目录以及本机各个 Agent CLI 的探测结果。

---

## 2. 用 systemd 常驻（Linux）

新建用户并准备目录（假设用 `agentbridge` 用户运行，实际也可用你自己的账号）：

```bash
sudo useradd --create-home --shell /usr/bin/bash agentbridge
sudo -iu agentbridge
mkdir -p ~/agentbridge/{bin,web,data}
cp /path/to/agentbridge-server /path/to/agentbridge-relay ~/agentbridge/bin/
cp -r /path/to/agentbridge/apps/web/dist/* ~/agentbridge/web/
```

仓库已提供 `deploy/agentbridge.service` 与 `deploy/agentbridge-relay.service`（见 `deploy/README.md`），按注释修改路径后安装：

```bash
sudo cp deploy/agentbridge.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now agentbridge
journalctl -u agentbridge -f          # 查看启动日志与首次配对码
```

服务单元要点：`Restart=on-failure`、`NoNewPrivileges=true`、`ProtectSystem=strict`、`ReadWritePaths=%h/agentbridge/data`（数据目录）与工作区目录（若开启文件浏览/编辑）。

> 如果电脑上的 Agent CLI（Codex / Claude Code / OpenCode）依赖交互式登录态，必须让运行服务的同一用户先在该用户环境下完成登录（`codex login` / `claude` 首次登录等）。用 `sudo -iu agentbridge codex login` 最稳妥。

---

## 3. 反向代理与 HTTPS

### 3.1 Caddy（最简，自动 Let's Encrypt）

`deploy/Caddyfile` 示例：

```caddyfile
agent.example.com {
    encode zstd gzip
    reverse_proxy 127.0.0.1:8642 {
        flush_interval -1   # SSE/WebSocket 友好
    }
}
```

Caddy 默认透传 WebSocket 满足 `/ws` 升级；启动参数加 `--public-url https://agent.example.com`。

### 3.2 nginx

`deploy/nginx-agentbridge.conf` 示例要点：

- `location /ws { proxy_pass http://127.0.0.1:8642; proxy_http_version 1.1; proxy_set_header Upgrade $http_upgrade; proxy_set_header Connection "upgrade"; proxy_read_timeout 1d; proxy_send_timeout 1d; }`
- 其余 `location / { proxy_pass http://127.0.0.1:8642; proxy_set_header Host $host; proxy_set_header X-Forwarded-Proto $scheme; }`
- 若反向代理在别的机器上，把 `proxy_pass` 改到电脑内网 IP，并把 `agentbridge-server --bind` 设为内网地址（例如 `10.0.0.5:8642`），并确保只在可信内网/防火墙白名单内可访问 8642。

> 本地开发或临时测试也可以用 `cloudflared tunnel`、`tailscale serve` 这类隧道；它们同样提供 HTTPS 与 WebSocket，无需改服务端。

---

## 4. 配置参考

优先级：CLI 参数 > 环境变量 > `<data_dir>/config.json` > 默认值。`config.json` 所有键都是可选的：

```json
{
  "bind": "127.0.0.1:8642",
  "public_url": "https://agent.example.com",
  "relay_url": "wss://relay.example.com/ws",
  "workspace_roots": ["~/projects", "~/work"],
  "web_dir": "/home/me/agentbridge/web",
  "pairing_ttl_secs": 600,
  "rate_limit": true,
  "codex_bin": "codex",
  "claude_bin": "claude",
  "opencode_bin": "opencode",
  "gemini_bin": "gemini",
  "qwen_bin": "qwen",
  "custom_agents": [
    { "name": "local-llm", "template": "ollama run qwen2.5-coder --prompt {prompt}" }
  ],
  "max_file_bytes": 524288
}
```

常用环境变量：`AGENTBRIDGE_DATA_DIR`、`AGENTBRIDGE_BIND`、`AGENTBRIDGE_PUBLIC_URL`、`AGENTBRIDGE_WORKSPACE_ROOTS`（Unix 用 `:` 分隔）、`AGENTBRIDGE_WEB_DIR`、`AGENTBRIDGE_PAIRING_TTL`、`AGENTBRIDGE_RATE_LIMIT=0`、`AGENTBRIDGE_CUSTOM_AGENTS`（JSON 数组）、各 `*_BIN`。完整字段说明见 `crates/core/src/config.rs` 头部注释。

安全相关默认值：

- `workspace_roots` 默认是用户主目录；会话 `cwd`、文件浏览、diff 均只能在这些根内（越界返回 `403 forbidden`）。
- 单次文件读取上限 `max_file_bytes` 默认 512 KiB。
- 限流为内存级令牌桶：普通 API 按设备计（突发 60、每秒补 20）；敏感端点按来源 IP / 设备计（突发 10、每 60 秒补 1）：未认证的 `POST /api/v1/pair`（key = 来源 IP）与已认证的 `POST /api/v1/devices/pairing-code`（key = 设备 id）。`--no-rate-limit` 仅建议压测/本地调试使用。

---

## 5. Relay 部署（可选）

Relay 是一个独立部署、无状态的 WebSocket 房间转发器：每个房间允许 1 个 `host` 与最多 16 个 `client`，二进制/文本帧原样转发（不解析、不落盘），只额外广播 `{"type":"relay","event":"…"}` 控制提示。它解决的是「电脑与手机都在 NAT 后、无法做端口映射」时的会合问题。

```bash
agentbridge-relay --bind 0.0.0.0:8787 --token "$(openssl rand -hex 24)"
# 或环境变量：AGENTBRIDGE_RELAY_BIND / AGENTBRIDGE_RELAY_TOKEN
```

- 健康检查：`curl -s http://127.0.0.1:8787/health` → `{"ok":true,"service":"agentbridge-relay","version":"0.1.0","uptime_secs":…,"rooms":…,"hosts":…,"clients":…}`。
- WebSocket：`ws(s)://host:8787/ws?room=<房间>&role=host|client[&token=<token>]`。房间名仅允许 `A-Za-z0-9_-` 且 ≤64 字符，不合法或 token 不匹配在 HTTP 升级前返回 400/401；房间已有 host 或 client 已满时，连接建立后立即收到 `{"type":"relay","event":"rejected","reason":"…"}` 并关闭。
- 建议放在 TLS 反向代理后面，对外使用 `wss://`。
- 服务端启动时传 `--relay-url wss://relay.example.com/ws`（或 `config.json` 的 `relay_url`），会通过 `GET /api/v1/server/info` 的 `relay_url` 字段对外通告。

> **当前版本边界**：`agentbridge-server` 与 Web 手机客户端还没有内置「自动以 host/client 身份加入 Relay 房间并桥接本地服务」的功能——`relay_url` 目前只是通告字段。需要中继时，请在电脑上运行一个同时连接 `ws://127.0.0.1:8642/ws?token=<设备Token>` 与 `wss://relay/.../ws?room=<房间>&role=host&token=<token>` 的 WS 桥接进程（双向逐帧转发即可）；手机端浏览器当前也没有 Relay 入口。自动桥接已列入 `ROADMAP.md` 第二阶段。

> 安全提示：Relay 不解析业务内容；若未启用应用层加密，能连上同一房间 `client` 角色的人就能看到业务帧（包括 Bearer Token 之外的会话内容）。请使用 32 位以上随机房间名、启用 `--token`，并保证 Relay 与桥接链路都在 TLS 之内。持有电脑端设备 Token 的人本来就拥有完整控制权，不要把 token 写进 URL 日志之外的地方。

## 6. Docker 部署

仓库在 `deploy/` 提供 `Dockerfile`、`docker-compose.yml`：

```bash
docker compose -f deploy/docker-compose.yml up -d --build
```

要点：

- 镜像基于 `debian:bookworm-slim`，只带 `agentbridge-server`、`agentbridge-relay` 与 Web 静态文件；Agent CLI（codex/claude/opencode）需自行在镜像中安装（见 Dockerfile 注释）或挂载宿主机的可执行文件。
- 数据目录卷：`-v agentbridge-data:/data`（容器内 `AGENTBRIDGE_DATA_DIR=/data`）。
- 工作区卷：`-v $HOME/projects:/workspace/projects:rw`，并设置 `AGENTBRIDGE_WORKSPACE_ROOTS=/workspace/projects`。
- 默认映射 `127.0.0.1:8642:8642`（仅宿主机本机可访问），由宿主机上的 Caddy/nginx 反代 TLS；同样提供 `127.0.0.1:8787:8787` 的 Relay。
- 容器内**无法**直接使用宿主机浏览器里的登录态；Codex 可通过 `CODEX_HOME` 挂载 `~/.codex` 目录复用登录态，其它 CLI 同理挂载其配置目录。

---

## 7. Windows 部署（PowerShell 一键）

```powershell
# 1) 构建（在仓库根目录）
cargo build --release -p agentbridge-server -p agentbridge-relay
# 2) 启动（前台）
.\target\release\agentbridge-server.exe serve --bind 127.0.0.1:8642 --web-dir .\apps\web\dist --workspace $env:USERPROFILE\projects
```

注册为开机自启服务（NSSM 或计划任务二选一）：

```powershell
# 方式 A：计划任务，登录时启动
$exe = (Resolve-Path .\target\release\agentbridge-server.exe).Path
$args = "serve --bind 127.0.0.1:8642 --web-dir `"$((Resolve-Path .\apps\web\dist).Path)`" --workspace `"$env:USERPROFILE\projects`""
Register-ScheduledTask -TaskName "AgentBridge" -Trigger (New-ScheduledTaskTrigger -AtLogOn) -Action (New-ScheduledTaskAction -Execute $exe -Argument $args) -RunLevel Limited
Start-ScheduledTask -TaskName "AgentBridge"
```

或使用 WinSW / NSSM 以 Windows 服务方式运行。Windows 上自定义 Agent 模板通过 `cmd /C` 执行。

---

## 8. 升级、备份与恢复

- **升级**：替换 `agentbridge-server` / `agentbridge-relay` 二进制与 `apps/web/dist` 静态文件后重启服务。启动时自动执行 SQLite 迁移（`crates/storage/src/schema.sql` / migrations），向后兼容。
- **备份**：停机（或使用 `sqlite3 agentbridge.db ".backup backup.db"` 热备）后备份整个数据目录 `~/.agentbridge`（`agentbridge.db` + `master.key` + `config.json`）。
- **告警**：`master.key` 丢失后，数据库中已加密的 Provider API Key 不可恢复（需重新录入）；不要把 `master.key` 或整个数据目录提交到代码仓库（`.gitignore` 已忽略 `*.db`、`master.key`、`.agentbridge/`）。
- **崩溃恢复**：服务进程意外退出后，重启时所有原本处于 `idle/running/waiting_approval` 的会话行会被标记为 `stopped`（不会产生假事件），在客户端点击「恢复」会用该会话的 `external_id` 调用 Agent 原生 resume 重新接上。

## 9. 安全核查清单

- [ ] `agentbridge-server` 只绑定 `127.0.0.1` 或受信内网地址，公网访问一律经 TLS 反代。
- [ ] `data_dir` 权限为 `0700`，`master.key` 为 `0600` 且不进版本库。
- [ ] 已配对设备列表定期清理，不再使用的手机在「设备」页撤销。
- [ ] `workspace_roots` 只包含真正需要让 Agent 操作的目录，不要包含 `~/.ssh`、密钥目录等（默认 `$HOME` 仅为方便，请按需收窄）。
- [ ] Relay 使用随机房间名 + `--token`。
- [ ] 不要把 `--no-rate-limit` 用在公网暴露的实例上。