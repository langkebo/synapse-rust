#!/usr/bin/env bash
# auth_secret_rotate.sh 的隔离演练/自测脚本。
#
# 仅在 mktemp 临时目录内操作（不读取/不修改真实配置、不连接数据库、不重启任何服务）：
#   1. dry-run 不写任何文件；
#   2. normal-rotate 生成 0600 PKCS#8 私钥并保留旧 kid（配置可继续解析，自动备份）；
#   3. emergency-rotate 移除旧 kid、仅保留新 kid（触发启动期应急吊销）；
#   4. email_token_hmac / password_pepper 对称密钥轮换（>=32 字节、0600）；
#   5. 缺失 purpose 自动补全、非法 kid / 缺 auth_secrets 拒绝执行。
#
# 用法：bash scripts/ops/auth_secret_rotation_drill.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
ROTATE="${SCRIPT_DIR}/auth_secret_rotate.sh"

for tool in python3 openssl; do
    if ! command -v "${tool}" >/dev/null 2>&1; then
        echo "缺少命令：${tool}" >&2
        exit 2
    fi
done
python3 -c 'import yaml' >/dev/null 2>&1 || {
    echo "缺少 PyYAML（python3 -c 'import yaml'）" >&2
    exit 2
}
if [[ ! -f "${ROTATE}" ]]; then
    echo "缺少脚本：${ROTATE}" >&2
    exit 2
fi

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/auth_secret_rotation_drill.XXXXXX")"
cleanup() {
    local status=$?
    rm -rf "${WORK_DIR}"
    exit "${status}"
}
trap cleanup EXIT

PASS_COUNT=0
fail() {
    echo "FAIL: $*" >&2
    exit 1
}
pass() {
    echo "  PASS: $*"
    PASS_COUNT=$((PASS_COUNT + 1))
}

CONFIG="${WORK_DIR}/homeserver.yaml"
SECRETS="${WORK_DIR}/secrets"
cat >"${CONFIG}" <<'YAML'
server_name: drill.example
auth_secrets:
  token_signing:
    active_kid: "2026-12"
    keys:
      - kid: "2026-12"
        algorithm: "ES256"
        key: "file:/run/secrets/auth_token_signing_2026-12.pem"
  email_token_hmac:
    active_kid: "2026-12"
    keys:
      - kid: "2026-12"
        key: "env:AUTH_EMAIL_TOKEN_HMAC_2026_12"
# 保留的注释应原样存在
client_access:
  mode: matrix_open
YAML

assert_yaml() {
    python3 - "${CONFIG}" "$@" <<'PY'
import sys, yaml
path = sys.argv[1]
purpose = sys.argv[2]
expected_active = sys.argv[3]
expected_keys = sys.argv[4:]
text = open(path, encoding="utf-8").read()
assert "# 保留的注释应原样存在" in text, "注释被破坏"
data = yaml.safe_load(text)
block = data["auth_secrets"][purpose]
assert block["active_kid"] == expected_active, (block["active_kid"], expected_active)
kids = [item["kid"] for item in block["keys"]]
assert kids == expected_keys, (kids, expected_keys)
for item in block["keys"]:
    assert item["key"].startswith("file:") or item["key"].startswith("env:"), item
PY
}

echo "[1/8] dry-run 不写文件"
CONFIG_SUM_BEFORE="$(shasum -a 256 "${CONFIG}" | awk '{print $1}')"
OUT="$(bash "${ROTATE}" normal-rotate --purpose token_signing --new-kid "2027-01" \
    --config "${CONFIG}" --secrets-dir "${SECRETS}")"
grep -q "dry-run" <<<"${OUT}" || fail "dry-run 未提示未写入"
[[ ! -e "${SECRETS}" ]] || fail "dry-run 不应创建密钥目录"
[[ ! -e "${CONFIG}.bak."* ]] || fail "dry-run 不应创建备份"
[[ "$(shasum -a 256 "${CONFIG}" | awk '{print $1}')" == "${CONFIG_SUM_BEFORE}" ]] || fail "dry-run 修改了配置"
pass "dry-run 无副作用"

echo "[2/8] normal-rotate token_signing"
bash "${ROTATE}" normal-rotate --purpose token_signing --new-kid "2027-01" \
    --config "${CONFIG}" --secrets-dir "${SECRETS}" --apply >/dev/null
KEY_FILE="${SECRETS}/auth_token_signing_2027-01.pem"
[[ -f "${KEY_FILE}" ]] || fail "未生成新私钥文件"
[[ "$(stat -f '%Lp' "${KEY_FILE}" 2>/dev/null || stat -c '%a' "${KEY_FILE}")" == "600" ]] || fail "私钥文件权限不是 600"
head -1 "${KEY_FILE}" | grep -q -- "-----BEGIN PRIVATE KEY-----" || fail "私钥不是 PKCS#8 PEM"
openssl pkey -in "${KEY_FILE}" -noout || fail "私钥无法解析"
assert_yaml token_signing "2027-01" "2026-12" "2027-01"
ls "${CONFIG}".bak.* >/dev/null 2>&1 || fail "未创建配置备份"
pass "正常轮换保留旧 kid 且新私钥 0600"

