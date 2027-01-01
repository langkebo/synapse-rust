#!/bin/bash
# =============================================================================
# pre-commit 暂存区密钥门禁
# =============================================================================
# 优先 gitleaks protect --staged；未安装时使用最小高置信规则兜底（仍阻断提交，
# 不因工具缺失静默放行）。只输出文件名/行号，绝不打印命中值。
set -Eeuo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

if command -v gitleaks >/dev/null 2>&1; then
    gitleaks protect --staged --redact --config .gitleaks.toml --no-banner
    exit $?
fi

echo "ℹ️  未检测到 gitleaks，使用暂存区密钥兜底扫描（建议安装 gitleaks 获取完整规则）" >&2
tmp_hits="$(mktemp)"
trap 'rm -f "$tmp_hits"' EXIT

# 检查暂存区新增内容中的典型密钥形态；排除模板、文档示例与 CI 测试夹具（=ci- / =CI）。
while IFS= read -r file; do
    case "$file" in
        *.md | .env.example | docker/deploy/.env.example | docker/.env.example) continue ;;
    esac
    if git show ":$file" 2>/dev/null | grep -nE \
        -e '-----BEGIN (RSA |EC |OPENSSH |ENCRYPTED )?PRIVATE KEY-----|(TURN_SHARED_SECRET|SMTP_PASSWORD|POSTGRES_PASSWORD|REDIS_PASSWORD|ADMIN_SHARED_SECRET|REGISTRATION_SHARED_SECRET|ADMIN_MFA_SHARED_SECRET|TOKEN_HASH_SECRET|ATTESTATION_VERIFIER_TOKEN)[[:space:]]*[:=][[:space:]]*"?[A-Za-z0-9+/=._-]{16,}' |
        grep -vE 'CHANGE_ME|__REQUIRED_|__PROVISIONED_|your-|example|placeholder|=ci-|=CI' >/dev/null; then
        printf '  %s\n' "$file" >>"$tmp_hits"
    fi
done < <(git diff --cached --name-only --diff-filter=ACM)

if [ -s "$tmp_hits" ]; then
    echo "❌ 暂存区疑似明文密钥/私钥，提交已阻断（仅列文件）：" >&2
    cat "$tmp_hits" >&2
    echo "   请移除明文密钥并改为 file:/env: 引用或占位符后重新 git add。" >&2
    exit 1
fi
echo "✅ 暂存区密钥兜底扫描通过"
