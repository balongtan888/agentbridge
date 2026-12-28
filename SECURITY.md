# 安全说明

AgentBridge 能控制你电脑上的 AI Agent（执行命令、改文件），本质上是一个**高权限远程控制面**。请把它当作 SSH 来对待：只在可信网络/TLS 后暴露，妥善保管设备 Token 与数据目录。

## 1. 安全模型

### 资产与信任边界

| 资产 | 位置 | 保护方式 |
| --- | --- | --- |
| 设备 Token（Bearer） | 手机浏览器 `localStorage`；服务器仅存 `SHA-256` 哈希 | 32 字节随机（URL-safe Base64）；可随时在「设备」页撤销 |
| 配对码（`XXXX-XXXX`） | 仅内存/终端展示；数据库存哈希 | 单次使用、默认 10 分钟过期；只存 `SHA-256(normalize(code))` |
| 模型供应商 API Key | SQLite `providers.api_key_enc` | AES-256-GCM（`ring`），主密钥在 `data_dir/master.key`（Unix 0600），与数据库分离；API 只回显 `前4…后4` |
| Agent 子进程与工作区文件 | 宿主机 | `workspace_roots` 沙箱：`cwd`、文件浏览、内容读取、Diff 全部限制在配置的根目录内 |
| 审计日志 | SQLite `audit_log` | 记录配对、撤销、配对码生成、项目/会话/供应商增删、消息发送、审批决定等 |

### 信任假设

- 运行服务的操作系统用户是可信的；`data_dir`（含 `master.key`、`agentbridge.db`）只有该用户可读。
- 传输层（TLS 反向代理 / VPN / 局域网）之外，**服务端本身不提供 TLS**——默认只监听 `127.0.0.1`，需要远程访问时由反向代理（Caddy/nginx/Tailscale 等）终结 TLS。
- 已配对的设备被视为完全可信（可以创建任意工作区内的会话、批准工具调用、读取工作区文件）。
- Agent CLI 本身的行为（它发起的命令、它读写的文件）由该 CLI 自己的沙箱/审批策略约束；AgentBridge 负责把审批请求呈现给用户并把决定准确写回。

## 2. 已实现的安全控制

**认证与配对**

- 配对码 8 位、去除易混淆字符（无 `0/O/1/I`）的人性化字母表，`SystemRandom` 生成；归一化（去分隔符、大写）后做 `SHA-256` 比对；数据库层面以 `UPDATE … WHERE used_at IS NULL AND expires_at > now` 原子消费，天然防重放/并发兑换两次。
- 设备 Token 32 字节随机、只回传给客户端一次；所有私有 REST 与 `/ws` 都要求 `Authorization: Bearer <token>` 或 `?token=`；服务端对 Token 做 `SHA-256` 后按哈希查表并校验未撤销（不存明文）；撤销（`revoked_at`）立即生效，后续请求返回 401。
- 配对码生成（`POST /api/v1/devices/pairing-code`）与配对兑换（`POST /api/v1/pair`）走独立敏感限流桶（突发 10、每 60 秒补 1）；普通 API 按设备令牌桶（突发 60、每秒补 20）；超限返回 `429 rate_limited` 并带 `Retry-After`。可用 `--no-rate-limit` 关闭（不建议）。

**路径与文件访问**

- 启动时对 `workspace_roots` 做 `canonicalize`；对每个传入路径逐级 `canonicalize` 后校验 `starts_with(root)`，符号链接和 `..` 穿越会被解析后再判断，越界返回 `403 forbidden`。
- 文件读取有 `max_file_bytes` 上限（默认 512 KiB，可截断标记），拒绝二进制/非法 UTF-8。
- 命令执行由 Agent CLI 自己完成（不经过 AgentBridge 的 shell），AgentBridge 不会拼接 shell 命令去执行用户输入；`custom` 适配器的命令模板由管理员在配置里写死，占位符替换前做 shell 转义，且 `send()` 的用户文本只作为参数/环境变量传入（不经 shell 解释）。

**数据落盘**

