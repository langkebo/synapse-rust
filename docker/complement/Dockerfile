# Complement-compatible Dockerfile for synapse-rust
#
# This Dockerfile produces an image that follows the Complement base image
# contract (https://github.com/matrix-org/complement/blob/main/docs/homeserver-design-overview.md):
#   - /start.sh script that configures and starts the homeserver
#   - Listens on 8008 (client API) and 8448 (federation)
#   - Trusts the Complement CA certificate mounted at /complement/ca
#
# Build this image via:
#   docker build -t complement-synapse-rust -f docker/complement/Dockerfile .
#
# Run Complement tests via:
#   COMPLEMENT_BASE_IMAGE=complement-synapse-rust \
#     go test -v ./tests/complement/...

ARG RUST_VERSION=1.93.0  # [DEPRECATED] 已移除实际使用，保留仅用于文档引用。当前版本由 RUST_BUILDER_IMAGE pin 管理。
ARG RUST_BUILDER_IMAGE=rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc
# 必须与 docker/Dockerfile 的同名 ARG 保持一致（升 digest 清 CVE 的理由见那里）
ARG DEBIAN_BASE_IMAGE=debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
ARG MIRROR_URL=
# 必须与 `docker/Dockerfile` 的 `ARG CARGO_FEATURE_ARGS` 默认值**逐字相等**
# （门禁：`scripts/ci/check_feature_arg_consistency.py`）。Complement 是协议兼容性
# 测试，跑的就是出货 feature 集，不能拿一个更小的集合去"测过"。
ARG CARGO_FEATURE_ARGS="--features all-extensions --no-default-features"

# ============================================================================
# Stage 1: builder — reuse the main project builder
# ============================================================================
FROM ${RUST_BUILDER_IMAGE} AS builder

ARG CARGO_FEATURE_ARGS="--features all-extensions --no-default-features"
# [O2-1] 与主 Dockerfile 保持一致，提高并行编译速度
ARG CARGO_BUILD_JOBS=4

WORKDIR /workspace

ENV CARGO_INCREMENTAL=0 \
    CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS} \
    CARGO_NET_RETRY=10 \
    CARGO_HTTP_CHECK_REVOKE=false \
    CARGO_TERM_COLOR=always \
    SQLX_OFFLINE=true \
    CARGO_PROFILE_RELEASE_LTO=false \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=8 \
    CARGO_PROFILE_RELEASE_STRIP=symbols \
    CARGO_PROFILE_RELEASE_DEBUG=false \
    CARGO_PROFILE_RELEASE_PANIC=unwind \
    RUSTFLAGS="-C link-arg=-Wl,--gc-sections -C link-arg=-Wl,-z,relro,-z,now"

RUN if [ -n "${MIRROR_URL}" ]; then sed -i "s|deb.debian.org|${MIRROR_URL}|g" /etc/apt/sources.list.d/debian.sources; fi && \
    apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    clang \
    file \
    pkg-config \
    libssl-dev \
    build-essential \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY .sqlx ./.sqlx
COPY .cargo/config.toml ./.cargo/config.toml
COPY synapse-common/Cargo.toml      ./synapse-common/Cargo.toml
COPY synapse-cache/Cargo.toml       ./synapse-cache/Cargo.toml
COPY synapse-storage/Cargo.toml     ./synapse-storage/Cargo.toml
COPY synapse-e2ee/Cargo.toml        ./synapse-e2ee/Cargo.toml
COPY synapse-federation/Cargo.toml  ./synapse-federation/Cargo.toml
COPY synapse-services/Cargo.toml    ./synapse-services/Cargo.toml
COPY synapse-web/Cargo.toml         ./synapse-web/Cargo.toml
COPY synapse-test-utils/Cargo.toml  ./synapse-test-utils/Cargo.toml

RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/workspace/target,sharing=locked \
    mkdir -p src src/bin synapse-common/src synapse-cache/src synapse-storage/src synapse-e2ee/src \
             synapse-federation/src synapse-services/src synapse-web/src synapse-test-utils/src && \
    echo "fn main() {}" > src/main.rs && \
    echo "fn main() {}" > src/bin/healthcheck.rs && \
    echo "pub fn stub() {}" > synapse-common/src/lib.rs && \
    echo "pub fn stub() {}" > synapse-cache/src/lib.rs && \
    echo "pub fn stub() {}" > synapse-storage/src/lib.rs && \
    echo "pub fn stub() {}" > synapse-e2ee/src/lib.rs && \
    echo "pub fn stub() {}" > synapse-federation/src/lib.rs && \
    echo "pub fn stub() {}" > synapse-services/src/lib.rs && \
    echo "pub fn stub() {}" > synapse-web/src/lib.rs && \
    echo "pub fn stub() {}" > synapse-test-utils/src/lib.rs && \
    cargo fetch --locked && \
    rm -rf src/ synapse-common/src synapse-cache/src synapse-storage/src synapse-e2ee/src \
           synapse-federation/src synapse-services/src synapse-web/src synapse-test-utils/src

COPY . .
RUN rm -f rust-toolchain rust-toolchain.toml

RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/workspace/target,sharing=locked \
    cargo build --release --locked ${CARGO_FEATURE_ARGS} --bin synapse-rust --bin healthcheck && \
    install -Dm755 target/release/synapse-rust          /out/app/synapse-rust && \
    install -Dm755 target/release/healthcheck           /out/app/healthcheck && \
    install -Dm755 docker/db_migrate.sh                 /out/app/scripts/db_migrate.sh && \
    mkdir -p /out/app/config /out/app/data /out/app/logs /out/app/migrations && \
    cp -R migrations/. /out/app/migrations/

# ============================================================================
# Stage 2: Complement runtime image
# ============================================================================
FROM ${DEBIAN_BASE_IMAGE}

# 与 `docker/Dockerfile` 的 `tools` 阶段同一处置（体积预算与完整理由见那边文件头）：
# `postgresql-client` **元包**会经 `postgresql-client-common` 拖进 ~56 MB Perl
# （perl + perl-modules + libperl5.36），而 `postgresql-client` 唯一比
# `postgresql-client-15` 多出来的就是那个 Perl 包装脚本 `/usr/bin/psql`。
# 本镜像只在 `/start.sh` 里用 `psql` 建库/探活，包装脚本这层间接没有价值。
# 真实二进制复制到 `/usr/local/bin`（PATH 里排在 /usr/bin 之前，`start.sh` 直接调 `psql`），
# 再 purge 掉 client 包与 perl 全家；要删的 perl 包名从 dpkg 现查，不硬编码版本号。
#
# 顺带修掉与主 Dockerfile 同款的静默缺陷：`MIRROR_URL` 在第一个 FROM 之前声明，
# stage 内**不可见**，原先那行 `sed` 一直拿空值 —— 换源从未生效。这里重新声明。
ARG MIRROR_URL=
ARG PG_MAJOR=15
# hadolint ignore=SC2046
RUN --mount=type=cache,target=/var/lib/apt/lists,sharing=locked \
    --mount=type=cache,target=/var/cache/apt,sharing=locked \
    if [ -n "${MIRROR_URL}" ]; then sed -i "s|deb.debian.org|${MIRROR_URL}|g" /etc/apt/sources.list.d/debian.sources; fi && \
    apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3 \
    postgresql-client-${PG_MAJOR} \
    curl \
    tini \
    bash \
    jq \
    && cp -a "/usr/lib/postgresql/${PG_MAJOR}/bin/." /usr/local/bin/ \
    && apt-get purge -y postgresql-client-${PG_MAJOR} postgresql-client-common \
       $(dpkg-query -W -f='${Package}\n' perl 'libperl*' 'perl-modules*' 2>/dev/null || true)

COPY --from=builder /out/app /app

# Complement start script — must be at /start.sh per the Complement contract
COPY docker/complement/start.sh /start.sh
RUN chmod +x /start.sh

WORKDIR /app

ENV RUST_LOG=info \
    RUST_BACKTRACE=1 \
    HOME=/app \
    SYNAPSE_CONFIG_PATH=/app/config/homeserver.yaml \
    SYNAPSE_HEALTHCHECK_HOST=127.0.0.1 \
    SYNAPSE_HEALTHCHECK_PORT=8008 \
    PATH=/app:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

EXPOSE 8008 8448

ENTRYPOINT ["/usr/bin/tini", "--", "/start.sh"]
