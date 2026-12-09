# syntax=docker/dockerfile:1.7
# Alertmanager webhook 接收器（Rust + axum）。
#
# **构建上下文是仓库根**（compose 里 `build.context: ../../`），因为本服务是 Cargo
# workspace 成员；构建只产出 `synapse-alert-handler` 一个二进制。
#   docker build -f docker/deploy/alert-handler/Dockerfile -t alert-handler .
#
# 为什么不用 alpine/musl：workspace 没有 musl target 配置，另起一套会引入第二条
# 工具链与第二份依赖树；运行镜像与主镜像同为 debian-bookworm-slim，apt/CVE 的
# 处置路径只有一条。
ARG RUST_BUILDER_IMAGE=rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc
# 必须与 `docker/Dockerfile` 的同名 ARG 保持一致（升 digest 清 CVE 的理由见那里）
ARG DEBIAN_BASE_IMAGE=debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e

FROM ${RUST_BUILDER_IMAGE} AS builder
WORKDIR /workspace

# 整仓 COPY：workspace 解析需要每个成员的 manifest 与 `[patch]` 指向的 vendor/，
# 少一个就 `failed to load manifest`。根 `.dockerignore` 已把 docs/、scripts/、
# tests/、target/、.git/ 裁掉（实测上下文 ~11MB），不会把仓库历史带进来。
COPY . .

# `-p` 只编译这一个 crate 及其依赖（不碰 synapse-web 等）；registry 与 target/
# 都走 cache mount，重复构建只重编本 crate。
#
# 关于 strip：workspace 的 `[profile.release]` 带 lto、不带 strip（主镜像需要符号
# 做 backtrace）。这个二进制只回 200 并转发一条 JSON，不需要符号表：20MB -> ~6MB。
# 只在这里 strip，不动全局 profile。
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/workspace/target,sharing=locked \
    cargo build --release --locked -p synapse-alert-handler && \
    strip -s target/release/synapse-alert-handler && \
    install -Dm755 target/release/synapse-alert-handler /out/alert-handler

FROM ${DEBIAN_BASE_IMAGE} AS runtime

# 不装 curl/wget：健康检查由二进制自己的 `--health` 完成（见 compose 的 healthcheck），
# 运行镜像里因此没有任何 HTTP 客户端。
# 也**不**装 ca-certificates：reqwest 用的是 rustls + webpki-roots（内置根证书）。
# 若下游 webhook 用私有 CA，需要改成 `rustls-tls-native-roots` 并装 ca-certificates。
WORKDIR /app
COPY --from=builder /out/alert-handler /app/alert-handler

# 非 root（nobody:nogroup）。本服务只读入告警并回 200，不需要写权限。
USER 65534:65534

EXPOSE 8080
ENTRYPOINT ["/app/alert-handler"]
