#!/usr/bin/env bash
# ARCH-04 事件冷归档恢复演练（本地目录 / S3 兼容后端，单房间样例）。
#
# 从 `event_archive_manifests` 取一条已导出/已删除的 manifest，校验归档对象
# 的大小与 sha256，解压 ndjson.zst，核对行数，再导入临时 schema 的 `events` 表并
# 按 room_id 查询历史消息。全程不触碰 public.events，任一步不一致即非零退出。
#
# 用法：
#   bash scripts/ops/archive_restore_drill.sh \
#     --local-dir ./data/event-archive \
#     --manifest-id 123 \
#     --database-url "postgresql://synapse:synapse@127.0.0.1:55432/synapse_test"
#
#   bash scripts/ops/archive_restore_drill.sh \
#     --backend s3 --s3-bucket synapse-event-archive --s3-prefix events/ \
#     --s3-endpoint http://127.0.0.1:9000 --s3-region us-east-1 --s3-force-path-style \
#     --manifest-id 123 --database-url "postgresql://synapse:synapse@127.0.0.1:55432/synapse_test"
#
# S3 凭据只从环境变量读取：AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY（可选
# AWS_SESSION_TOKEN），或 MINIO_ROOT_USER / MINIO_ROOT_PASSWORD。
# 可选参数：--schema <name>（默认 archive_restore_drill_<pid>）、--keep-schema。
set -euo pipefail

BACKEND="local"
LOCAL_DIR=""
MANIFEST_ID=""
DATABASE_URL_ARG=""
SCHEMA_NAME=""
KEEP_SCHEMA=0
S3_BUCKET=""
S3_PREFIX=""
S3_ENDPOINT=""
S3_REGION="us-east-1"
S3_FORCE_PATH_STYLE=0

usage() {
    cat <<'EOF'
用法：bash scripts/ops/archive_restore_drill.sh (--local-dir <dir> | --backend s3 --s3-bucket <bucket> [--s3-prefix <prefix>] [--s3-endpoint <url>] [--s3-region <region>] [--s3-force-path-style]) --manifest-id <id> --database-url <url> [--schema <name>] [--keep-schema]
EOF
}

while [ $# -gt 0 ]; do
    case "${1}" in
        --backend)
            BACKEND="${2:?--backend 需要参数}"
            shift 2
            ;;
        --local-dir)
            LOCAL_DIR="${2:?--local-dir 需要参数}"
            shift 2
            ;;
        --s3-bucket)
            S3_BUCKET="${2:?--s3-bucket 需要参数}"
            shift 2
            ;;
        --s3-prefix)
            S3_PREFIX="${2:-}"
            shift 2
            ;;
        --s3-endpoint)
            S3_ENDPOINT="${2:-}"
            shift 2
            ;;
        --s3-region)
            S3_REGION="${2:?--s3-region 需要参数}"
            shift 2
            ;;
        --s3-force-path-style)
            S3_FORCE_PATH_STYLE=1
            shift
            ;;
        --manifest-id)
            MANIFEST_ID="${2:?--manifest-id 需要参数}"
            shift 2
            ;;
        --database-url)
            DATABASE_URL_ARG="${2:?--database-url 需要参数}"
            shift 2
            ;;
        --schema)
            SCHEMA_NAME="${2:?--schema 需要参数}"
            shift 2
            ;;
        --keep-schema)
            KEEP_SCHEMA=1
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            echo "未知参数：${1}" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [ -z "${MANIFEST_ID}" ]; then
    echo "缺少 --manifest-id" >&2
    usage >&2
    exit 2
