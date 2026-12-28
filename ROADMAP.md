# 路线图

按规格书「八、开发阶段」的五个阶段推进。每个阶段以**可运行的代码 + 可复现的验收结果**为准，不用占位或模拟数据冒充完成。

图例：`[x]` 已完成并有测试/验收；`[~]` 部分完成；`[ ]` 未开始。

---

## 第一阶段：核心可运行版本 — ✅ 已完成

目标：用户可以在电脑运行服务，通过手机浏览器连接，启动和控制 Codex、Claude Code 会话。

- [x] Rust Workspace（根 `Cargo.toml`，17 个成员 crate + `apps/web` WASM crate）
- [x] 核心服务 `agentbridge-server`（`serve` / `pair-code` / `doctor` / `version`）
- [x] `AgentAdapter` / `AgentSession` 接口 + `AdapterRegistry` + JSON-RPC stdio 客户端
- [x] Codex 接入（`codex app-server --listen stdio://`：thread/start、turn/start、审批、打断、token 用量）
- [x] Claude Code 接入（`claude -p --output-format stream-json --input-format stream-json`：流式文本、工具、`can_use_tool` 审批、中断）
- [x] 额外：ACP 通用适配器（`acp:opencode` / `acp:gemini` / `acp:qwen`）与 `custom:<name>` 自定义 CLI 适配器
- [x] 本地会话管理（SQLite：设备、配对码、会话、事件日志、项目、供应商、用量、审计；会话状态机 + 崩溃恢复 resume）
- [x] WebSocket 通信（`/ws`：hello / request / response / event / session_updated / ping；订阅快照 + `since_seq` 回放 + 多设备有序广播）
- [x] 基础 Web 手机界面（Rust + Leptos 0.8 CSR / WebAssembly，配对、会话列表、新建会话、会话详情、设备、模型、用量）
- [x] 设备配对（一次性配对码 + 终端 ASCII QR + Bearer Token 哈希存储 + 设备撤销）
- [x] 工作区沙箱、文件浏览、文本预览、`git status/diff`
- [x] 模型供应商管理（加密存储 API Key、连通性测试、拉取模型列表）
- [x] 限流、审计日志、统一错误格式
- [x] 独立 Relay 服务（房间式 WS 透传，1 host + ≤16 clients，可选 token）
- [x] 全套文档、CI、Release 工作流、部署示例与示例脚本

验收记录见 [`docs/ACCEPTANCE.md`](docs/ACCEPTANCE.md)。

---

## 第二阶段：移动端完整功能

规格要求：设备绑定、手机端会话管理、实时输出、文件审批、Git Diff、会话恢复、断线重连。

> 说明：第一阶段实现时已一并落地了以下能力——设备绑定（配对 + 撤销 + 多设备）、手机端会话管理（列表/新建/停止/删除）、实时输出（WS 事件流）、文件/工具审批（Codex/Claude/ACP 三个适配器统一审批模型 + 手机端批准/拒绝）、Git Diff 页面、会话恢复（`external_id` resume + 崩溃后标记 stopped 并可恢复）、WebSocket 断线自动重连。

第二阶段剩余要做的：

- [x] 设备绑定、多设备同时在线、设备撤销
- [x] 会话列表/新建/停止/删除，历史事件回放（`since_seq`）
- [x] 实时输出（文本 delta、思考 delta、工具调用/结果、命令输出、计划、用量、错误）
- [x] 审批：允许 / 拒绝 / 取消，审批记录写入审计
- [x] Git Diff：分支、状态、统一 diff 展示
- [x] 会话恢复：resume 已有 Agent 会话；崩溃重启后恢复
- [~] 断线重连：WebSocket 指数退避自动重连并按 `since_seq` 补齐；待做：手机锁屏/切后台后的生命周期处理、连接状态提示打磨
- [ ] 消息编辑重发 / 回合重试 / 会话分叉
- [ ] Web Push / 通知（审批待处理、回合完成提醒）
- [x] Web 客户端 PWA 离线壳（`manifest.webmanifest` + Service Worker 缓存静态壳、添加到主屏幕；`/api/*` 与 `/ws` 不缓存）
- [ ] 多文件差异视图与语法高亮
- [ ] 原生 iOS / Android 壳（Tauri 2，复用同一套 REST/WS 协议）——也可视为第四阶段的一部分