- 设备令牌、配对码只存哈希；供应商 API Key 使用 AES-256-GCM 加密（每次加密随机 12 字节 nonce，密文连同 tag 一起 Base64 存储）。
- `master.key` 首次启动随机生成（32 字节，Unix 权限 0600）；数据库与密钥分离，仅拿到 `.db` 无法解出 API Key。
- SQL 全部使用 sqlx 绑定参数，无字符串拼接 SQL。
- 日志不打印 Token / API Key / 配对码明文（除了首次启动时在终端展示的一次性配对码与 QR）。

**审计**

- `audit_log` 记录：`device.paired`、`device.revoked`、`pairing.created`、`project.created/deleted`、`session.created/deleted`、`approval.responded`、`provider.created/updated/deleted/tested`；`GET /api/v1/audit` 只读返回最近 N 条（默认 100，范围 1–1000）。

**Web 客户端**

- 纯静态 WASM 应用，无服务端模板渲染，不存在 XSS 注入点（Leptos 文本节点转义）；Token 存 `localStorage`，不依赖 Cookie，因此不存在 CSRF 面。
- 审批决定（allow/deny/cancel）在手机端是显式按钮操作，不会自动批准。

## 3. 已知边界与未做事项

- **无内置 TLS**：必须前置 TLS 反向代理或只在可信网络中监听 `127.0.0.1`。明文 HTTP 下 Token 与配对码可被链路窃听。
- **CORS 为 `Any`**：因为认证走 `Authorization: Bearer` 而非 Cookie，跨源页面无法冒用浏览器里的 Token；但如果你在浏览器里安装了恶意扩展，它可以读取 `localStorage`。生产部署可考虑在反代层收紧 `Access-Control-Allow-Origin`。
- **Relay 未做应用层端到端加密**：`agentbridge-relay` 只做房间转发、不落盘，但能连上同一房间 `client` 角色的人能看到转发帧；请给 Relay 配 `--token` + 随机房间名 + TLS。且当前版本服务端/Web 客户端尚未内置自动经 Relay 建连（`relay_url` 仅为通告字段）。
- **限流为单进程内存态**：重启清零；多实例部署不共享额度。
- **本地攻击面**：任何能读取 `~/.agentbridge/master.key` 或数据库的系统用户都能解开 API Key；任何能访问 `http://127.0.0.1:8642` 的本机进程可调用公开端点（但私有 API 仍需设备 Token）。
- **Agent CLI 自身权限**：Codex/Claude Code 执行的命令、读写的文件不受 AgentBridge 沙箱限制（AgentBridge 只限制会话 `cwd` 必须位于 `workspace_roots` 内）。请为 Agent CLI 配置其自带的沙箱/审批策略，并避免把敏感目录加入 `workspace_roots`（默认 `$HOME` 仅为方便，建议按需收窄）。
- **依赖安全**：定期 `cargo audit`（CI 中可选执行）；第三方依赖清单见 `THIRD_PARTY_DEPENDENCIES.md`。
- **未做**：账号体系/多租户、RBAC、2FA、WebAuthn、端到端加密通道、会话级只读 Token。

## 4. 漏洞报告

请不要在公开 Issue 中提交可利用细节。请通过 GitHub Security Advisory（仓库「Security」→「Report a vulnerability」）或维护者邮箱私下报告，并附上：影响版本、复现步骤、影响范围（如"可绕过 workspace 沙箱读取任意文件"）。我们会在 72 小时内确认，修复后公开致谢（如你愿意）。

## 5. 部署安全核查清单

- [ ] 服务只监听 `127.0.0.1` 或受信内网，公网访问一律经 TLS 反代（见 `docs/DEPLOYMENT.md`）。
- [ ] `data_dir` 权限 0700，`master.key` 0600；已加入 `.gitignore` 且不进备份以外的任何地方。
- [ ] `workspace_roots` 收窄到实际需要 Agent 操作的目录。
- [ ] 不再使用的设备在「设备」页撤销；定期轮换/清理。
- [ ] 不在公网实例上使用 `--no-rate-limit`。
- [ ] Relay（如用）启用 `--token`、随机房间名、TLS。
- [ ] 定期备份 `data_dir` 并验证可恢复。