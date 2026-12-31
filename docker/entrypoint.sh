#!/bin/bash
set -euo pipefail

# 颜色定义
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m'

log_info() {
    echo -e "${BLUE}[INFO]${NC} $*"
}

log_success() {
    echo -e "${GREEN}[SUCCESS]${NC} $*"
}

log_warning() {
    echo -e "${YELLOW}[WARNING]${NC} $*"
}

log_error() {
    echo -e "${RED}[ERROR]${NC} $*" >&2
}

# 等待数据库就绪
wait_for_db() {
    local max_attempts="${DB_WAIT_ATTEMPTS:-30}"
    local interval="${DB_WAIT_INTERVAL:-2}"
    local attempt=0

    log_info "Waiting for database to be ready..."

    while [ $attempt -lt $max_attempts ]; do
        if pg_isready -h "${DB_HOST:-db}" -p "${DB_PORT:-5432}" -U "${DB_USER:-synapse}" >/dev/null 2>&1; then
            log_success "Database is ready"
            return 0
        fi

        attempt=$((attempt + 1))
        log_info "Attempt $attempt/$max_attempts: Database not ready, waiting ${interval}s..."
        sleep "$interval"
    done

    log_error "Database failed to become ready after $max_attempts attempts"
    return 1
}

# 运行数据库迁移
run_migrations() {
    if [ "${RUN_MIGRATIONS:-true}" != "true" ]; then
        log_info "Database migrations disabled (RUN_MIGRATIONS != true)"
        return 0
    fi

    log_info "Running database migrations..."

    export DB_HOST="${DB_HOST:-db}"
    export DB_PORT="${DB_PORT:-5432}"
    export DB_NAME="${DB_NAME:-synapse}"
    export DB_USER="${DB_USER:-synapse}"
    export DB_PASSWORD="${DB_PASSWORD}"
    export DATABASE_URL="${DATABASE_URL:-postgres://$DB_USER:$DB_PASSWORD@$DB_HOST:$DB_PORT/$DB_NAME}"

    if [ -f "/app/scripts/db_migrate.sh" ]; then
        if timeout "${MIGRATION_TIMEOUT:-300}" /app/scripts/db_migrate.sh migrate; then
            log_success "Database migrations completed successfully"
            return 0
        else
            log_error "Database migrations failed"
            if [ "${STOP_ON_MIGRATION_FAILURE:-true}" = "true" ]; then
                log_error "Stopping container due to migration failure"
                exit 1
            fi
            return 1
        fi
    else
        log_warning "Migration script not found at /app/scripts/db_migrate.sh"
        return 0
    fi
}

# 验证数据库架构
verify_schema() {
    if [ "${VERIFY_SCHEMA:-true}" != "true" ]; then
        log_info "Schema verification disabled (VERIFY_SCHEMA != true)"
        return 0
    fi

    log_info "Verifying database schema..."

    if [ -f "/app/scripts/db_migrate.sh" ]; then
        if /app/scripts/db_migrate.sh validate; then
            log_success "Schema verification passed"
            return 0
        else
            log_warning "Schema verification failed (non-fatal)"
            return 0
        fi
    else
        log_warning "Migration script not found, skipping schema verification"
        return 0
    fi
}

# 校验客户端访问运行模式约束（与 deploy.sh 共用同一脚本）：
# - 禁止非法 MTLS/verifier 模式；
# - attestation_verifier_mode=production 时必须关闭内嵌 verifier（false）、
#   禁用 development 契约 stub（allow=false）、配置非回环 HTTPS 独立 verifier URL
#   与共享 Bearer Token 文件。校验失败在等待数据库前即 fail-fast。
validate_client_access_runtime_config() {
    # 默认开启部署锁定：即使绕过 compose 直接 docker run，也不允许降级到
    # matrix_open/optional/off。仅显式注入 0 且使用独立开发配置时才可豁免。
    export SYNAPSE_DEPLOYMENT_LOCKDOWN="${SYNAPSE_DEPLOYMENT_LOCKDOWN:-1}"
    local checker="/app/scripts/check_client_access_runtime_env.sh"
    if [ ! -f "$checker" ]; then
        log_error "缺少客户端访问运行模式校验脚本: ${checker}"
        exit 1
    fi
    if ! bash "$checker" --token-file /app/data/attestation_verifier_token; then
        log_error "客户端访问运行模式配置无效，拒绝启动（参见 docker/deploy/attestation-verifier.production.env.example）"
        exit 1
    fi
}

# 可选：在容器内回环地址启动契约验证器，供本地/内网部署验证 B-08 验证链路。
# 生产环境应关闭本开关并把 client_access.attestation_verification_url 指向真实校验服务。
start_embedded_attestation_verifier() {
    if [ "${ATTESTATION_VERIFIER_EMBEDDED:-false}" != "true" ]; then
        return 0
    fi
    if [ ! -x /app/attestation_verifier ]; then
        log_error "ATTESTATION_VERIFIER_EMBEDDED=true 但镜像缺少 /app/attestation_verifier"
        exit 1
    fi
    local bind="${ATTESTATION_VERIFIER_BIND:-127.0.0.1:8099}"
    local port="${bind##*:}"
    log_info "Starting embedded client attestation verifier on ${bind}..."
    /app/attestation_verifier &
    local attempt=0
    while [ "$attempt" -lt 20 ]; do
        if curl -fsS "http://127.0.0.1:${port}/health" >/dev/null 2>&1; then
            log_success "Embedded attestation verifier is ready"
            return 0
        fi
        attempt=$((attempt + 1))
        sleep 0.5
    done
    log_error "Embedded attestation verifier failed to become ready on ${bind}"
    exit 1
}

# 主流程
main() {
    log_info "Starting Synapse Rust entrypoint..."

    # 配置兜底: 当 docker-compose 未挂载 rate_limit.yaml 时, 使用镜像内默认值,
    # 避免运行时因找不到 /app/config/rate_limit.yaml 而 fail-closed 退化为
    # "Rate limiter unavailable" 429 响应.
    if [ ! -f "/app/config/rate_limit.yaml" ] && [ -f "/app/config_defaults/rate_limit.yaml" ]; then
        log_info "Seeding /app/config/rate_limit.yaml from baked-in default"
        cp /app/config_defaults/rate_limit.yaml /app/config/rate_limit.yaml 2>/dev/null ||
            log_warning "Could not seed default rate_limit.yaml (read-only filesystem?)"
    fi

    # 运行模式校验必须在等待数据库之前 fail-fast（错误组合不应拖到 DB 就绪后才发现）
    validate_client_access_runtime_config

    # 等待数据库
    if ! wait_for_db; then
        log_error "Failed to connect to database"
        exit 1
    fi

    # 运行迁移
    if ! run_migrations; then
        log_warning "Migrations encountered issues, but continuing..."
    fi

    # 验证架构
    verify_schema

    # 可选内嵌本地应用证明验证器（仅受信任回环 127.0.0.1；生产应指向真实外部 verifier）
    start_embedded_attestation_verifier

    log_success "Initialization complete, starting application..."

    # 启动应用程序
    exec "$@"
}

main "$@"