---

## 第三阶段：多 Agent 和模型网关

规格要求：更多 Agent、多供应商 API、模型管理、多主机、多项目、统一事件协议。

- [x] 统一事件模型 `SessionEvent`（文本/思考/工具/命令输出/文件变更/计划/用量/审批/错误/通知/回合与状态）
- [x] 多 Agent：Codex、Claude Code、ACP（OpenCode/Gemini/Qwen）、自定义 CLI
- [x] 多供应商配置：OpenAI 兼容、Anthropic、OpenRouter、DeepSeek、自定义（加密存储、测试、模型列表）
- [x] 多项目：`projects` 表 + 项目 CRUD（按会话 `cwd` 聚合）
- [~] 模型网关代理转发：当前仅供应商管理与模型探测，**尚未**由网关代发 `/v1/chat/completions` 等代理请求
- [ ] 模型选择贯通到会话（`model` 字段已传透适配器，但 Web UI 的模型选择依赖供应商配置，待打通「供应商模型 → 会话 model」）
- [ ] 多主机：单一 server 实例管理多台电脑（当前一台电脑一个 server；多主机需中心-节点注册与路由）
- [ ] Relay 自动桥接：服务端以 host 身份自动加入 Relay 房间、Web 客户端以 client 身份连接（当前 Relay 仅独立运行，`relay_url` 为通告字段）
- [ ] 适配器能力矩阵与更完整的模型/工具审批策略（按工具类型自动允许/拒绝规则）

---

## 第四阶段：全平台

规格要求：iOS、Android、Windows、macOS、Linux、Web、自托管 Relay。

- [x] Web（Leptos WASM，移动端优先响应式）
- [x] Linux（服务端 + systemd 单元 + CI 构建）
- [x] Windows / macOS（服务端源码编译支持 + CI 多平台构建；`custom` 适配器在 Windows 用 `cmd /C`）
- [x] 自托管 Relay（`agentbridge-relay`，Docker 与 systemd 部署示例）
- [ ] iOS 原生 App（Tauri 2）
- [ ] Android 原生 App（Tauri 2）
- [ ] Windows / macOS / Linux 桌面客户端（Tauri 2 托盘应用，内置服务端管理）
- [ ] 安装包与自动更新（签名、公证、更新通道）

---

## 第五阶段：生态与插件

规格要求：Agent 插件、MCP 工具、第三方 Adapter SDK、开放 API、开发者文档、插件贡献机制。

- [x] 开放 API 文档（[`docs/API.md`](docs/API.md)）
- [x] 开发者文档（[`docs/DEVELOPMENT.md`](docs/DEVELOPMENT.md)、[`docs/ADAPTERS.md`](docs/ADAPTERS.md)）
- [ ] 第三方 Adapter SDK（独立 crate 发布 + 动态加载/进程外适配器）
- [~] MCP 工具：底层 Agent 自带的 MCP 工具已经会映射为 `ToolKind::Mcp` 的 `ToolCall`；尚未提供 AgentBridge 自己的 MCP 工具/服务注册
- [ ] Agent 插件市场/注册表（`agentbridge.toml` 清单、安装/升级/权限声明）
- [ ] 插件贡献机制与签名校验
- [ ] Webhook / 事件订阅外发

---

## 暂不做（明确边界）

- 多租户 SaaS 托管服务：AgentBridge 定位为自托管工具。
- 云端保存用户代码或对话：所有数据留在用户自己的电脑与 `data_dir`。
- 绕过 Agent CLI 官方登录/账号体系的「逆向」接入：适配器只走各 CLI 公开的协议入口（app-server、stream-json、ACP、shell 模板）。