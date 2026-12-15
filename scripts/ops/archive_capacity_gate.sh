#!/usr/bin/env bash
# ARCH-04 F4/F5 容量门槛度量脚本（只读）。
#
# 用途：在开启归档或决定是否做 `events` RANGE 分区迁移前，冻结口径采集一次
#   1. F4：room_memberships 行数/按 membership 分布/表+索引体积/墓碑候选数
#          （候选谓词与 retention 清理 SQL 完全一致：仅 leave + 超 TTL + 房间无 join + 无近期事件）；
#   2. F5：events（含全部分区）总行数、表/索引/TOAST 体积、各分区估计行数与体积、
#          vacuum/autovacuum 压力、归档 manifest 状态、典型时间线查询的
#          `EXPLAIN (ANALYZE, BUFFERS)` 扫描分区数与耗时；
#   3. 按 200 GiB / 1 亿行阈值输出 f5.gate（BELOW_THRESHOLD / OVER_THRESHOLD）。
#
# 口径（arch04-f4f5-v1）：
#   * 时间统一为毫秒 Unix 时间戳；
#   * F4 cutoff_ms = now_ms - ttl_days * 86400 * 1000；“近期事件”= origin_server_ts >= cutoff_ms；
#   * F5 体积 = 叶子分区（或普通表）pg_total_relation_size 之和，含索引与 TOAST；
#   * F5 字节阈值默认 200 GiB = 200 * 1024^3 字节（214748364800）；
#   * F5 时间线查询固定为：
#       SELECT event_id, event_type, sender, origin_server_ts
#       FROM events WHERE room_id = $1 ORDER BY origin_server_ts DESC LIMIT $2
#
# 用法：
#   bash scripts/ops/archive_capacity_gate.sh --database-url "postgresql://..."
#
# 退出码：0 度量成功（无论门槛结果）；1 采集失败；2 参数或环境错误。
set -euo pipefail

DATABASE_URL_ARG=""
MEMBERSHIP_TTL_DAYS=30
ROOM_ID=""
TIMELINE_LIMIT=50
EVENTS_ROW_THRESHOLD=100000000
EVENTS_BYTES_THRESHOLD=214748364800
USE_ESTIMATE_ROWS=0
EXPLAIN_OUTPUT=""

usage() {
    cat <<'EOF'
用法：bash scripts/ops/archive_capacity_gate.sh [--database-url <url>] [--membership-ttl-days <n>] [--room-id <room_id>] [--timeline-limit <n>] [--events-row-threshold <n>] [--events-bytes-threshold <bytes>] [--estimate-rows] [--explain-output <path>]
EOF
}

EXPLAIN_INPUT_FILE=""
PANEL_FILE=""
cleanup() {
    local status=$?
    if [ -n "${PANEL_FILE}" ]; then
        rm -f "${PANEL_FILE}"
    fi
    if [ -n "${EXPLAIN_INPUT_FILE}" ]; then
        rm -f "${EXPLAIN_INPUT_FILE}"
    fi
    exit "${status}"
}
trap cleanup EXIT

require_int() {
    local name="${1}"
    local value="${2}"
    local min="${3}"
    if ! printf '%s' "${value}" | grep -Eq '^[0-9]+$'; then
        echo "${name} 必须是非负整数：${value}" >&2
        exit 2
    fi
    if [ "${value}" -lt "${min}" ]; then
        echo "${name} 必须 >= ${min}：${value}" >&2
        exit 2
    fi
}

while [ $# -gt 0 ]; do
    case "${1}" in
        --database-url)
            DATABASE_URL_ARG="${2:?--database-url 需要参数}"
            shift 2
            ;;
        --membership-ttl-days)
            MEMBERSHIP_TTL_DAYS="${2:?--membership-ttl-days 需要参数}"
            shift 2
            ;;
        --room-id)
            ROOM_ID="${2:?--room-id 需要参数}"
            shift 2
            ;;
        --timeline-limit)
            TIMELINE_LIMIT="${2:?--timeline-limit 需要参数}"
            shift 2
            ;;
        --events-row-threshold)
            EVENTS_ROW_THRESHOLD="${2:?--events-row-threshold 需要参数}"
            shift 2
            ;;
        --events-bytes-threshold)
            EVENTS_BYTES_THRESHOLD="${2:?--events-bytes-threshold 需要参数}"
            shift 2
            ;;
        --estimate-rows)
            USE_ESTIMATE_ROWS=1
            shift
            ;;
        --explain-output)
            EXPLAIN_OUTPUT="${2:?--explain-output 需要参数}"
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

