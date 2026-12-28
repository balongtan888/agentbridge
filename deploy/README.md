# 部署示例

这里是可以直接改用的一组生产部署模板。完整说明见 [`docs/DEPLOYMENT.md`](../docs/DEPLOYMENT.md)。

| 文件 | 用途 |
| --- | --- |
| `agentbridge.service` | systemd 单元：`agentbridge-server serve`（非 root 用户运行，带基础加固） |
| `agentbridge-relay.service` | systemd 单元：`agentbridge-relay`（独立 Relay） |
| `Dockerfile` | 构建 `agentbridge-server` + `agentbridge-relay` 的镜像（不含 Agent CLI） |
| `docker-compose.yml` | server + relay 两个容器，数据卷 `agentbridge-data`，端口只映射到宿主机 `127.0.0.1` |
| `Caddyfile` | Caddy 反向代理（自动 HTTPS，WebSocket 友好） |
| `nginx-agentbridge.conf` | nginx 反向代理（HTTPS + `/ws` 升级） |

## systemd

```bash
# 1. 准备用户与目录（用户名/路径按实际修改，单元文件内为 /home/agentbridge）
sudo useradd --create-home --shell /usr/bin/bash agentbridge
sudo -iu agentbridge
mkdir -p ~/agentbridge/{bin,web,data} ~/projects
# 把编译好的二进制与 apps/web/dist 拷到 ~/agentbridge/bin 与 ~/agentbridge/web

# 2. 以该用户登录一次 Agent CLI（让登录态落到这个用户）
codex login        # 或 claude / opencode 各自的登录方式

# 3. 安装并启用单元
sudo cp deploy/agentbridge.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now agentbridge
journalctl -u agentbridge -f     # 首次启动会在日志中打印配对码与二维码
```

> 注意：
> - 单元里写死了 `/home/agentbridge/...`；如果你的运行用户/路径不同，请在 `ExecStart`、`ReadWritePaths`、`Environment=PATH` 中同步替换。
> - 默认只监听 `127.0.0.1:8642`，请配合反向代理（`Caddyfile` / `nginx-agentbridge.conf`）或 `tailscale serve` 暴露 HTTPS。
> - `ProtectSystem=strict` + `ProtectHome=read-only` 下只放开了数据目录与 `~/projects`；若你的工作区在别处，记得加进 `ReadWritePaths`。

## Docker / Compose

```bash
# 必须在仓库根目录先构建 Web 静态产物（镜像会 COPY apps/web/dist）
./scripts/build-web.sh

# 启动（默认把宿主机 ../workspace 挂为容器工作区，可用 AGENTBRIDGE_WORKSPACE 覆盖）
AGENTBRIDGE_RELAY_TOKEN="$(openssl rand -hex 24)" \
  docker compose -f deploy/docker-compose.yml up -d --build

docker compose -f deploy/docker-compose.yml logs -f agentbridge   # 查看首次配对码
```

模型回合需要 Agent CLI，镜像默认**不安装**它们：

- 复用宿主机 Codex 登录态：`-v ~/.codex:/home/agentbridge/.codex` 并设置 `CODEX_HOME=/home/agentbridge/.codex`；
- 或在 `Dockerfile` 的 `runtime` 阶段自行安装 `codex` / `claude` / `opencode` 等 CLI。

## 反向代理

- **Caddy**：`sudo cp deploy/Caddyfile /etc/caddy/AgentBridge && sudo systemctl reload caddy`，把域名换成你的，并给服务加 `--public-url https://agent.example.com`。
- **nginx**：`sudo cp deploy/nginx-agentbridge.conf /etc/nginx/sites-available/agentbridge && sudo ln -s /etc/nginx/sites-available/agentbridge /etc/nginx/sites-enabled/ && sudo nginx -t && sudo systemctl reload nginx`。

两条代理配置都关闭了响应缓冲并放长 `/ws` 的 `proxy_read_timeout`，否则手机端实时输出会延迟或断线。