fi
case "${BACKEND}" in
    local)
        if [ -z "${LOCAL_DIR}" ]; then
            echo "local 后端缺少 --local-dir" >&2
            usage >&2
            exit 2
        fi
        if [ ! -d "${LOCAL_DIR}" ]; then
            echo "本地归档目录不存在：${LOCAL_DIR}" >&2
            exit 2
        fi
        ;;
    s3)
        if [ -z "${S3_BUCKET}" ]; then
            echo "s3 后端缺少 --s3-bucket" >&2
            usage >&2
            exit 2
        fi
        if [ -z "${AWS_ACCESS_KEY_ID:-}" ] && [ -z "${MINIO_ROOT_USER:-}" ] && [ -z "${MINIO_ACCESS_KEY:-}" ]; then
            echo "s3 后端需要 AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY 或 MINIO_ROOT_USER/MINIO_ROOT_PASSWORD" >&2
            exit 2
        fi
        ;;
    *)
        echo "不支持的 --backend：${BACKEND}（可选 local | s3）" >&2
        exit 2
        ;;
esac
if ! printf '%s' "${MANIFEST_ID}" | grep -Eq '^[0-9]+$'; then
    echo "--manifest-id 必须是数字：${MANIFEST_ID}" >&2
    exit 2
fi

DATABASE_URL_ARG="${DATABASE_URL_ARG:-${DATABASE_URL:-${TEST_DATABASE_URL:-}}}"
if [ -z "${DATABASE_URL_ARG}" ]; then
    echo "未提供连接串：传 --database-url 或设置 DATABASE_URL / TEST_DATABASE_URL" >&2
    exit 2
fi

for tool in psql zstd awk wc; do
    if ! command -v "${tool}" >/dev/null 2>&1; then
        echo "未找到命令：${tool}" >&2
        exit 2
    fi
done
if [ "${BACKEND}" = "s3" ] && ! command -v python3 >/dev/null 2>&1; then
    echo "未找到命令：python3（S3 取对象需要）" >&2
    exit 2
fi
if command -v shasum >/dev/null 2>&1; then
    sha256_of() { shasum -a 256 "${1}" | awk '{print $1}'; }
elif command -v sha256sum >/dev/null 2>&1; then
    sha256_of() { sha256sum "${1}" | awk '{print $1}'; }
else
    echo "未找到 shasum / sha256sum" >&2
    exit 2
fi