require_int "--membership-ttl-days" "${MEMBERSHIP_TTL_DAYS}" 1
require_int "--timeline-limit" "${TIMELINE_LIMIT}" 1
require_int "--events-row-threshold" "${EVENTS_ROW_THRESHOLD}" 0
require_int "--events-bytes-threshold" "${EVENTS_BYTES_THRESHOLD}" 0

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

PANEL_FILE="$(mktemp "${TMPDIR:-/tmp}/archive_capacity_gate.XXXXXX")"
EXPLAIN_INPUT_FILE="$(mktemp "${TMPDIR:-/tmp}/archive_capacity_gate_plan.XXXXXX")"

psql_ro() {
    psql "${DATABASE_URL_ARG}" -q -tAX -v ON_ERROR_STOP=1 "$@"
}

sql_scalar() {
    psql_ro -c "BEGIN READ ONLY; ${1}; COMMIT;"
}

emit() {
    printf '%s\n' "${1}" >>"${PANEL_FILE}"
}

emit "metrics.caliber=arch04-f4f5-v1"
emit "metrics.timestamp_ms=$(sql_scalar "SELECT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint")"

SCHEMA_NAME="$(sql_scalar 'SELECT current_schema()')"
if [ -z "${SCHEMA_NAME}" ] || [ "${SCHEMA_NAME}" = "null" ]; then
    echo "无法确定当前 schema（请检查连接串的 search_path）" >&2
    exit 1
fi
emit "schema=${SCHEMA_NAME}"

for required_table in room_memberships events; do
    if [ -z "$(sql_scalar "SELECT coalesce(to_regclass('${required_table}')::text, '')")" ]; then
        echo "缺少数据表：${required_table}（schema=${SCHEMA_NAME}）" >&2
        exit 1
    fi
done

# ① F4：room_memberships 行数 / 分布 / 体积 / 墓碑候选
TTL_MS=$((MEMBERSHIP_TTL_DAYS * 86400 * 1000))
F4_SUMMARY="$(
    psql_ro -F '|' -v ttl_ms="${TTL_MS}" <<'SQL'
BEGIN READ ONLY;
WITH params AS (
    SELECT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint AS now_ms
), cutoff AS (
    SELECT now_ms - :ttl_ms AS cutoff_ts FROM params
), size_targets AS (
    SELECT c.oid
    FROM pg_inherits i
    JOIN pg_class c ON c.oid = i.inhrelid
    WHERE i.inhparent = 'room_memberships'::regclass
    UNION ALL
    SELECT c.oid
    FROM pg_class c
    WHERE c.oid = 'room_memberships'::regclass AND c.relkind = 'r'
)
SELECT
    (SELECT count(*) FROM room_memberships),
    (SELECT count(*) FROM room_memberships WHERE membership = 'leave'),
    (SELECT count(*) FROM room_memberships WHERE membership = 'ban'),
    (
        SELECT count(*)
        FROM room_memberships AS m
        CROSS JOIN cutoff AS c
        WHERE m.membership = 'leave'
          AND m.updated_ts < c.cutoff_ts
          AND NOT EXISTS (
              SELECT 1 FROM room_memberships AS j
              WHERE j.room_id = m.room_id AND j.membership = 'join'
          )
          AND NOT EXISTS (
              SELECT 1 FROM events AS e
              WHERE e.room_id = m.room_id AND e.origin_server_ts >= c.cutoff_ts
          )
    ),
    (SELECT cutoff_ts FROM cutoff),
    (SELECT coalesce(sum(pg_relation_size(oid)), 0) FROM size_targets),
    (SELECT coalesce(sum(pg_indexes_size(oid)), 0) FROM size_targets),
    (SELECT coalesce(sum(pg_total_relation_size(oid)), 0) FROM size_targets);
