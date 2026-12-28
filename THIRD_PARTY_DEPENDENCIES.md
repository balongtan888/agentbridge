# 第三方依赖与许可证清单

AgentBridge 自身以 **MIT** 许可发布（见 `LICENSE`）。项目**没有复制任何第三方源代码**；下列内容分为「参考的开源项目（仅借鉴公开架构/协议，未复用代码）」与「直接依赖的 crate（通过 Cargo 引入，未修改其源码）」。

> 许可证信息取自各 crate `Cargo.toml` 的 `license` 字段（`cargo metadata --locked`，与 `Cargo.lock` 对应）。完整传递依赖树及其许可证以 `Cargo.lock` 为准，可用 `cargo deny check licenses` / `cargo audit` 复核。

## 1. 参考的开源项目（未复制代码）

| 项目 | 用途 | 许可证 | 是否复用代码 |
| --- | --- | --- | --- |
| Happy (happy.engineering / slopus/happy) | 移动端远程控制 AI Agent 的产品形态参考（设备配对、端到端会话转发） | MIT | 否 |
| Yep Anywhere | 自托管 Web 控制台 + 多会话管理的交互参考 | MIT | 否 |
| Termopus | 终端/Agent 远程接入的架构参考 | AGPL-3.0 | 否（未复制任何代码） |
| Sozoro | 功能调研参考 | 未确认（未复制代码） | 否 |
| CC Pocket | 移动端 Claude Code 客户端交互参考 | 未确认（未复制代码） | 否 |

协议方面只依据公开文档实现：OpenAI Codex CLI `app-server` 的 JSON-RPC（stdio）约定、Anthropic Claude Code 的 `stream-json` 与 `control_request` 约定、Agent Client Protocol (ACP) 的 `initialize` / `session/new` / `session/prompt` / `session/update` / `session/request_permission` 约定。协议文本的版权归各自项目所有，本项目仅按接口进行独立实现。

## 2. 直接依赖（服务端 / CLI / 测试，Cargo workspace）

| crate | 版本（Cargo.lock） | 许可证 | 用途 |
| --- | --- | --- | --- |
| anyhow | 1.0.105 | MIT OR Apache-2.0 | 二进制错误处理 |
| async-trait | 0.1.95 | MIT OR Apache-2.0 | 适配器 trait |
| axum | 0.8.9 | MIT | HTTP/WS 服务 |
| base64 | 0.22.1 | MIT OR Apache-2.0 | 编码（密文、Token） |
| chrono | 0.4.46 | MIT OR Apache-2.0 | 时间戳 |
| clap | 4.6.10 | MIT OR Apache-2.0 | CLI 参数 |
| futures-util | 0.3.34 | MIT OR Apache-2.0 | 异步流工具 |
| http | 1.6.0 | MIT OR Apache-2.0 | HTTP 类型 |
| qrcode | 0.14.1 | MIT OR Apache-2.0 | 终端 ASCII/UTF-8 二维码（v0.14） |
| reqwest | 0.12.28 | MIT OR Apache-2.0 | HTTP 客户端（rustls） |
| ring | 0.17.14 | Apache-2.0 AND ISC | AES-256-GCM、SHA-256、系统随机数 |
| serde / serde_json | 1.0.230 / 1.0.157 | MIT OR Apache-2.0 | 序列化 |
| sqlx（sqlite, runtime-tokio） | 0.8.6 | MIT OR Apache-2.0 | SQLite 存储 |
| thiserror | 2.0.24 | MIT OR Apache-2.0 | 错误类型 |
| tokio | 1.55.0 | MIT | 异步运行时 |
| tokio-tungstenite | 0.29.0 | MIT | WS 客户端（测试） |
| tower-http（fs, cors, trace） | 0.6.11 | MIT | 静态托管 / CORS / 日志 |
| tracing / tracing-subscriber | 0.1.45 / 0.3.24 | MIT | 日志 |
| uuid（v4, serde） | 1.30.0 | Apache-2.0 OR MIT | ID 生成 |
| tempfile（dev） | 3.27.0 | MIT OR Apache-2.0 | 测试临时目录 |

## 3. 直接依赖（Web 客户端，`apps/web`，WASM）

| crate | 版本 | 许可证 | 用途 |
| --- | --- | --- | --- |
| leptos（csr） | 0.8.23 | MIT | 响应式 UI 框架 |
| gloo-net | 0.6.0 | MIT OR Apache-2.0 | 浏览器 fetch / WebSocket |
| wasm-bindgen | =0.2.130 | MIT OR Apache-2.0 | JS 绑定（与 wasm-bindgen-cli 0.2.130 对齐） |
| wasm-bindgen-futures | =0.4.80 | MIT OR Apache-2.0 | wasm 异步桥接 |
| js-sys / web-sys | =0.3.107 | MIT OR Apache-2.0 | 浏览器 API 绑定 |
| console_error_panic_hook | 0.1 | MIT OR Apache-2.0 | panic 输出到 console |
| percent-encoding | 2 | MIT OR Apache-2.0 | URL 编码 |
| agentbridge-protocol | path | MIT（本项目） | 共享协议类型 |

## 4. 传递依赖中的特殊许可证说明

`cargo metadata --locked` 共 271 个包（含平台相关/传递依赖），绝大多数为 `MIT OR Apache-2.0` 或 `MIT`。以下是在选型时特别核对过的非「MIT/Apache-2.0 二选一」条目，均为宽松或 permissive 许可，**没有 GPL/AGPL 类 copyleft 依赖**：

| crate | 许可证 | 说明 |
| --- | --- | --- |
| ring | Apache-2.0 AND ISC | 密码学原语；三项许可（Apache-2.0 / ISC / OpenSSL 风格的组合声明），均为宽松许可 |
| rustls / rustls-webpki / hyper-rustls | Apache-2.0 OR ISC OR MIT / ISC | TLS 栈，宽松 |
| untrusted / subtle | ISC / BSD-3-Clause | ring/rustls 的传递依赖，宽松 |
| r-efi | MIT OR Apache-2.0 OR LGPL-2.1-or-later | 三选一，MIT/Apache-2.0 可选，无需 LGPL |
| ryu, foldhash, tinyvec, lru-slab | Apache-2.0 OR BSL-1.0 / Zlib OR … / 等 | 宽松（Zlib/BSL-1.0 均可选 MIT/Apache 项） |
| matchit | MIT AND BSD-3-Clause | axum 路由；两项宽松许可叠加 |
| aho-corasick, memchr | Unlicense OR MIT | 宽松 |
| zerocopy | BSD-2-Clause OR Apache-2.0 OR MIT | 宽松 |
| unicode-ident | (MIT OR Apache-2.0) AND Unicode-3.0 | Unicode 数据许可，宽松 |
| wasi / wasip2 / wit-bindgen / linux-raw-sys / rustix | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | 宽松 |
| libsqlite3-sys | MIT | 捆绑 SQLite（SQLite 本身为 Public Domain） |

## 5. 依赖策略

- 新增直接依赖须为 OSI 认可的开源许可且与 MIT 兼容（MIT / Apache-2.0 / BSD / ISC / Zlib / Unlicense / BSL-1.0 等宽松许可）；禁止引入 GPL / AGPL / SSPL 等 copyleft 依赖，除非只作为构建/开发期工具且不分发。
- 新增依赖需在本文件第 2/3 节登记（crate、版本、许可证、用途）。
- CI 可选执行 `cargo audit` 检查已知漏洞；发布前执行 `cargo tree -d` 与许可证复核。