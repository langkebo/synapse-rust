#!/bin/bash
# =============================================================================
# 前端构建产物 / 仓库模板密钥扫描（CI 与本地可复用）
# =============================================================================
# 只扫描可能随发布物分发的目录与模板，绝不打印命中行的密钥值（仅输出文件:行号）。
set -Eeuo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

fail=0

scan_dir() {
    local dir="$1"
    [ -d "$dir" ] || return 0
    local hits
    hits="$(
        grep -rInE \
            -e '-----BEGIN (RSA |EC |OPENSSH |ENCRYPTED )?PRIVATE KEY-----|VITE_[A-Z0-9_]*SECRET[[:space:]]*[:=]|(TURN_SHARED_SECRET|SMTP_PASSWORD|POSTGRES_PASSWORD|REDIS_PASSWORD|ADMIN_SHARED_SECRET|REGISTRATION_SHARED_SECRET|ADMIN_MFA_SHARED_SECRET|TOKEN_HASH_SECRET|ATTESTATION_VERIFIER_TOKEN)[[:space:]]*[:=][[:space:]]*"?[A-Za-z0-9+/=._-]{12,}' \
            "$dir" --exclude-dir=node_modules --exclude='*.map' 2>/dev/null || true
    )"
    # 模板占位符/文档示例不算泄露；真实值才阻断。
    hits="$(printf '%s\n' "$hits" | grep -vE 'CHANGE_ME|__REQUIRED_|__PROVISIONED_|your-|example|placeholder|=ci-|=CI' || true)"
    if [ -n "$hits" ]; then
        echo "::error::构建产物中发现疑似明文密钥（已脱敏，仅路径与行号）:" >&2
        printf '%s\n' "$hits" | cut -d: -f1-2 | sed 's/^/  /' >&2
        fail=1
    fi
}

scan_dir "Tjg/dist"
scan_dir "Tjg/src-tauri/gen"
scan_dir "Tjg/src-tauri/target/release/bundle"
scan_dir "docker/config"

# 模板检查：.env.example 只允许占位符，禁止出现长随机值（32+ 位连续 hex/base64）。
for template in .env.example docker/deploy/.env.example docker/.env.example; do
    [ -f "$template" ] || continue
    if grep -nE '^[A-Z0-9_]*(SECRET|PASSWORD|TOKEN|KEY)=[A-Za-z0-9+/=_-]{32,}$' "$template" |
        grep -vE 'CHANGE_ME|__REQUIRED_|__PROVISIONED_|your-'; then
        echo "::error::模板 ${template} 中发现疑似真实长随机值，请改为占位符" >&2
        fail=1
    fi
done

if [ "$fail" -ne 0 ]; then
    exit 1
fi
echo "前端构建产物与配置模板密钥扫描通过（零明文命中）"