COMMIT;
SQL
)"
IFS='|' read -r F4_TOTAL_ROWS F4_LEAVE_ROWS F4_BAN_ROWS F4_CANDIDATES F4_CUTOFF_TS \
    F4_HEAP_BYTES F4_INDEX_BYTES F4_TOTAL_BYTES <<<"${F4_SUMMARY}"

emit "f4.memberships.ttl_days=${MEMBERSHIP_TTL_DAYS}"
emit "f4.memberships.cutoff_ts=${F4_CUTOFF_TS}"
emit "f4.memberships.total_rows=${F4_TOTAL_ROWS}"
emit "f4.memberships.leave_rows=${F4_LEAVE_ROWS}"
emit "f4.memberships.ban_rows=${F4_BAN_ROWS}"
emit "f4.memberships.heap_bytes=${F4_HEAP_BYTES}"
emit "f4.memberships.index_bytes=${F4_INDEX_BYTES}"
emit "f4.memberships.total_bytes=${F4_TOTAL_BYTES}"
emit "f4.memberships.tombstone_candidates=${F4_CANDIDATES}"

F4_DISTRIBUTION="$(
    psql_ro -F '|' -c \
        "BEGIN READ ONLY; SELECT membership, count(*) FROM room_memberships GROUP BY membership ORDER BY membership; COMMIT;"
)"
while IFS='|' read -r MEMBERSHIP_NAME MEMBERSHIP_ROWS; do
    if [ -z "${MEMBERSHIP_NAME}" ]; then
        continue
    fi
    SAFE_NAME="$(printf '%s' "${MEMBERSHIP_NAME}" | tr -c 'A-Za-z0-9_' '_')"
    emit "f4.memberships.count.${SAFE_NAME}=${MEMBERSHIP_ROWS}"
done <<<"${F4_DISTRIBUTION}"

RATIOS="$(
    awk -v total="${F4_TOTAL_ROWS}" -v leave="${F4_LEAVE_ROWS}" -v cand="${F4_CANDIDATES}" 'BEGIN {
        if (total > 0) {
            printf "%.2f %.2f", 100 * leave / total, 100 * cand / total
        } else {
            printf "0.00 0.00"
        }
    }'
)"
IFS=' ' read -r F4_LEAVE_RATIO F4_CANDIDATE_RATIO <<<"${RATIOS}"
emit "f4.memberships.leave_ratio_percent=${F4_LEAVE_RATIO}"
emit "f4.memberships.tombstone_candidate_ratio_percent=${F4_CANDIDATE_RATIO}"
if [ "${F4_CANDIDATES}" -gt 0 ]; then
    emit "f4.gate=CLEANUP_CANDIDATES_PRESENT"
else
    emit "f4.gate=NO_TOMBSTONE_CANDIDATES"
fi

# ② F5：events 结构与体积
EVENTS_META="$(
    psql_ro -F '|' -c \
        "BEGIN READ ONLY; SELECT relkind::text, coalesce(pg_get_partkeydef(oid), '') FROM pg_class WHERE oid = 'events'::regclass; COMMIT;"
)"
IFS='|' read -r EVENTS_RELKIND EVENTS_PARTKEY <<<"${EVENTS_META}"
emit "f5.events.relkind=${EVENTS_RELKIND}"
emit "f5.events.partition_key=${EVENTS_PARTKEY:-none}"

EVENTS_SIZE="$(
    psql_ro -F '|' <<'SQL'
