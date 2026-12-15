#!/usr/bin/env bash
# ARCH-04 灰度上线前归档观测面板与巡检脚本（只读）。
#
# 采集四类指标，作为 F1–F5 的触发判据：
#   1. events 行数与各 HASH 分区体积；
#   2. event_archive_manifests 各状态数量、活跃/停滞与失败数；
#   3. 归档对象目录（local）或桶（s3）对象数量与体积；
#   4. metrics 文本里的归档/retention 周期耗时与失败数。
#
# 用法：
#   bash scripts/ops/archive_observation.sh \
#     --backend local --local-dir ./data/event-archive \
#     --metrics-url http://127.0.0.1:9090/metrics \
#     --metrics-token-file /etc/synapse-rust/metrics-token \
#     --database-url "postgresql://synapse:synapse@127.0.0.1:55432/synapse"
#
# 退出码：0 成功；1 采集/巡检失败；2 参数或环境错误。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/archive_restore_common.sh
source "${SCRIPT_DIR}/lib/archive_restore_common.sh"

BACKEND="local"
LOCAL_DIR=""
S3_BUCKET=""
S3_PREFIX=""
S3_ENDPOINT=""
S3_REGION="us-east-1"
S3_FORCE_PATH_STYLE=0
DATABASE_URL_ARG=""
METRICS_URL=""
METRICS_TOKEN=""
METRICS_TOKEN_FILE=""
METRICS_FILE=""
SKIP_METRICS=0
STALE_SECONDS=3600
MAX_FAILED_MANIFESTS=0
MAX_STALE_MANIFESTS=0
MAX_LAG_SECONDS=""
MAX_OBJECT_DRIFT_BYTES=""
PANEL_FILE=""

usage() {
    cat <<'EOF'
用法：bash scripts/ops/archive_observation.sh [--backend local --local-dir <dir> | --backend s3 --s3-bucket <bucket> [--s3-prefix <prefix>] [--s3-endpoint <url>] [--s3-region <region>] [--s3-force-path-style]] [--database-url <url>] (--metrics-url <url> [--metrics-token <token> | --metrics-token-file <path>] | --metrics-file <path> | --skip-metrics) [--stale-seconds <n>] [--max-failed-manifests <n>] [--max-stale-manifests <n>] [--max-lag-seconds <n>] [--max-object-drift-bytes <n>]
EOF
}

cleanup() {
    local status=$?
    if [ -n "${PANEL_FILE}" ]; then
        rm -f "${PANEL_FILE}"
    fi
    exit "${status}"
}
trap cleanup EXIT

require_non_negative_int() {
    local name="${1}"
    local value="${2}"
    if ! printf '%s' "${value}" | grep -Eq '^[0-9]+$'; then
        echo "${name} 必须是非负整数：${value}" >&2
        exit 2
    fi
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
        --database-url)
            DATABASE_URL_ARG="${2:?--database-url 需要参数}"
            shift 2
            ;;
        --metrics-url)
            METRICS_URL="${2:?--metrics-url 需要参数}"
            shift 2
            ;;
        --metrics-token)
            METRICS_TOKEN="${2:?--metrics-token 需要参数}"
            shift 2
            ;;
        --metrics-token-file)
            METRICS_TOKEN_FILE="${2:?--metrics-token-file 需要参数}"
            shift 2
            ;;
        --metrics-file)
            METRICS_FILE="${2:?--metrics-file 需要参数}"
            shift 2
            ;;
        --skip-metrics)
            SKIP_METRICS=1
            shift
            ;;
        --stale-seconds)
            STALE_SECONDS="${2:?--stale-seconds 需要参数}"
            shift 2
            ;;
        --max-failed-manifests)
            MAX_FAILED_MANIFESTS="${2:?--max-failed-manifests 需要参数}"
            shift 2
            ;;
        --max-stale-manifests)
            MAX_STALE_MANIFESTS="${2:?--max-stale-manifests 需要参数}"
            shift 2
            ;;
        --max-lag-seconds)
            MAX_LAG_SECONDS="${2:?--max-lag-seconds 需要参数}"
            shift 2
            ;;
        --max-object-drift-bytes)
            MAX_OBJECT_DRIFT_BYTES="${2:?--max-object-drift-bytes 需要参数}"
            shift 2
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

METRICS_SOURCES=0
if [ -n "${METRICS_URL}" ]; then
    METRICS_SOURCES=$((METRICS_SOURCES + 1))