echo "[3/8] emergency-rotate token_signing"
EMERGENCY_OUT="$(bash "${ROTATE}" emergency-rotate --new-kid "2026-12-emergency" \
    --config "${CONFIG}" --secrets-dir "${SECRETS}" --apply)"
EMERGENCY_KEY="${SECRETS}/auth_token_signing_2026-12-emergency.pem"
[[ -f "${EMERGENCY_KEY}" ]] || fail "未生成应急私钥"
[[ "$(stat -f '%Lp' "${EMERGENCY_KEY}" 2>/dev/null || stat -c '%a' "${EMERGENCY_KEY}")" == "600" ]] || fail "应急私钥权限不是 600"
openssl pkey -in "${EMERGENCY_KEY}" -noout || fail "应急私钥无法解析"
assert_yaml token_signing "2026-12-emergency" "2026-12-emergency"
grep -q "token_signing_emergency_rotation" <<<"${EMERGENCY_OUT}" || fail "应急轮换说明缺少审计校验提示"
pass "应急轮换仅保留新 kid（旧 kid 被移除）"

echo "[4/8] normal-rotate email_token_hmac 对称密钥"
bash "${ROTATE}" normal-rotate --purpose email_token_hmac --new-kid "2027-01" \
    --config "${CONFIG}" --secrets-dir "${SECRETS}" --apply >/dev/null
HMAC_FILE="${SECRETS}/auth_email-token-hmac_2027-01.secret"
[[ -f "${HMAC_FILE}" ]] || fail "未生成 HMAC 密钥文件"
[[ "$(stat -f '%Lp' "${HMAC_FILE}" 2>/dev/null || stat -c '%a' "${HMAC_FILE}")" == "600" ]] || fail "HMAC 密钥权限不是 600"
python3 - "${HMAC_FILE}" <<'PY'
import base64, sys
raw = open(sys.argv[1], encoding="utf-8").read().strip()
decoded = base64.urlsafe_b64decode(raw + "=" * (-len(raw) % 4))
assert len(decoded) >= 32, len(decoded)
PY
assert_yaml email_token_hmac "2027-01" "2026-12" "2027-01"
pass "email_token_hmac 正常轮换"

echo "[5/8] password_pepper 轮换（缺失 purpose 自动补全）"
bash "${ROTATE}" normal-rotate --purpose password_pepper --new-kid "2027-01" \
    --config "${CONFIG}" --secrets-dir "${SECRETS}" --apply >/dev/null
assert_yaml password_pepper "2027-01" "2027-01"
pass "缺失 purpose 自动补全 enabled/active_kid/keys"

echo "[6/8] generate-key / generate-secret 单独生成"
bash "${ROTATE}" generate-key --kid "2027-02" --algorithm ES256 --out "${WORK_DIR}/es256.pem" --apply >/dev/null
bash "${ROTATE}" generate-key --kid "2027-02" --algorithm EdDSA --out "${WORK_DIR}/eddsa.pem" --apply >/dev/null
openssl pkey -in "${WORK_DIR}/es256.pem" -noout || fail "ES256 PEM 非法"
openssl pkey -in "${WORK_DIR}/eddsa.pem" -noout || fail "EdDSA PEM 非法"
bash "${ROTATE}" generate-secret --purpose password_pepper --kid "2027-02" \
    --out "${WORK_DIR}/pepper.secret" --apply >/dev/null
[[ -s "${WORK_DIR}/pepper.secret" ]] || fail "未生成 pepper 密钥"
pass "PKCS#8（ES256/EdDSA）与对称密钥生成"

echo "[7/8] 非法输入与缺失段拒绝"
set +e
bash "${ROTATE}" normal-rotate --purpose token_signing --new-kid "../evil" \
    --config "${CONFIG}" --secrets-dir "${SECRETS}" --apply >/dev/null 2>&1
BAD_KID_RC=$?
set -e
[[ "${BAD_KID_RC}" -eq 2 ]] || fail "非法 kid 应返回 2，实际 ${BAD_KID_RC}"
NO_AUTH_CONFIG="${WORK_DIR}/no-auth.yaml"
printf 'server_name: x\nclient_access:\n  mode: matrix_open\n' >"${NO_AUTH_CONFIG}"
set +e
bash "${ROTATE}" normal-rotate --purpose token_signing --new-kid "2027-01" \
    --config "${NO_AUTH_CONFIG}" --secrets-dir "${SECRETS}" --apply >/dev/null 2>&1
NO_AUTH_RC=$?
set -e
[[ "${NO_AUTH_RC}" -eq 1 ]] || fail "缺少 auth_secrets 段应返回 1，实际 ${NO_AUTH_RC}"
pass "非法 kid 与缺少 auth_secrets 被拒绝"

echo "[8/8] 重复密钥文件拒绝覆盖"
set +e
bash "${ROTATE}" normal-rotate --purpose token_signing --new-kid "2027-01" \
    --config "${CONFIG}" --secrets-dir "${SECRETS}" --apply >/dev/null 2>&1
DUP_RC=$?
set -e
[[ "${DUP_RC}" -eq 1 ]] || fail "重复密钥文件应拒绝（exit 1），实际 ${DUP_RC}"
pass "已存在密钥文件不会被覆盖"

echo "ALL ${PASS_COUNT} CHECKS PASSED"