BEGIN READ ONLY;
WITH size_targets AS (
    SELECT c.oid
    FROM pg_inherits i
    JOIN pg_class c ON c.oid = i.inhrelid
    WHERE i.inhparent = 'events'::regclass
    UNION ALL
    SELECT c.oid
    FROM pg_class c
    WHERE c.oid = 'events'::regclass AND c.relkind = 'r'
)
SELECT
    (SELECT count(*) FROM pg_inherits WHERE inhparent = 'events'::regclass),
    (SELECT coalesce(sum(pg_relation_size(oid)), 0) FROM size_targets),
    (SELECT coalesce(sum(pg_indexes_size(oid)), 0) FROM size_targets),
    (SELECT coalesce(sum(pg_total_relation_size(oid)), 0) FROM size_targets),
    (SELECT coalesce(sum(GREATEST(c.reltuples, 0)::bigint), 0)
     FROM size_targets t JOIN pg_class c ON c.oid = t.oid),
    (SELECT count(*) FROM pg_index WHERE indrelid = 'events'::regclass);
COMMIT;
SQL
)"
IFS='|' read -r EVENTS_PARTITION_COUNT EVENTS_HEAP_BYTES EVENTS_INDEX_BYTES EVENTS_TOTAL_BYTES \
    EVENTS_ESTIMATED_ROWS EVENTS_INDEX_COUNT <<<"${EVENTS_SIZE}"

emit "f5.events.partition_count=${EVENTS_PARTITION_COUNT}"
emit "f5.events.heap_bytes=${EVENTS_HEAP_BYTES}"
emit "f5.events.index_bytes=${EVENTS_INDEX_BYTES}"
emit "f5.events.total_bytes=${EVENTS_TOTAL_BYTES}"
emit "f5.events.index_count=${EVENTS_INDEX_COUNT}"
emit "f5.events.estimated_rows=${EVENTS_ESTIMATED_ROWS}"

if [ "${USE_ESTIMATE_ROWS}" -eq 1 ]; then
    EVENTS_ROWS="${EVENTS_ESTIMATED_ROWS}"
    emit "f5.events.rows_source=estimate"
else
    EVENTS_ROWS="$(sql_scalar 'SELECT count(*) FROM events')"
    emit "f5.events.rows_source=exact"
fi
emit "f5.events.rows=${EVENTS_ROWS}"

if [ "${EVENTS_RELKIND}" = "p" ]; then
    PARTITION_META="$(
        psql_ro -F '|' -c \
            "BEGIN READ ONLY; SELECT c.relname, GREATEST(c.reltuples, 0)::bigint, pg_total_relation_size(c.oid) FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid WHERE i.inhparent = 'events'::regclass ORDER BY c.relname; COMMIT;"
    )"
    PARTITION_NAMES=""
    while IFS='|' read -r PART_NAME PART_EST_ROWS PART_BYTES; do
        if [ -z "${PART_NAME}" ]; then
            continue
        fi
        PARTITION_NAMES="${PARTITION_NAMES}${PART_NAME}"$'\n'
        emit "f5.events.partition.${PART_NAME}.rows_estimate=${PART_EST_ROWS}"
        emit "f5.events.partition.${PART_NAME}.total_bytes=${PART_BYTES}"
    done <<<"${PARTITION_META}"
else
    PARTITION_NAMES="events"$'\n'
fi

# ③ F5：vacuum / autovacuum 压力
VACUUM_SUMMARY="$(
    psql_ro -F '|' <<'SQL'
BEGIN READ ONLY;
WITH targets AS (
    SELECT inhrelid AS relid FROM pg_inherits WHERE inhparent = 'events'::regclass
    UNION ALL
    SELECT 'events'::regclass::oid
)
SELECT
    coalesce(sum(s.n_live_tup), 0),
    coalesce(sum(s.n_dead_tup), 0),
    coalesce(sum(s.n_mod_since_analyze), 0),
    coalesce(sum(s.seq_scan), 0),
    coalesce(sum(s.idx_scan), 0),
    coalesce(sum(s.autovacuum_count), 0),
    coalesce(sum(s.vacuum_count), 0),
    coalesce(sum(s.analyze_count), 0),
    coalesce(max(extract(epoch FROM s.last_autovacuum)), 0)::bigint,
    coalesce(max(extract(epoch FROM s.last_vacuum)), 0)::bigint,
    coalesce(max(extract(epoch FROM s.last_analyze)), 0)::bigint
