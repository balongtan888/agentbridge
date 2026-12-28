# syntax=docker/dockerfile:1
#
# AgentBridge server + relay image.
#
# Build context is the repository root (see docker-compose.yml):
#   ./scripts/build-web.sh                       # 先构建 Web 客户端到 apps/web/dist
#   docker build -f deploy/Dockerfile -t agentbridge:0.1.0 .
#
# 说明：
#   * 镜像内**不包含**任何 Agent CLI（codex / claude / opencode 等）——它们体积大且需要各自登录态。
#     如需在容器内运行 Agent，请在下面的运行时阶段自行安装，或把宿主机二进制/配置目录挂载进来
#     （例如 `-v ~/.codex:/home/agentbridge/.codex` 复用 Codex 登录态，配合 CODEX_HOME）。
#   * 默认以非 root 用户 agentbridge 运行，仅暴露 8642（server）与 8787（relay）供 compose 映射。

FROM rust:1.85-bookworm AS builder
WORKDIR /src
# 仅拷贝构建所需的清单先拉依赖（利用层缓存）
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY adapters ./adapters
COPY apps/server ./apps/server
COPY relay ./relay
COPY tests ./tests
RUN cargo build --release -p agentbridge-server -p agentbridge-relay

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 10001 --shell /usr/sbin/nologin agentbridge \
    && mkdir -p /data /workspace \
    && chown -R agentbridge:agentbridge /data /workspace
COPY --from=builder /src/target/release/agentbridge-server /usr/local/bin/agentbridge-server
COPY --from=builder /src/target/release/agentbridge-relay /usr/local/bin/agentbridge-relay
# Web 客户端静态产物（需在 docker build 前执行 ./scripts/build-web.sh 生成）
COPY --chown=agentbridge:agentbridge apps/web/dist /usr/local/share/agentbridge/web

ENV AGENTBRIDGE_DATA_DIR=/data \
    AGENTBRIDGE_WEB_DIR=/usr/local/share/agentbridge/web \
    RUST_LOG=agentbridge=info,warn
VOLUME ["/data"]
EXPOSE 8642 8787
USER agentbridge
WORKDIR /workspace

ENTRYPOINT ["agentbridge-server"]
CMD ["serve", "--bind", "0.0.0.0:8642", "--web-dir", "/usr/local/share/agentbridge/web", "--data-dir", "/data"]