fi
if [ -n "${METRICS_FILE}" ]; then
    METRICS_SOURCES=$((METRICS_SOURCES + 1))
fi
if [ "${SKIP_METRICS}" -eq 1 ] && [ "${METRICS_SOURCES}" -gt 0 ]; then
    echo "--skip-metrics 不能与 --metrics-url/--metrics-file 同时使用" >&2
    exit 2
fi
if [ "${SKIP_METRICS}" -eq 0 ] && [ "${METRICS_SOURCES}" -ne 1 ]; then
    echo "必须且只能提供 --metrics-url、--metrics-file 之一（或显式 --skip-metrics）" >&2
    exit 2
fi
if [ -n "${METRICS_TOKEN}" ] && [ -n "${METRICS_TOKEN_FILE}" ]; then
    echo "--metrics-token 与 --metrics-token-file 不能同时使用" >&2
    exit 2
fi
if [ -n "${METRICS_TOKEN_FILE}" ] && [ ! -r "${METRICS_TOKEN_FILE}" ]; then
    echo "metrics token 文件不可读：${METRICS_TOKEN_FILE}" >&2
    exit 2
fi
if [ -n "${MAX_LAG_SECONDS}" ] && [ "${SKIP_METRICS}" -eq 1 ]; then
    echo "--max-lag-seconds 需要 metrics 来源，不能与 --skip-metrics 同时使用" >&2
    exit 2
fi

require_non_negative_int "--stale-seconds" "${STALE_SECONDS}"
require_non_negative_int "--max-failed-manifests" "${MAX_FAILED_MANIFESTS}"
require_non_negative_int "--max-stale-manifests" "${MAX_STALE_MANIFESTS}"
if [ -n "${MAX_LAG_SECONDS}" ]; then
    require_non_negative_int "--max-lag-seconds" "${MAX_LAG_SECONDS}"
fi
if [ -n "${MAX_OBJECT_DRIFT_BYTES}" ]; then
    require_non_negative_int "--max-object-drift-bytes" "${MAX_OBJECT_DRIFT_BYTES}"
fi

DATABASE_URL_ARG="${DATABASE_URL_ARG:-${DATABASE_URL:-${TEST_DATABASE_URL:-}}}"
if [ -z "${DATABASE_URL_ARG}" ]; then
    echo "未提供连接串：传 --database-url 或设置 DATABASE_URL / TEST_DATABASE_URL" >&2
    exit 2
fi

for tool in psql python3; do
    if ! command -v "${tool}" >/dev/null 2>&1; then
        echo "未找到命令：${tool}" >&2
        exit 2
    fi
done

PANEL_FILE="$(mktemp "${TMPDIR:-/tmp}/archive_observation.XXXXXX")"

emit() {
    printf '%s\n' "${1}" >>"${PANEL_FILE}"
}

# ① schema 与 events 分区结构
SCHEMA_NAME="$(psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -c 'SELECT current_schema()')"
if [ -z "${SCHEMA_NAME}" ] || [ "${SCHEMA_NAME}" = "null" ]; then
    echo "无法确定当前 schema（请检查连接串的 search_path）" >&2
    exit 1
fi
emit "schema=${SCHEMA_NAME}"

EVENTS_RELKIND="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -c \
        "SELECT coalesce((SELECT relkind::text FROM pg_class WHERE oid = to_regclass('events')), '')"
)"
if [ "${EVENTS_RELKIND}" != "p" ]; then
    echo "events 表不存在或不是分区表（relkind=${EVENTS_RELKIND:-empty}）" >&2
    exit 1
fi
emit "events.relkind=${EVENTS_RELKIND}"

PARTITION_META="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -F '|' <<'SQL'
SELECT c.relname,
       pg_relation_size(c.oid),
       pg_indexes_size(c.oid),
       pg_total_relation_size(c.oid)
FROM pg_inherits i
JOIN pg_class c ON c.oid = i.inhrelid
WHERE i.inhparent = to_regclass('events')
ORDER BY c.relname;
SQL
)"
PARTITION_COUNT=0
TOTAL_ROWS=0
TOTAL_HEAP_BYTES=0
TOTAL_INDEX_BYTES=0
TOTAL_TABLE_BYTES=0
while IFS='|' read -r PART_NAME PART_HEAP PART_INDEX PART_TOTAL; do
    if [ -z "${PART_NAME}" ]; then
        continue
    fi
    PART_ROWS="$(
        psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -v part="${PART_NAME}" <<'SQL'