FROM pg_stat_user_tables AS s
JOIN targets t ON t.relid = s.relid;
COMMIT;
SQL
)"
IFS='|' read -r VAC_LIVE_TUP VAC_DEAD_TUP VAC_MOD_SINCE_ANALYZE VAC_SEQ_SCAN VAC_IDX_SCAN \
    VAC_AUTOVACUUM_COUNT VAC_VACUUM_COUNT VAC_ANALYZE_COUNT VAC_LAST_AUTOVACUUM_EPOCH \
    VAC_LAST_VACUUM_EPOCH VAC_LAST_ANALYZE_EPOCH <<<"${VACUUM_SUMMARY}"
emit "f5.vacuum.n_live_tup=${VAC_LIVE_TUP}"
emit "f5.vacuum.n_dead_tup=${VAC_DEAD_TUP}"
emit "f5.vacuum.n_mod_since_analyze=${VAC_MOD_SINCE_ANALYZE}"
emit "f5.vacuum.seq_scan=${VAC_SEQ_SCAN}"
emit "f5.vacuum.idx_scan=${VAC_IDX_SCAN}"
emit "f5.vacuum.autovacuum_count=${VAC_AUTOVACUUM_COUNT}"
emit "f5.vacuum.vacuum_count=${VAC_VACUUM_COUNT}"
emit "f5.vacuum.analyze_count=${VAC_ANALYZE_COUNT}"
emit "f5.vacuum.last_autovacuum_epoch=${VAC_LAST_AUTOVACUUM_EPOCH}"
emit "f5.vacuum.last_vacuum_epoch=${VAC_LAST_VACUUM_EPOCH}"
emit "f5.vacuum.last_analyze_epoch=${VAC_LAST_ANALYZE_EPOCH}"

# ④ F5：归档 manifest 状态（表不存在时显式跳过）
if [ -z "$(sql_scalar "SELECT coalesce(to_regclass('event_archive_manifests')::text, '')")" ]; then
    emit "f5.manifests.status=absent"
else
    MANIFEST_GROUPS="$(
        psql_ro -F '|' -c \
            "BEGIN READ ONLY; SELECT status, count(*) FROM event_archive_manifests GROUP BY status ORDER BY status; COMMIT;"
    )"
    MANIFEST_TOTAL=0
    while IFS='|' read -r MANIFEST_STATUS MANIFEST_ROWS; do
        if [ -z "${MANIFEST_STATUS}" ]; then
            continue
        fi
        MANIFEST_TOTAL=$((MANIFEST_TOTAL + MANIFEST_ROWS))
        emit "f5.manifests.count.${MANIFEST_STATUS}=${MANIFEST_ROWS}"
    done <<<"${MANIFEST_GROUPS}"
    emit "f5.manifests.total=${MANIFEST_TOTAL}"
fi

# ⑤ F5：典型时间线查询 EXPLAIN (ANALYZE, BUFFERS)
if [ -z "${ROOM_ID}" ]; then
    NOW_MS="$(sql_scalar "SELECT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint")"
    RECENT_CUTOFF_MS=$((NOW_MS - 30 * 86400 * 1000))
    ROOM_ID="$(
        psql_ro -c \
            "BEGIN READ ONLY; SELECT room_id FROM events WHERE origin_server_ts >= ${RECENT_CUTOFF_MS} GROUP BY room_id ORDER BY count(*) DESC, min(origin_server_ts) DESC LIMIT 1; COMMIT;"
    )"
    if [ -z "${ROOM_ID}" ]; then
        ROOM_ID="$(sql_scalar 'SELECT room_id FROM events LIMIT 1')"
    fi
    emit "f5.timeline.room_selection=most_active_30d"
else
    emit "f5.timeline.room_selection=explicit"
fi
emit "f5.timeline.limit=${TIMELINE_LIMIT}"

if [ -z "${ROOM_ID}" ]; then
    emit "f5.timeline.status=skipped_no_events"
    emit "f5.timeline.scanned_partitions=0"
