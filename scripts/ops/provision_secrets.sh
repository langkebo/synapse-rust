#!/bin/bash
# =============================================================================
# 固定共享密钥预置（仅显式执行，不打印密钥值）
# =============================================================================
# 用法:
#   scripts/ops/provision_secrets.sh --env dev-local --source <dir>
#   scripts/ops/provision_secrets.sh --env dev-local --from-env
#
# 行为:
#   - 从受控固定密钥包目录或现有 deploy/.env 迁移导入到 docker/deploy/secrets/；
#   - 目标文件已存在且值一致 => 幂等跳过；值不一致 => 默认拒绝（需 --force 通过受控轮换）；
#   - 只输出 secret_id、来源与 match/mismatch，不输出密钥内容；
#   - 不生成随机值；首次创建新环境时由离线密钥库/受控工具导入固定材料。
# =============================================================================
set -Eeuo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
if [ -n "${TJG_SECRETS_DIR:-}" ]; then
    case "$TJG_SECRETS_DIR" in
        /*) TARGET_DIR="$TJG_SECRETS_DIR" ;;
        *) TARGET_DIR="$ROOT/$TJG_SECRETS_DIR" ;;
    esac
else
    TARGET_DIR="$ROOT/docker/deploy/secrets"
fi
ENV_FILE="$ROOT/docker/deploy/.env"
ENV_NAME="dev-local"
SOURCE_DIR=""
FROM_ENV=false
FORCE=false

usage() {
    sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
    case "$1" in
        --env)
            ENV_NAME="${2:-}"
            shift 2
            ;;
        --source)
            SOURCE_DIR="${2:-}"
            shift 2
            ;;
        --from-env)
            FROM_ENV=true
            shift
            ;;
        --force)
            FORCE=true
            shift
            ;;
        --help | -h)
            usage
            exit 0
            ;;
        *)
            echo "未知参数: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [ -z "$ENV_NAME" ]; then
    echo "缺少 --env 名称" >&2
    exit 2
fi
if [ -n "$SOURCE_DIR" ] && [ "$FROM_ENV" = "true" ]; then
    echo "--source 与 --from-env 只能二选一" >&2
    exit 2
fi
if [ -z "$SOURCE_DIR" ] && [ "$FROM_ENV" != "true" ]; then
    echo "必须指定 --source <固定密钥包目录> 或 --from-env（从现有 .env 迁移）" >&2
    exit 2
fi

reject_placeholder() {
    local secret_id="$1" value="$2"
    case "$value" in
        "" | *CHANGE_ME* | *change-me* | *your-* | __REQUIRED_* | __PROVISIONED_*)
            echo "secret_id=${secret_id}: 拒绝导入空值/占位符" >&2
            return 1
            ;;
    esac
    if [ "${#value}" -lt 8 ]; then
        echo "secret_id=${secret_id}: 值过短，拒绝导入" >&2
        return 1
    fi
}

env_value_from_file() {
    local key="$1"
    [ -f "$ENV_FILE" ] || return 1
    grep "^${key}=" "$ENV_FILE" | tail -n 1 | cut -d'=' -f2-
}

read_source_value() {
    local secret_id="$1" env_key="$2"
    if [ -n "$SOURCE_DIR" ]; then
        local file="$SOURCE_DIR/$secret_id"
        [ -s "$file" ] || file="$SOURCE_DIR/$env_key"
        if [ ! -s "$file" ]; then
            echo "secret_id=${secret_id}: 固定密钥包缺少文件 $secret_id（或 $env_key）" >&2
            return 1
        fi
        tr -d '\r\n' <"$file"
        return 0
    fi
    local value
    value="$(env_value_from_file "$env_key" || true)"
    if [ -z "$value" ]; then
        echo "secret_id=${secret_id}: .env 缺少 ${env_key}；请改用 --source 固定密钥包" >&2
        return 1
    fi
    printf '%s' "$value"
}

mkdir -p "$TARGET_DIR"
chmod 700 "$TARGET_DIR"

provision_one() {
    local secret_id="$1" env_key="$2"
    local value target tmp
    value="$(read_source_value "$secret_id" "$env_key")"
    reject_placeholder "$secret_id" "$value"
    target="$TARGET_DIR/$secret_id"

    if [ -f "$target" ]; then
        if [ "$(cat "$target")" = "$value" ]; then
            chmod 600 "$target"
            echo "secret_id=${secret_id}: 已固定且一致（幂等跳过，env=${ENV_NAME}）"
            return 0
        fi
        if [ "$FORCE" != "true" ]; then
            echo "secret_id=${secret_id}: 目标已存在但与来源不一致，拒绝覆盖（轮换请显式 --force 并同步消费端）" >&2
            return 1
        fi
        echo "secret_id=${secret_id}: 检测到受控轮换（--force）" >&2
    fi

    tmp="$(mktemp "${target}.tmp.XXXXXX")"
    umask 077
    printf '%s\n' "$value" >"$tmp"
    mv -f "$tmp" "$target"
    chmod 600 "$target"
    echo "secret_id=${secret_id}: 已导入固定密钥文件（env=${ENV_NAME}，权限 0600）"
}

provision_one smtp_password SMTP_PASSWORD
provision_one turn_shared_secret TURN_SHARED_SECRET
provision_one admin_shared_secret ADMIN_SHARED_SECRET
provision_one registration_shared_secret REGISTRATION_SHARED_SECRET
provision_one admin_mfa_shared_secret ADMIN_MFA_SHARED_SECRET

# 校验 /app/data 下的 auth_secrets 固定文件已由受控预置流程准备好（只校验，不生成）。
DATA_DIR="$ROOT/docker/deploy/synapse-data"
for pair in \
    "auth_token_signing_2026_12.pem:token_signing" \
    "auth_email_token_hmac_2026_12.secret:email_token_hmac" \
    "auth_password_pepper_2026_12.secret:password_pepper" \
    "attestation_verifier_token:attestation_verifier_token"; do
    file_name="${pair%%:*}"
    secret_id="${pair##*:}"
    path="$DATA_DIR/$file_name"
    if [ ! -s "$path" ]; then
        echo "secret_id=${secret_id}: 缺少固定密钥文件 ${path}；请先执行 docker/deploy/deploy.sh --provision-secrets 或从密钥库导入" >&2
        exit 1
    fi
    chmod 600 "$path" 2>/dev/null || true
done
echo "固定共享密钥预置校验完成（env=${ENV_NAME}，未输出任何密钥内容）"