s3_fetch_object() {
    local object_key="${1}"
    local output_path="${2}"
    S3_BUCKET="${S3_BUCKET}" S3_PREFIX="${S3_PREFIX}" S3_ENDPOINT="${S3_ENDPOINT}" \
        S3_REGION="${S3_REGION}" S3_FORCE_PATH_STYLE="${S3_FORCE_PATH_STYLE}" \
        ARCHIVE_OBJECT_KEY="${object_key}" ARCHIVE_OUTPUT_PATH="${output_path}" \
        python3 - <<'PY'
import hashlib
import hmac
import ipaddress
import os
import sys
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone


def first_env(*names):
    for name in names:
        value = os.environ.get(name, "").strip()
        if value:
            return value
    return ""


bucket = os.environ.get("S3_BUCKET", "").strip()
prefix = os.environ.get("S3_PREFIX", "").strip().strip("/")
region = os.environ.get("S3_REGION", "").strip() or "us-east-1"
raw_endpoint = os.environ.get("S3_ENDPOINT", "").strip()
force_path_style = os.environ.get("S3_FORCE_PATH_STYLE", "0") == "1"
object_key = os.environ.get("ARCHIVE_OBJECT_KEY", "")
output_path = os.environ.get("ARCHIVE_OUTPUT_PATH", "")

access_key = first_env("AWS_ACCESS_KEY_ID", "MINIO_ROOT_USER", "MINIO_ACCESS_KEY")
secret_key = first_env("AWS_SECRET_ACCESS_KEY", "MINIO_ROOT_PASSWORD", "MINIO_SECRET_KEY")
session_token = first_env("AWS_SESSION_TOKEN")
if not access_key or not secret_key:
    sys.exit("S3 凭据缺失：请设置 AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY 或 MINIO_ROOT_USER/MINIO_ROOT_PASSWORD")
if not bucket:
    sys.exit("S3 bucket 不能为空")

key = f"{prefix}/{object_key}" if prefix else object_key
key_segments = key.split("/")
if any(segment in ("", ".", "..") for segment in key_segments):
    sys.exit(f"归档对象 key 不合法：{key}")

if not raw_endpoint:
    domain = "amazonaws.com.cn" if region.startswith("cn-") else "amazonaws.com"
    scheme = "https"
    if force_path_style:
        authority = f"s3.{region}.{domain}"
        base_path = f"/{bucket}"
    else:
        authority = f"{bucket}.s3.{region}.{domain}"
        base_path = ""
else:
    parsed = urllib.parse.urlsplit(raw_endpoint)
    if parsed.scheme not in ("http", "https") or not parsed.hostname:
        sys.exit(f"S3 endpoint 不合法：{raw_endpoint}")
    scheme = parsed.scheme
    hostname = parsed.hostname
    port_suffix = f":{parsed.port}" if parsed.port else ""
    base = parsed.path.rstrip("/")
    is_ip = False
    try:
        ipaddress.ip_address(hostname)
        is_ip = True
    except ValueError:
        pass
    if force_path_style:
        authority = f"{hostname}{port_suffix}"
        base_path = f"{base}/{bucket}"
    else:
        if is_ip:
            sys.exit("S3 endpoint 为 IP 时必须使用 --s3-force-path-style")
        authority = f"{bucket}.{hostname}{port_suffix}"
        base_path = base

encoded_key = "/".join(urllib.parse.quote(segment, safe="-_.~") for segment in key_segments)
canonical_uri = f"{base_path}/{encoded_key}" if base_path else f"/{encoded_key}"
url = f"{scheme}://{authority}{canonical_uri}"

now = datetime.now(timezone.utc)
amz_date = now.strftime("%Y%m%dT%H%M%SZ")
date_stamp = now.strftime("%Y%m%d")
payload_hash = hashlib.sha256(b"").hexdigest()

headers = {
    "host": authority,
    "x-amz-content-sha256": payload_hash,
    "x-amz-date": amz_date,
}
if session_token:
    headers["x-amz-security-token"] = session_token
signed_header_names = sorted(headers)
canonical_headers = "".join(f"{name}:{headers[name]}\n" for name in signed_header_names)
signed_headers = ";".join(signed_header_names)

canonical_request = "\n".join(
    ["GET", canonical_uri, "", canonical_headers, signed_headers, payload_hash]
)
scope = f"{date_stamp}/{region}/s3/aws4_request"
string_to_sign = "\n".join(
    [
        "AWS4-HMAC-SHA256",
        amz_date,
        scope,
        hashlib.sha256(canonical_request.encode("utf-8")).hexdigest(),
    ]
)


def signing_key():
    key_bytes = ("AWS4" + secret_key).encode("utf-8")
    for part in (date_stamp, region, "s3", "aws4_request"):
        key_bytes = hmac.new(key_bytes, part.encode("utf-8"), hashlib.sha256).digest()
    return key_bytes


signature = hmac.new(signing_key(), string_to_sign.encode("utf-8"), hashlib.sha256).hexdigest()
request_headers = {
    "Authorization": (
        f"AWS4-HMAC-SHA256 Credential={access_key}/{scope}, "
        f"SignedHeaders={signed_headers}, Signature={signature}"
    ),
    "x-amz-content-sha256": payload_hash,
    "x-amz-date": amz_date,
}
if session_token:
    request_headers["x-amz-security-token"] = session_token

request = urllib.request.Request(url, headers=request_headers, method="GET")
try:
    with urllib.request.urlopen(request, timeout=30) as response:
        data = response.read()
except urllib.error.HTTPError as error:
    body = error.read(200).decode("utf-8", "replace")
    sys.exit(f"S3 GET 失败：HTTP {error.code} {body}")
except Exception as error:  # noqa: BLE001 - operator-facing drill error
    sys.exit(f"S3 GET 失败：{error}")

with open(output_path, "wb") as output:
    output.write(data)
PY
}

if [ -z "${SCHEMA_NAME}" ]; then
    SCHEMA_NAME="archive_restore_drill_$$"