SELECT count(*) FROM :"part";
SQL
    )"
    PARTITION_COUNT=$((PARTITION_COUNT + 1))
    TOTAL_ROWS=$((TOTAL_ROWS + PART_ROWS))
    TOTAL_HEAP_BYTES=$((TOTAL_HEAP_BYTES + PART_HEAP))
    TOTAL_INDEX_BYTES=$((TOTAL_INDEX_BYTES + PART_INDEX))
    TOTAL_TABLE_BYTES=$((TOTAL_TABLE_BYTES + PART_TOTAL))
    emit "events.partition.${PART_NAME}.rows=${PART_ROWS}"
    emit "events.partition.${PART_NAME}.heap_bytes=${PART_HEAP}"
    emit "events.partition.${PART_NAME}.index_bytes=${PART_INDEX}"
    emit "events.partition.${PART_NAME}.total_bytes=${PART_TOTAL}"
done <<<"${PARTITION_META}"

if [ "${PARTITION_COUNT}" -eq 0 ]; then
    echo "events 分区表没有任何分区" >&2
    exit 1
fi
emit "events.partition_count=${PARTITION_COUNT}"
emit "events.total_rows=${TOTAL_ROWS}"
emit "events.heap_bytes=${TOTAL_HEAP_BYTES}"
emit "events.index_bytes=${TOTAL_INDEX_BYTES}"
emit "events.total_bytes=${TOTAL_TABLE_BYTES}"

# ② event_archive_manifests 状态与积压
MANIFESTS_TABLE="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -c \
        "SELECT coalesce(to_regclass('event_archive_manifests')::text, '')"
)"
if [ -z "${MANIFESTS_TABLE}" ]; then
    echo "event_archive_manifests 表不存在（schema=${SCHEMA_NAME}）" >&2
    exit 1
fi

MANIFEST_GROUPS="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -F '|' -c \
        "SELECT status, count(*) FROM event_archive_manifests GROUP BY status ORDER BY status"
)"
STATUS_exporting=0
STATUS_exported=0
STATUS_deleting=0
STATUS_deleted=0
STATUS_failed=0
UNKNOWN_STATUS_LINES=""
while IFS='|' read -r STATUS_NAME STATUS_ROWS; do
    if [ -z "${STATUS_NAME}" ]; then
        continue
    fi
    case "${STATUS_NAME}" in
        exporting) STATUS_exporting="${STATUS_ROWS}" ;;
        exported) STATUS_exported="${STATUS_ROWS}" ;;
        deleting) STATUS_deleting="${STATUS_ROWS}" ;;
        deleted) STATUS_deleted="${STATUS_ROWS}" ;;
        failed) STATUS_failed="${STATUS_ROWS}" ;;
        *) UNKNOWN_STATUS_LINES="${UNKNOWN_STATUS_LINES}manifests.status.${STATUS_NAME}=${STATUS_ROWS}"$'\n' ;;
    esac
done <<<"${MANIFEST_GROUPS}"

MANIFEST_SUMMARY="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -F '|' -c \
        "SELECT count(*),
                coalesce(sum(bytes) FILTER (WHERE status IN ('exported', 'deleting', 'deleted')), 0),
                coalesce(max(started_ts), 0),
                coalesce(max(completed_ts), 0)
         FROM event_archive_manifests"
)"
IFS='|' read -r MANIFEST_TOTAL MANIFEST_OBJECT_BYTES MAX_STARTED_TS MAX_COMPLETED_TS <<<"${MANIFEST_SUMMARY}"

ACTIVE_SUMMARY="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -F '|' -c \
        "SELECT count(*)
         FROM event_archive_manifests
         WHERE status IN ('exporting', 'deleting')"
)"
STALE_ACTIVE="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -c \
        "SELECT count(*)
         FROM event_archive_manifests
         WHERE status IN ('exporting', 'deleting')
           AND started_ts < (EXTRACT(EPOCH FROM now()) * 1000)::bigint - ${STALE_SECONDS} * 1000"
)"

emit "manifests.total=${MANIFEST_TOTAL}"
emit "manifests.status.exporting=${STATUS_exporting}"
emit "manifests.status.exported=${STATUS_exported}"
emit "manifests.status.deleting=${STATUS_deleting}"
emit "manifests.status.deleted=${STATUS_deleted}"
emit "manifests.status.failed=${STATUS_failed}"
if [ -n "${UNKNOWN_STATUS_LINES}" ]; then
    printf '%s' "${UNKNOWN_STATUS_LINES}" >>"${PANEL_FILE}"
