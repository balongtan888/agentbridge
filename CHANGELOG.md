# 更新日志

本文件格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循 [语义化版本](https://semver.org/lang/zh-CN/)。

## [0.18.0] - 2027-01-02

### Added
- 会话列表支持检索、状态筛选与数量限制：`Store::list_sessions_filtered` 与 `SessionManager::list_sessions_filtered` 使用 SQLite `instr/lower` 对 title、agent、agent_name、cwd 做大小写不敏感的字面子串匹配（`%`、`_` 不作通配符），并支持 status 过滤与 1..=1000 的 limit 夹紧；REST `GET /api/v1/sessions?q=&status=&limit=` 接入该能力；新增存储回归测试。

## [0.17.0] - 2027-01-01

### Fixed
- 用量写入 `add_usage` 将超过 `i64::MAX` 的输入/输出 token 数钳制到 `i64::MAX`，拒绝负值与 NaN/Infinity 费用记 0；`usage_summary` 对旧数据同样清洗非有限费用并用饱和加法汇总，修复溢出成负数后被清零、负费用污染统计及总计溢出风险；新增回归测试。
- `StatusWriter::persist_event` 仅在事件成功写入 SQLite 后才推进 `last_seq` 并广播，写入失败返回 `None` 不发送未持久化事件；`TurnCompleted` 改为持久化成功后再切换 idle 状态，避免游标跳号与客户端收到 DB 中不存在的缺口事件；新增序列耗尽回归测试。

## [0.16.0] - 2026-12-30

### Fixed
- 模型网关 `fetch_models` 限制 provider 响应体最大 4 MiB（先检查 Content-Length，流式读取超过即中止），避免异常或恶意 provider 返回超大响应耗尽宿主内存；新增超大响应回归测试。
- `base_url` 校验拒绝包含查询串或片段（`?`/`#`）的地址，避免后续拼接 `/models` 生成错误 URL；扩展地址校验回归测试。

## [0.15.0] - 2026-12-30

### Fixed
- SQLite 写入侧校验序列号范围：`insert_session`/`save_session` 的 `last_seq` 与 `append_event` 的 `seq` 超过 `i64::MAX` 时在写库前返回 `Invalid`，修复强转为负数后事件排序错乱、last_seq 不前进及后续游标异常；补充超范围拒绝与最大合法值回归测试。
- JSON-RPC 子进程读取改为有界流式读行（上限 1 MiB），超长行边读边丢弃而不缓存，避免异常或恶意适配器用单行超大输出耗尽内存；新增超长行丢弃且后续行保持可解析回归测试。

## [0.14.0] - 2026-12-29

### Fixed
- 自定义适配器命令模板改为单遍占位符替换，替换后的 `prompt`/`cwd` 不再二次展开 `{cwd}`/`{resume_id}`，避免 shell 参数破坏与模板注入；新增回归测试。
- Git 概览采集增加输出上限与 15 秒超时，超限立即终止子进程并截断，diff 限制 256 KiB，修复恶意或超大仓库输出无界占用内存或卡死；新增超限输出终止回归测试。

## [0.13.0] - 2026-12-29

### Fixed
- `ModelGateway::resolve_for_kind` 优先选择与请求类型完全匹配的启用 provider，仅在没有精确匹配时回退到 OpenAI-Compatible，修复通用兼容 provider 早于专用 provider 创建时遮蔽后者的问题；新增路由优先级回归测试。
- `base_url` 校验改用 URL 解析并要求 scheme 后包含主机，拒绝 `http://`、`https:///v1` 等无法请求的畸形地址；扩展地址解析回归测试。

## [0.12.0] - 2026-12-29

### Fixed
- `ModelGateway::update` 在切换 provider 类型且未显式传入 `base_url` 时按新类型解析默认地址，不再沿用旧类型地址；新类型无默认地址时拒绝更新并保留原配置；扩展现有 CRUD 回归测试。
- 配对码兑换与设备插入合并到单个 SQLite 事务，设备写入失败时回滚配对码消费；新增配对码失败回滚回归测试。

## [0.11.0] - 2026-12-29

### Fixed
- 截断文件预览不再无条件做 UTF-8 有损解码：先拒绝含 NUL 或非法 UTF-8 字节的二进制内容，截断落在多字节字符中间时只丢弃不完整尾部，不再把大二进制文件当作文本预览返回；新增截断二进制与多字节 UTF-8 回归测试。
- 事件查询 `list_events` 将超过 `i64::MAX` 的 `since_seq` 饱和到 `i64::MAX`，修复 `u64` 强转有符号整数溢出成负数后返回全部历史事件的问题；新增游标上限回归测试。

## [0.10.0] - 2026-12-29

### Fixed
- 配对限流不再无条件信任客户端可伪造的 `X-Forwarded-For` / `X-Real-IP`：新增 `trust_proxy` 配置（默认 `false`，`AGENTBRIDGE_TRUST_PROXY=1/true` 开启），仅在可信反向代理后按转发头分桶，避免轮换请求头绕过配对尝试限流；新增单元测试。
- Git 工作区状态改用 `git status --porcelain=v1 -z` 与 NUL 分隔解析，正确处理含空格、引号、箭头、非 ASCII 字符及重命名的路径，不再显示旧式 C 转义路径或误拆文件名；新增特殊路径回归测试。
- 回合结束时先持久化 `TurnCompleted` 与 `StatusChanged(idle)`、保存 idle 会话行，再按顺序广播两个事件；客户端收到 `TurnCompleted` 后立即查询会话即得到 idle，不再偶发读到 running。

## [0.9.0] - 2026-12-29

### Fixed
- `bearer_token` 改用安全字节切片解析 `Authorization` 头；包含非 ASCII 字符或非字符边界的畸形头返回 `None`，不再因 `token[..7]` 切片触发服务 panic；新增畸形请求头单元测试。
- 会话状态切换改为先持久化 `StatusChanged` 事件再保存带新状态的 session 行，消除“已看到 idle 但初始订阅快照为空”的竞态，修复多设备订阅测试偶发失败。

## [0.8.0] - 2026-12-29

### Changed
- `WorkspaceGuard::read_file` 改为按 `max_bytes + 1` 有界读取（`AsyncReadExt::take`），不再为返回小段预览把整个大文件载入内存；补充截断与 0 字节边界断言。

## [0.7.0] - 2026-12-29

### Fixed
- 安装主密钥文件改为 `create_new` 原子创建，Unix 下在写入任何字节前即应用 `0600` 权限，并处理并发创建竞争，消除密钥短暂以默认权限落盘及并发覆盖的风险；补充权限回归测试。
- `WorkspaceGuard::list_dir` 对解析到允许根目录之外的符号链接文件同样隐藏，不再通过目录列表泄露外部文件的存在与大小；补充符号链接回归测试。

## [0.6.0] - 2026-12-29

### Fixed
- `append_event` 将会话存在性校验并入 `INSERT ... SELECT ... WHERE EXISTS`（事务首条语句保持写锁，避免 WAL 读快照升级竞争），未知会话返回 `NotFound` 并回滚，防止向 `events` 表写入孤儿事件；补充回归测试。

## [0.5.0] - 2026-12-29

### Fixed
- `save_session` 使用 `last_seq = MAX(last_seq, ?)` 保持事件游标单调，修复陈旧 `SessionRow` 保存时把 `last_seq` 回退的问题；补充回归断言。

## [0.4.0] - 2026-12-29

### Changed
- SQLite 连接设置 `synchronous=NORMAL`（WAL 模式下减少 fsync 开销）；内存库补齐 foreign_keys/busy_timeout/synchronous 设置，与文件库行为一致。

### Fixed
- `delete_project` 在事务内先把引用该项目的会话 `project_id` 置空再删除项目，避免悬空引用。

## [0.3.0] - 2026-12-28

### Changed
- SQLite 存储补齐 events/sessions/audit_log/pairing_codes 索引，并设置 5 秒 busy_timeout，改善会话列表、审计与配对查询。
- `delete_session` 改为事务内同时删除事件与会话，避免半删除状态。
- SQLite 连接改用 `SqliteConnectOptions::filename(path)`，修复含空格或特殊字符路径的 URL 解析问题。

## [0.2.0] - 2026-12-28

### 新增

- Web 客户端 PWA 离线壳：`apps/web/manifest.webmanifest`、`icon.svg`、`sw.js`（预缓存静态壳，导航请求网络优先并回退缓存，`/api/*` 与 `/ws` 永不缓存，带版本化缓存清理），`index.html` 注册 Service Worker，`scripts/build-web.sh` 复制 PWA 资源到 `dist/`。
- 统一工程化：新增 Issue 模板、PR 模板与 Dependabot 配置（含 `/apps/web`），README 增加 CI / 许可 / Rust 徽章，版本升级到 0.2.0。

### 变更

- 许可协议由 MIT 改为 **MIT + NO CLAUDE License（MITNC-1.0）**（`LicenseRef-MITNC-1.0`）：源码可用协议，非 OSI 标准开源、非 Non-Commercial，明确排除 Anthropic / Claude 及相关主体。`Cargo.toml` 改为 `license-file = "LICENSE"`。
- `Cargo.toml` 仓库地址修正为 `https://github.com/balongtan888/agentbridge`。

## [0.1.0] - 2026-12-27

首个公开版本：规格书「第一阶段：核心可运行版本」+ 第二阶段大部分能力。

### 新增

- **Rust Workspace**：17 个成员 crate（`protocol`、`security`、`storage`、`device`、`agent-adapter`、`session`、`model-gateway`、`transport`、`core`、`api`、4 个适配器 crate、`apps/server`、`relay`、`tests`）+ 独立的 `apps/web`（Leptos WASM）crate。
- **agentbridge-server**：`serve` / `pair-code` / `doctor` / `version` 子命令；配置 `config.json` + 环境变量 + CLI 参数；SQLite 自动迁移；启动时恢复（stale 会话标记为 stopped）。
- **REST API**：健康检查、server info、配对；设备列表/撤销/生成配对码；Agent 探测；项目 CRUD；会话 CRUD/停止/打断/发消息/审批/事件增量/diff/文件浏览与读取；模型供应商 CRUD/连通测试/模型列表；用量汇总；审计日志。统一错误格式 `{"error":{"code","message"}}`。
- **WebSocket 协议**：`hello / response / event / session_updated / pong / error`；`ping`、`session.subscribe`（快照 + `since_seq` 回放）、`session.unsubscribe`、`session.send`、`session.interrupt`、`session.stop`、`approval.respond`；事件 `seq` 会话内单调递增；多设备同时订阅同一会话收到相同有序流。
- **Agent 适配器**：
  - `codex`：`codex app-server --listen stdio://`（thread/start、thread/resume、turn/start、turn/interrupt、命令/文件变更审批、token 用量、计划、文件变更）。
  - `claude-code`：`claude -p --verbose --output-format stream-json --input-format stream-json`（`--resume`、流式文本/思考、工具调用/结果、`can_use_tool` → `control_response` 审批、interrupt 控制请求）。
  - `acp:*`：ACP 通用客户端（`acp:opencode`、`acp:gemini`、`acp:qwen`）；`initialize` / `session/new` / `session/load` / `session/prompt` / `session/cancel` / `session/request_permission` / `session/update` 全映射。
  - `custom:<name>`：shell 命令模板 + stdout JSON 迷你协议，可包装任意 CLI Agent；支持 `{prompt}` / `{cwd}` / `{resume_id}` 占位符与环境变量。
  - `StdioRpc`：JSON-RPC 2.0 stdio 客户端（请求超时、服务端请求回调、子进程退出 `closed` 快速失败、stderr 尾部日志）。
- **会话引擎**：状态机 `starting → idle → running ⇄ waiting_approval → stopped/error`；事件日志落库；审批决定写回 Agent；崩溃后按 `external_id` 恢复（resume）；子进程退出广播 `Notice` + `Stopped`。
- **安全**：一次性配对码（`XXXX-XXXX`、10 分钟、单次消费、哈希存储）+ 终端 ASCII 二维码；设备 Token 只存 SHA-256；AES-256-GCM 加密供应商 API Key（`master.key` 0600）；工作区沙箱（canonicalize 校验，防符号链接/`..` 穿越）；令牌桶限流（429 + `Retry-After`）；审计日志。
- **Web 手机客户端**（Rust + Leptos 0.8 CSR / WASM）：配对、会话列表、新建会话、会话详情（实时时间线、审批按钮、停止/打断、Diff 面板）、设备管理（生成配对码/撤销）、模型供应商、用量；WS 断线自动指数退避重连（1s → 15s 上限，±25% 抖动）并按 `seq` 去重补齐。
- **Relay**：独立的无状态 WebSocket 房间转发服务（`/ws?room=&role=host|client[&token=]`，1 host + ≤16 clients，1 MiB 帧上限，`/health` 统计），可控 token 鉴权。
- **测试**：各 crate 单元测试 + 6 个集成测试文件（WS 协议、Codex/Claude/ACP/Custom 端到端、REST、崩溃恢复 resume、真实 CLI 握手冒烟）+ Python 假 Agent fixtures。
- **文档与工程化**：README、ARCHITECTURE、API、ADAPTERS、DEVELOPMENT、DEPLOYMENT、SECURITY、ROADMAP、CHANGELOG、CONTRIBUTING、CODE_OF_CONDUCT、THIRD_PARTY_DEPENDENCIES、ACCEPTANCE；GitHub Actions CI 与多平台 Release 工作流；systemd / Docker / Caddy / nginx 部署示例；curl / Python 示例脚本。

### 已知限制

- 服务端不内置 TLS，远程访问需反向代理；CORS 为 `Any`。
- Relay 为独立服务，服务端与 Web 客户端尚未内置自动加入 Relay 房间的桥接；无应用层端到端加密。
- 模型网关目前只做供应商管理与模型探测，尚未代理转发模型请求。
- `acp:gemini` / `acp:qwen` 未在真实安装的 CLI 上验证。
- 真实模型回合依赖各 Agent CLI 自身登录态；`real_cli` 测试默认只验证协议握手。

[0.1.0]: https://github.com/agentbridge/agentbridge/releases/tag/v0.1.0