fi
if ! printf '%s' "${SCHEMA_NAME}" | grep -Eq '^[a-z_][a-z0-9_]*$'; then
    echo "--schema 只允许小写字母、数字与下划线：${SCHEMA_NAME}" >&2
    exit 2
fi

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/archive_restore_drill.XXXXXX")"
SCHEMA_CREATED=0

cleanup() {
    local status=$?
    if [ "${SCHEMA_CREATED}" -eq 1 ] && [ "${KEEP_SCHEMA}" -eq 0 ]; then
        psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -c "DROP SCHEMA IF EXISTS ${SCHEMA_NAME} CASCADE" >/dev/null 2>&1 || true
    fi
    rm -rf "${WORK_DIR}"
    exit "${status}"
}
trap cleanup EXIT

# ① 读取 manifest
MANIFEST_LINE="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -F '|' -c \
        "SELECT room_id, object_key, format, row_count, bytes, checksum, status FROM event_archive_manifests WHERE id = ${MANIFEST_ID}"
)"
if [ -z "${MANIFEST_LINE}" ]; then
    echo "未找到 manifest id=${MANIFEST_ID}" >&2
    exit 1
fi
IFS='|' read -r ROOM_ID OBJECT_KEY FORMAT ROW_COUNT EXPECTED_BYTES EXPECTED_CHECKSUM STATUS <<<"${MANIFEST_LINE}"

if [ "${FORMAT}" != "ndjson.zst" ]; then
    echo "不支持的归档格式：${FORMAT}" >&2
    exit 1
fi
case "${STATUS}" in
    exported | deleted) ;;
    *)
        echo "manifest 状态不是 exported/deleted：${STATUS}" >&2
        exit 1
        ;;
esac

# ② 获取对象并校验大小与压缩对象 sha256
if [ "${BACKEND}" = "local" ]; then
    OBJECT_PATH="${LOCAL_DIR%/}/${OBJECT_KEY}"
    if [ ! -f "${OBJECT_PATH}" ]; then
        echo "归档对象不存在：${OBJECT_PATH}" >&2
        exit 1
    fi
else
    OBJECT_PATH="${WORK_DIR}/archive-object.zst"
    s3_fetch_object "${OBJECT_KEY}" "${OBJECT_PATH}"
fi
ACTUAL_BYTES="$(wc -c <"${OBJECT_PATH}" | tr -d '[:space:]')"
ACTUAL_CHECKSUM="$(sha256_of "${OBJECT_PATH}")"
if [ "${ACTUAL_BYTES}" != "${EXPECTED_BYTES}" ]; then
    echo "对象大小不一致：manifest bytes=${EXPECTED_BYTES} actual=${ACTUAL_BYTES}" >&2
    exit 1
fi
if [ "${ACTUAL_CHECKSUM}" != "${EXPECTED_CHECKSUM}" ]; then
    echo "对象 sha256 不一致：manifest=${EXPECTED_CHECKSUM} actual=${ACTUAL_CHECKSUM}" >&2
    exit 1
fi

# ③ 解压 NDJSON 并核对行数
NDJSON_PATH="${WORK_DIR}/archive.ndjson"
zstd -dc "${OBJECT_PATH}" >"${NDJSON_PATH}"
ACTUAL_ROWS="$(wc -l <"${NDJSON_PATH}" | tr -d '[:space:]')"
if [ "${ACTUAL_ROWS}" != "${ROW_COUNT}" ]; then
    echo "NDJSON 行数不一致：manifest row_count=${ROW_COUNT} actual=${ACTUAL_ROWS}" >&2
    exit 1
fi