fi
emit "manifests.active=${ACTIVE_SUMMARY}"
emit "manifests.stale_active=${STALE_ACTIVE}"
emit "manifests.object_bytes=${MANIFEST_OBJECT_BYTES}"
emit "manifests.last_started_ts=${MAX_STARTED_TS}"
emit "manifests.last_completed_ts=${MAX_COMPLETED_TS}"

# ③ 归档对象目录/桶统计
if [ "${BACKEND}" = "local" ]; then
    OBJECT_STATS="$(
        LOCAL_DIR="${LOCAL_DIR}" python3 - <<'PY'
import os

root = os.environ["LOCAL_DIR"]
count = 0
total = 0
for dirpath, _dirnames, filenames in os.walk(root):
    for name in filenames:
        path = os.path.join(dirpath, name)
        if os.path.isfile(path):
            count += 1
            total += os.path.getsize(path)
print(f"{count} {total}")
PY
    )"
    IFS=' ' read -r OBJECT_COUNT OBJECT_BYTES <<<"${OBJECT_STATS}"
    emit "objects.backend=local"
    emit "objects.root=${LOCAL_DIR}"
else
    OBJECT_STATS="$(s3_sum_objects)"
    IFS='|' read -r OBJECT_COUNT OBJECT_BYTES <<<"${OBJECT_STATS}"
    emit "objects.backend=s3"
    emit "objects.bucket=${S3_BUCKET}"
    emit "objects.prefix=${S3_PREFIX}"
fi
if ! printf '%s' "${OBJECT_COUNT}" | grep -Eq '^[0-9]+$' || ! printf '%s' "${OBJECT_BYTES}" | grep -Eq '^[0-9]+$'; then
    echo "对象统计结果非法：count=${OBJECT_COUNT} bytes=${OBJECT_BYTES}" >&2
    exit 1
fi
OBJECT_BYTES_DELTA=$((OBJECT_BYTES - MANIFEST_OBJECT_BYTES))
emit "objects.count=${OBJECT_COUNT}"
emit "objects.bytes=${OBJECT_BYTES}"
emit "objects.bytes_delta=${OBJECT_BYTES_DELTA}"

# ④ metrics：归档/retention 周期耗时与失败数
ARCHIVE_LAG_SECONDS=""
if [ "${SKIP_METRICS}" -eq 1 ]; then
    emit "metrics.status=skipped"
    emit "metrics.source=none"
else
    TOKEN="${METRICS_TOKEN}"
    if [ -n "${METRICS_TOKEN_FILE}" ]; then
        TOKEN="$(tr -d '\r\n' <"${METRICS_TOKEN_FILE}")"
    fi
    METRICS_OUTPUT="$(
        METRICS_URL="${METRICS_URL}" METRICS_FILE="${METRICS_FILE}" METRICS_TOKEN="${TOKEN}" python3 - <<'PY'
import os
import re
import sys
import urllib.error
import urllib.request


def fail(message):
    sys.stderr.write(message + "\n")
    sys.exit(1)


metrics_file = os.environ.get("METRICS_FILE", "")
metrics_url = os.environ.get("METRICS_URL", "")
if metrics_file:
    try:
        with open(metrics_file, "r", encoding="utf-8") as handle:
            text = handle.read()
    except OSError as error:
        fail(f"读取 metrics 文件失败：{error}")
    source = metrics_file
