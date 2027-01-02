#!/bin/bash
# =============================================================================
# 客户端访问运行模式校验（deploy.sh 与容器 entrypoint.sh 共用，单一实现）
# =============================================================================
# 校验项：
#   1. CLIENT_ACCESS_ATTESTATION_VERIFIER_MODE / ATTESTATION_VERIFIER_MODE 合法；
#   2. CLIENT_ACCESS_MTLS_MODE 若设置则必须为 off / optional / required；
#   3. attestation_verifier_mode=production 时：
#      - ATTESTATION_VERIFIER_EMBEDDED 必须显式为 false（禁止内嵌 verifier）；
#      - CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER 必须为 false（禁止开发 stub 契约）；
#      - ATTESTATION_VERIFICATION_URL 必须为 https:// 且主机非回环；
#      - 传入 `--token-file <path>` 时，共享 Bearer Token 文件必须存在且非空。
# 生产切换示例见 docker/deploy/attestation-verifier.production.env.example。
# =============================================================================
set -euo pipefail

fail() {
    echo "[client-access-config] ERROR: $*" >&2
    exit 1
}

token_file=""
while [ $# -gt 0 ]; do
    case "$1" in
        --token-file)
            shift
            opt="${1:-}"
            if [ -z "$opt" ]; then
                fail "--token-file 需要非空路径参数"
            fi
            token_file="$opt"
            ;;
        *)
            fail "未知参数: $1（用法: $0 [--token-file <path>]）"
            ;;
    esac
    shift
done

normalize_lower() {
    printf '%s' "$1" | tr '[:upper:]' '[:lower:]' | tr -d '[:space:]'
}

verifier_mode_raw="${CLIENT_ACCESS_ATTESTATION_VERIFIER_MODE:-${ATTESTATION_VERIFIER_MODE:-development}}"
case "$(normalize_lower "$verifier_mode_raw")" in
    "" | development | dev | dev_stub) verifier_mode="development" ;;
    production | prod) verifier_mode="production" ;;
    *)
        fail "不支持的 attestation verifier 模式: ${verifier_mode_raw}（可用值: development|dev|dev_stub 或 production|prod）"
        ;;
esac

if [ -n "${CLIENT_ACCESS_MTLS_MODE:-}" ]; then
    case "$(normalize_lower "$CLIENT_ACCESS_MTLS_MODE")" in
        off | optional | required) ;;
        *)
            fail "不支持的 CLIENT_ACCESS_MTLS_MODE=${CLIENT_ACCESS_MTLS_MODE}（可用值: off|optional|required）"
            ;;
    esac
fi

# 部署锁定：项目不提供 Web 客户端，所有后端部署强制 app_only + mTLS required。
# 本地非部署开发（未设置 SYNAPSE_DEPLOYMENT_LOCKDOWN=1）不受此分支限制。
if [ "$(normalize_lower "${SYNAPSE_DEPLOYMENT_LOCKDOWN:-0}")" = "1" ]; then
    mode="$(normalize_lower "${CLIENT_ACCESS_MODE:-}")"
    if [ "$mode" != "app_only" ]; then
        fail "部署环境强制 CLIENT_ACCESS_MODE=app_only（当前值: ${CLIENT_ACCESS_MODE:-<未设置>}）；禁止 matrix_open/audit 或缺失"
    fi
    mtls_mode="$(normalize_lower "${CLIENT_ACCESS_MTLS_MODE:-}")"
    if [ "$mtls_mode" != "required" ]; then
        fail "部署环境强制 CLIENT_ACCESS_MTLS_MODE=required（当前值: ${CLIENT_ACCESS_MTLS_MODE:-<未设置>}）；禁止 optional/off"
    fi
    require_mtls="$(normalize_lower "${CLIENT_ACCESS_REQUIRE_MTLS:-}")"
    if [ -n "$require_mtls" ] && [ "$require_mtls" != "true" ]; then
        fail "部署环境禁止 CLIENT_ACCESS_REQUIRE_MTLS=false（当前值: ${CLIENT_ACCESS_REQUIRE_MTLS}）"
    fi
    if [ "$verifier_mode" != "production" ]; then
        fail "部署环境强制 attestation_verifier_mode=production（当前值: ${verifier_mode_raw:-<未设置>}）；development 契约 stub 仅允许本地非锁定开发栈"
    fi
    allow_dev_verifier="$(normalize_lower "${CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER:-false}")"
    if [ "$verifier_mode" = "production" ] && [ "$allow_dev_verifier" != "false" ]; then
        fail "attestation_verifier_mode=production 时必须设置 CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER=false（当前值: ${CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER:-<未设置>}）"
    fi
fi

if [ "$verifier_mode" != "production" ]; then
    exit 0
fi

embedded="$(normalize_lower "${ATTESTATION_VERIFIER_EMBEDDED:-true}")"
if [ "$embedded" != "false" ]; then
    fail "attestation_verifier_mode=production 时必须设置 ATTESTATION_VERIFIER_EMBEDDED=false（当前值: ${ATTESTATION_VERIFIER_EMBEDDED:-<未设置，compose 默认 true>}）；内嵌 development 契约验证器必须关闭并改用独立 production verifier"
fi

allow_dev="$(normalize_lower "${CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER:-false}")"
if [ "$allow_dev" != "false" ]; then
    fail "attestation_verifier_mode=production 时必须设置 CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER=false（当前值: ${CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER:-<未设置>}）"
fi

verification_url="${ATTESTATION_VERIFICATION_URL:-}"
if [ -z "$verification_url" ]; then
    fail "attestation_verifier_mode=production 时必须配置 ATTESTATION_VERIFICATION_URL=https://<独立 verifier 地址>/v1/client-attestation"
fi

if [[ ! "$verification_url" =~ ^https://([^/]+)(/.*)?$ ]]; then
    fail "ATTESTATION_VERIFICATION_URL 必须为 https://<host>/... 形式（当前值: ${verification_url}）"
fi

authority="${BASH_REMATCH[1]}"
if [[ "$authority" == *@* ]]; then
    fail "ATTESTATION_VERIFICATION_URL 不得内嵌用户凭据（userinfo）"
fi

lower_authority="$(normalize_lower "$authority")"
case "$lower_authority" in
    localhost | localhost:* | 0.0.0.0 | 0.0.0.0:* | 127.* | \[::1\] | \[::1\]:* | ::1 | ::1:*)
        fail "attestation_verifier_mode=production 时 ATTESTATION_VERIFICATION_URL 不得指向回环地址（当前 host: ${authority}）"
        ;;
esac

if [ -n "$token_file" ]; then
    if [ ! -s "$token_file" ]; then
        fail "attestation_verifier_mode=production 需要非空共享 Bearer Token 文件: ${token_file}（与独立 verifier 使用同一 Token，权限 0600）"
    fi
fi

exit 0