# ④ 导入临时 schema 的最小 events 表
NDJSON_SQL="${NDJSON_PATH//\'/\'\'}"
SQL_FILE="${WORK_DIR}/import.sql"
cat >"${SQL_FILE}" <<SQL
CREATE SCHEMA ${SCHEMA_NAME};
CREATE TABLE ${SCHEMA_NAME}.events (
    event_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    sender TEXT NOT NULL,
    event_type TEXT NOT NULL,
    content JSONB NOT NULL,
    origin_server_ts BIGINT NOT NULL,
    state_key TEXT,
    is_redacted BOOLEAN,
    redacted_at BIGINT,
    redacted_by TEXT,
    unsigned JSONB,
    redacts TEXT
);
CREATE TABLE ${SCHEMA_NAME}.archive_lines (line JSONB NOT NULL);
\copy ${SCHEMA_NAME}.archive_lines(line) FROM '${NDJSON_SQL}'
INSERT INTO ${SCHEMA_NAME}.events (
    event_id, room_id, sender, event_type, content, origin_server_ts,
    state_key, is_redacted, redacted_at, redacted_by, unsigned, redacts
)
SELECT
    line->>'event_id',
    line->>'room_id',
    line->>'sender',
    line->>'event_type',
    line->'content',
    (line->>'origin_server_ts')::bigint,
    line->>'state_key',
    (line->>'is_redacted')::boolean,
    (line->>'redacted_at')::bigint,
    line->>'redacted_by',
    NULLIF(line->'unsigned', 'null'::jsonb),
    line->>'redacts'
FROM ${SCHEMA_NAME}.archive_lines;
SQL

psql "${DATABASE_URL_ARG}" -v ON_ERROR_STOP=1 -f "${SQL_FILE}" >/dev/null
SCHEMA_CREATED=1

IMPORTED_TOTAL="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -c \
        "SELECT count(*) FROM ${SCHEMA_NAME}.events"
)"
IMPORTED_ROOM="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -v room_id="${ROOM_ID}" <<SQL
SELECT count(*) FROM ${SCHEMA_NAME}.events WHERE room_id = :'room_id';
SQL
)"
if [ "${IMPORTED_TOTAL}" != "${ROW_COUNT}" ] || [ "${IMPORTED_ROOM}" != "${ROW_COUNT}" ]; then
    echo "导入行数不一致：manifest=${ROW_COUNT} total=${IMPORTED_TOTAL} room=${IMPORTED_ROOM}" >&2
    exit 1
fi

# ⑤ 按 room_id 查询恢复后的历史消息
STATS="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -F '|' -v room_id="${ROOM_ID}" <<SQL
SELECT count(*),
       count(DISTINCT event_id),
       coalesce(min(origin_server_ts), 0),
       coalesce(max(origin_server_ts), 0),
       coalesce(count(DISTINCT event_type), 0)
FROM ${SCHEMA_NAME}.events
WHERE room_id = :'room_id';
SQL
)"
IFS='|' read -r QUERY_COUNT DISTINCT_EVENTS TS_MIN TS_MAX EVENT_TYPES <<<"${STATS}"
if [ "${QUERY_COUNT}" != "${ROW_COUNT}" ] || [ "${DISTINCT_EVENTS}" != "${ROW_COUNT}" ]; then
    echo "查询校验失败：count=${QUERY_COUNT} distinct_event_id=${DISTINCT_EVENTS} expected=${ROW_COUNT}" >&2
    exit 1
fi

echo "backend=${BACKEND} manifest_id=${MANIFEST_ID} room_id=${ROOM_ID} status=${STATUS} format=${FORMAT}"
echo "object_key=${OBJECT_KEY} bytes=${ACTUAL_BYTES} sha256=${ACTUAL_CHECKSUM}"
echo "ndjson_rows=${ACTUAL_ROWS} imported_rows=${IMPORTED_TOTAL} room_rows=${IMPORTED_ROOM}"
echo "query: count=${QUERY_COUNT} distinct_event_ids=${DISTINCT_EVENTS} ts_min=${TS_MIN} ts_max=${TS_MAX} event_types=${EVENT_TYPES}"
if [ "${KEEP_SCHEMA}" -eq 1 ]; then
    echo "PASS: archive restore drill succeeded (kept schema ${SCHEMA_NAME})"
else
    echo "PASS: archive restore drill succeeded (schema ${SCHEMA_NAME} cleaned up)"
fi