else:
    request = urllib.request.Request(metrics_url, method="GET")
    token = os.environ.get("METRICS_TOKEN", "").strip()
    if token:
        request.add_header("Authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(request, timeout=15) as response:
            text = response.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as error:
        fail(f"抓取 metrics 失败：HTTP {error.code} {metrics_url}")
    except Exception as error:  # noqa: BLE001 - operator-facing inspection error
        fail(f"抓取 metrics 失败：{error} ({metrics_url})")
    source = metrics_url

line_re = re.compile(r"^([a-zA-Z_:][a-zA-Z0-9_:]*)(?:\{[^}]*\})?\s+(\S+)(?:\s+\S+)?$")
values = {}
for raw in text.splitlines():
    line = raw.strip()
    if not line or line.startswith("#"):
        continue
    match = line_re.match(line)
    if not match:
        continue
    try:
        values[match.group(1)] = float(match.group(2))
    except ValueError:
        continue

pairs = [
    ("event_archive_runs_total", "archive.runs_total"),
    ("event_archive_exported_rows_total", "archive.exported_rows_total"),
    ("event_archive_exported_bytes_total", "archive.exported_bytes_total"),
    ("event_archive_deleted_rows_total", "archive.deleted_rows_total"),
    ("event_archive_failures_total", "archive.failures_total"),
    ("event_archive_pending_manifests", "archive.pending_manifests"),
    ("event_archive_lag_seconds", "archive.lag_seconds"),
    ("event_archive_last_run_ts", "archive.last_run_ts"),
    ("event_archive_last_duration_ms", "archive.last_duration_ms"),
    ("event_archive_cycle_duration_ms_count", "archive.cycle_count"),
    ("event_archive_cycle_duration_ms_sum", "archive.cycle_sum_ms"),
    ("retention_lifecycle_cycles_total", "retention.cycles_total"),
    ("retention_lifecycle_cycles_failed_total", "retention.cycles_failed_total"),
    ("retention_lifecycle_events_deleted_total", "retention.events_deleted_total"),
    ("retention_lifecycle_last_run_ts", "retention.last_run_ts"),
    ("retention_lifecycle_last_failure_ts", "retention.last_failure_ts"),
    ("retention_lifecycle_last_duration_ms", "retention.last_duration_ms"),
    ("retention_lifecycle_last_failed_tasks", "retention.last_failed_tasks"),
    ("retention_lifecycle_last_events_deleted", "retention.last_events_deleted"),
    ("retention_lifecycle_cycle_duration_ms_count", "retention.cycle_count"),
    ("retention_lifecycle_cycle_duration_ms_sum", "retention.cycle_sum_ms"),
]
missing = [exposed for exposed, _ in pairs if exposed not in values]
if missing:
    fail("metrics 缺少必需指标：" + ", ".join(missing))


def format_value(value):
    if value.is_integer():
        return str(int(value))
    return format(value, ".12g")


print("metrics.status=ok")
print(f"metrics.source={source}")
for exposed, key in pairs:
    print(f"{key}={format_value(values[exposed])}")
PY
    )"
    printf '%s\n' "${METRICS_OUTPUT}" >>"${PANEL_FILE}"
    ARCHIVE_LAG_SECONDS="$(printf '%s\n' "${METRICS_OUTPUT}" | awk -F= '$1 == "archive.lag_seconds" { print $2 }')"
fi

# ⑤ 巡检判定
FAIL_REASONS=""
if [ "${STATUS_failed}" -gt "${MAX_FAILED_MANIFESTS}" ]; then
    FAIL_REASONS="${FAIL_REASONS}failed manifests ${STATUS_failed} > ${MAX_FAILED_MANIFESTS}; "
fi
if [ "${STALE_ACTIVE}" -gt "${MAX_STALE_MANIFESTS}" ]; then
    FAIL_REASONS="${FAIL_REASONS}stale manifests ${STALE_ACTIVE} > ${MAX_STALE_MANIFESTS} (started_ts older than ${STALE_SECONDS}s); "
fi
if [ -n "${MAX_LAG_SECONDS}" ]; then
    if awk -v value="${ARCHIVE_LAG_SECONDS}" -v limit="${MAX_LAG_SECONDS}" 'BEGIN { exit !(value > limit) }'; then
        FAIL_REASONS="${FAIL_REASONS}archive lag ${ARCHIVE_LAG_SECONDS}s > ${MAX_LAG_SECONDS}s; "
    fi
fi
if [ -n "${MAX_OBJECT_DRIFT_BYTES}" ]; then
    ABS_DELTA="${OBJECT_BYTES_DELTA#-}"
    if [ "${ABS_DELTA}" -gt "${MAX_OBJECT_DRIFT_BYTES}" ]; then
        FAIL_REASONS="${FAIL_REASONS}object bytes delta ${OBJECT_BYTES_DELTA} exceeds ${MAX_OBJECT_DRIFT_BYTES}; "
    fi
fi

if [ -n "${FAIL_REASONS}" ]; then
    emit "checks.status=FAIL"
else
    emit "checks.status=PASS"
fi
emit "checks.failed_manifests=${STATUS_failed}"
emit "checks.stale_manifests=${STALE_ACTIVE}"
emit "checks.object_bytes_delta=${OBJECT_BYTES_DELTA}"

cat "${PANEL_FILE}"
if [ -n "${FAIL_REASONS}" ]; then
    echo "FAIL: ${FAIL_REASONS}" >&2
    exit 1
fi
echo "PASS: archive observation succeeded"