else
    emit "f5.timeline.status=measured"
    emit "f5.timeline.room_id=${ROOM_ID}"
    psql_ro -v room_id="${ROOM_ID}" -v timeline_limit="${TIMELINE_LIMIT}" \
        >"${EXPLAIN_INPUT_FILE}" <<'SQL'
BEGIN READ ONLY;
EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
SELECT event_id, event_type, sender, origin_server_ts
FROM events
WHERE room_id = :'room_id'
ORDER BY origin_server_ts DESC
LIMIT :timeline_limit;
COMMIT;
SQL
    if [ -n "${EXPLAIN_OUTPUT}" ]; then
        cp "${EXPLAIN_INPUT_FILE}" "${EXPLAIN_OUTPUT}"
        emit "f5.timeline.explain_output=${EXPLAIN_OUTPUT}"
    fi
    TIMELINE_STATS="$(
        PARTITION_NAMES="${PARTITION_NAMES}" PLAN_FILE="${EXPLAIN_INPUT_FILE}" python3 - <<'PY'
import json
import os
import sys

plan_file = os.environ["PLAN_FILE"]
partition_names = {name.strip() for name in os.environ.get("PARTITION_NAMES", "").splitlines() if name.strip()}
try:
    with open(plan_file, "r", encoding="utf-8") as handle:
        data = json.load(handle)
except Exception as error:  # noqa: BLE001 - operator-facing measurement error
    sys.stderr.write(f"解析 EXPLAIN JSON 失败：{error}\n")
    sys.exit(1)

if not isinstance(data, list) or not data:
    sys.stderr.write("EXPLAIN JSON 为空\n")
    sys.exit(1)

entry = data[0]
root = entry.get("Plan", {})
scan_relations = set()
shared_hit = 0
shared_read = 0
temp_written = 0


def walk(node):
    global shared_hit, shared_read, temp_written
    if not isinstance(node, dict):
        return
    relation = node.get("Relation Name")
    if relation:
        scan_relations.add(relation)
    for key in ("Shared Hit Blocks", "Shared Read Blocks", "Temp Written Blocks"):
        value = node.get(key)
        if isinstance(value, (int, float)):
            if key == "Shared Hit Blocks":
                shared_hit += int(value)
            elif key == "Shared Read Blocks":
                shared_read += int(value)
            else:
                temp_written += int(value)
    for child in node.get("Plans", []) or []:
        walk(child)


walk(root)


def fmt(value):
    if value is None:
        return "0"
    if isinstance(value, float) and value.is_integer():
        return str(int(value))
    return format(value, ".6g")


print(f"f5.timeline.planning_ms={fmt(entry.get('Planning Time'))}")
print(f"f5.timeline.execution_ms={fmt(entry.get('Execution Time'))}")
print(f"f5.timeline.scanned_partitions={len(scan_relations & partition_names)}")
print(f"f5.timeline.shared_hit_blocks={shared_hit}")
print(f"f5.timeline.shared_read_blocks={shared_read}")
print(f"f5.timeline.temp_written_blocks={temp_written}")
PY
    )" || {
        echo "解析时间线查询 EXPLAIN 结果失败" >&2
        exit 1
    }
    printf '%s\n' "${TIMELINE_STATS}" >>"${PANEL_FILE}"
fi

# ⑥ F5：门槛判定（按冻结口径 200 GiB / 1 亿行，可参数覆盖）
emit "f5.events.row_threshold=${EVENTS_ROW_THRESHOLD}"
emit "f5.events.bytes_threshold=${EVENTS_BYTES_THRESHOLD}"
if [ "${EVENTS_ROWS}" -ge "${EVENTS_ROW_THRESHOLD}" ] || [ "${EVENTS_TOTAL_BYTES}" -ge "${EVENTS_BYTES_THRESHOLD}" ]; then
    emit "f5.gate=OVER_THRESHOLD"
else
    emit "f5.gate=BELOW_THRESHOLD"
fi

cat "${PANEL_FILE}"
echo "OK: archive capacity gate measured"
