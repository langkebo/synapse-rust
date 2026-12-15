#!/usr/bin/env bash
# ARCH-04 F2：将单房间事件冷归档回灌到目标库的 `events` 表。
#
# 只处理一条已导出/已删除的 manifest，默认目标 schema 由连接的 search_path 决定
# （通常为 public）。脚本提供强前置校验、外键/引用预检、事务内幂等导入、
# event_search 派生核对与失败回滚，不创建房间、不触碰其他房间数据。
#
# 用法：
#   bash scripts/ops/archive_restore_into_public.sh \
#     --local-dir ./data/event-archive \
#     --manifest-id 123 \
#     --confirm-room '!room:example.com' \
#     --database-url "postgresql://synapse:synapse@127.0.0.1:55432/synapse"
#
# 可选参数：
#   --allow-dangling-redaction  允许 redacted_by/redacts 指向缺失事件；
#                               redacted_by 会置空并留日志，默认中止
#   --stage-schema <name>       临时 staging schema（默认 archive_restore_public_<pid>）
#   --keep-stage-schema         成功后保留 staging schema 供排查
#
# 执行前必须已按 docs/runbook/DB_RESTORE_DRILL.md §2 核验最近备份可读。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/archive_restore_common.sh
source "${SCRIPT_DIR}/lib/archive_restore_common.sh"

BACKEND="local"
LOCAL_DIR=""
MANIFEST_ID=""
CONFIRM_ROOM=""
DATABASE_URL_ARG=""
ALLOW_DANGLING_REDACTION=0
STAGE_SCHEMA=""
KEEP_STAGE_SCHEMA=0
S3_BUCKET=""
S3_PREFIX=""
S3_ENDPOINT=""
S3_REGION="us-east-1"
S3_FORCE_PATH_STYLE=0
REBUILD_BATCH_SIZE=1000

usage() {
    cat <<'EOF'
用法：bash scripts/ops/archive_restore_into_public.sh (--local-dir <dir> | --backend s3 --s3-bucket <bucket> [--s3-prefix <prefix>] [--s3-endpoint <url>] [--s3-region <region>] [--s3-force-path-style]) --manifest-id <id> --confirm-room <room_id> --database-url <url> [--allow-dangling-redaction] [--stage-schema <name>] [--keep-stage-schema]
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
        --confirm-room)
            CONFIRM_ROOM="${2:?--confirm-room 需要参数}"
            shift 2
            ;;
        --database-url)
            DATABASE_URL_ARG="${2:?--database-url 需要参数}"
            shift 2
            ;;
        --allow-dangling-redaction)
            ALLOW_DANGLING_REDACTION=1
            shift
            ;;
        --stage-schema)
            STAGE_SCHEMA="${2:?--stage-schema 需要参数}"
            shift 2
            ;;
        --keep-stage-schema)
            KEEP_STAGE_SCHEMA=1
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
if [ -z "${CONFIRM_ROOM}" ]; then
    echo "缺少 --confirm-room（必须与 manifest 的 room_id 完全一致）" >&2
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
require_sha256_tool

if [ -z "${STAGE_SCHEMA}" ]; then
    STAGE_SCHEMA="archive_restore_public_$$"
fi
if ! printf '%s' "${STAGE_SCHEMA}" | grep -Eq '^[a-z_][a-z0-9_]*$'; then
    echo "--stage-schema 只允许小写字母、数字与下划线：${STAGE_SCHEMA}" >&2
    exit 2
fi

START_TS="$(date +%s)"
WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/archive_restore_public.XXXXXX")"
STAGE_TOUCHED=0

cleanup() {
    local status=$?
    if [ "${STAGE_TOUCHED}" -eq 1 ] && [ "${KEEP_STAGE_SCHEMA}" -eq 0 ]; then
        psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -c "DROP SCHEMA IF EXISTS ${STAGE_SCHEMA} CASCADE" >/dev/null 2>&1 || true
    fi
    rm -rf "${WORK_DIR}"
    exit "${status}"
}
trap cleanup EXIT

# ⓪ staging schema 不得预先存在，避免误删同名 schema
EXISTING_STAGE="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -v stage_schema="${STAGE_SCHEMA}" <<'SQL'
SELECT count(*) FROM pg_namespace WHERE nspname = :'stage_schema';
SQL
)"
if [ "${EXISTING_STAGE}" != "0" ]; then
    echo "staging schema 已存在：${STAGE_SCHEMA}（请换名或先清理）" >&2
    exit 2
fi

# ① 读取 manifest 并锁定目标房间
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
if [ "${CONFIRM_ROOM}" != "${ROOM_ID}" ]; then
    echo "--confirm-room 与 manifest room_id 不一致：confirm=${CONFIRM_ROOM} manifest=${ROOM_ID}" >&2
    exit 2
fi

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

# ④ 建立 staging：归档行逐行入库并做类型/主键约束校验（此时仍未写目标库）
NDJSON_SQL="${NDJSON_PATH//\'/\'\'}"
STAGE_SQL="${WORK_DIR}/stage.sql"
cat >"${STAGE_SQL}" <<SQL
CREATE SCHEMA ${STAGE_SCHEMA};
CREATE TABLE ${STAGE_SCHEMA}.archive_lines (line JSONB NOT NULL);
CREATE TABLE ${STAGE_SCHEMA}.events (
    event_id TEXT PRIMARY KEY,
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
    redacts TEXT,
    redacted_by_missing BOOLEAN NOT NULL DEFAULT FALSE,
    search_rebuilt BOOLEAN NOT NULL DEFAULT FALSE
);
\copy ${STAGE_SCHEMA}.archive_lines(line) FROM '${NDJSON_SQL}'
INSERT INTO ${STAGE_SCHEMA}.events (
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
FROM ${STAGE_SCHEMA}.archive_lines;
SQL

STAGE_TOUCHED=1
if ! psql "${DATABASE_URL_ARG}" -v ON_ERROR_STOP=1 -f "${STAGE_SQL}" >/dev/null; then
    echo "归档 NDJSON 结构校验失败：字段缺失/类型错误或 event_id 重复" >&2
    exit 1
fi

STAGE_STATS="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -F '|' -v room_id="${ROOM_ID}" <<SQL
SELECT count(*),
       count(*) FILTER (WHERE room_id IS DISTINCT FROM :'room_id'),
       count(DISTINCT event_id),
       coalesce(min(origin_server_ts), 0),
       coalesce(max(origin_server_ts), 0)
FROM ${STAGE_SCHEMA}.events;
SQL
)"
IFS='|' read -r STAGE_TOTAL STAGE_OTHER_ROOM STAGE_DISTINCT STAGE_TS_MIN STAGE_TS_MAX <<<"${STAGE_STATS}"
if [ "${STAGE_TOTAL}" != "${ROW_COUNT}" ] || [ "${STAGE_DISTINCT}" != "${ROW_COUNT}" ]; then
    echo "归档行数不一致：manifest=${ROW_COUNT} staged=${STAGE_TOTAL} distinct=${STAGE_DISTINCT}" >&2
    exit 1
fi
if [ "${STAGE_OTHER_ROOM}" != "0" ]; then
    echo "归档对象包含非目标房间事件：other_room_rows=${STAGE_OTHER_ROOM}（拒绝跨房间回灌）" >&2
    exit 1
fi

# ⑤ 目标库 schema 与强前置检查
TARGET_SCHEMA="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 <<'SQL'
SELECT current_schema();
SQL
)"
MISSING_TABLES="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 <<'SQL'
SELECT string_agg(t.name, ',' ORDER BY t.name)
FROM (VALUES ('events'), ('event_search'), ('rooms'), ('event_archive_manifests')) AS t(name)
WHERE to_regclass(t.name) IS NULL;
SQL
)"
if [ -n "${TARGET_SCHEMA}" ] && [ -n "${MISSING_TABLES}" ]; then
    echo "目标 schema=${TARGET_SCHEMA} 缺少表：${MISSING_TABLES}（请设置正确的 search_path/PGOPTIONS）" >&2
    exit 1
fi
if [ -z "${TARGET_SCHEMA}" ] || [ -n "${MISSING_TABLES}" ]; then
    echo "无法解析目标 schema 或缺少归档相关表（search_path=${PGOPTIONS:-default}）" >&2
    exit 1
fi

ROOM_EXISTS="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -v room_id="${ROOM_ID}" <<'SQL'
SELECT count(*) FROM rooms WHERE room_id = :'room_id';
SQL
)"
if [ "${ROOM_EXISTS}" != "1" ]; then
    echo "目标库 rooms 中不存在房间 ${ROOM_ID}；本脚本只回灌已存在房间的历史事件，不创建房间" >&2
    exit 1
fi

COLLISION_COUNT="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -v room_id="${ROOM_ID}" <<SQL
SELECT count(*)
FROM ${STAGE_SCHEMA}.events s
JOIN events e ON e.event_id = s.event_id
WHERE e.room_id <> :'room_id';
SQL
)"
if [ "${COLLISION_COUNT}" != "0" ]; then
    echo "event_id 与目标库其他房间冲突：${COLLISION_COUNT} 行" >&2
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -v room_id="${ROOM_ID}" -F '|' <<SQL | sed 's/^/  /' >&2
SELECT s.event_id, e.room_id
FROM ${STAGE_SCHEMA}.events s
JOIN events e ON e.event_id = s.event_id
WHERE e.room_id <> :'room_id'
ORDER BY s.event_id
LIMIT 20;
SQL
    exit 1
fi

DANGLING_BY="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 <<SQL
SELECT count(*)
FROM ${STAGE_SCHEMA}.events s
WHERE s.redacted_by IS NOT NULL
  AND NOT EXISTS (SELECT 1 FROM events e WHERE e.event_id = s.redacted_by)
  AND NOT EXISTS (SELECT 1 FROM ${STAGE_SCHEMA}.events b WHERE b.event_id = s.redacted_by);
SQL
)"
DANGLING_REDACTIONS="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 <<SQL
SELECT count(*)
FROM ${STAGE_SCHEMA}.events s
WHERE s.redacts IS NOT NULL
  AND NOT EXISTS (SELECT 1 FROM events e WHERE e.event_id = s.redacts)
  AND NOT EXISTS (SELECT 1 FROM ${STAGE_SCHEMA}.events b WHERE b.event_id = s.redacts);
SQL
)"
if [ "${DANGLING_BY}" != "0" ] || [ "${DANGLING_REDACTIONS}" != "0" ]; then
    echo "引用预检发现悬空：redacted_by=${DANGLING_BY} redacts=${DANGLING_REDACTIONS}" >&2
    if [ "${DANGLING_BY}" != "0" ]; then
        echo "悬空的 redacted_by：" >&2
        psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -F '|' <<SQL | sed 's/^/  /' >&2
SELECT s.event_id, s.redacted_by
FROM ${STAGE_SCHEMA}.events s
WHERE s.redacted_by IS NOT NULL
  AND NOT EXISTS (SELECT 1 FROM events e WHERE e.event_id = s.redacted_by)
  AND NOT EXISTS (SELECT 1 FROM ${STAGE_SCHEMA}.events b WHERE b.event_id = s.redacted_by)
ORDER BY s.event_id
LIMIT 20;
SQL
    fi
    if [ "${DANGLING_REDACTIONS}" != "0" ]; then
        echo "悬空的 redacts：" >&2
        psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -F '|' <<SQL | sed 's/^/  /' >&2
SELECT s.event_id, s.redacts
FROM ${STAGE_SCHEMA}.events s
WHERE s.redacts IS NOT NULL
  AND NOT EXISTS (SELECT 1 FROM events e WHERE e.event_id = s.redacts)
  AND NOT EXISTS (SELECT 1 FROM ${STAGE_SCHEMA}.events b WHERE b.event_id = s.redacts)
ORDER BY s.event_id
LIMIT 20;
SQL
    fi
    if [ "${ALLOW_DANGLING_REDACTION}" -ne 1 ]; then
        echo "请先回灌被引用的 manifest 事件；或显式传 --allow-dangling-redaction（redacted_by 置空并留日志）" >&2
        exit 1
    fi
    if [ "${DANGLING_BY}" != "0" ]; then
        UPDATED_MISSING_BY="$(
            psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 <<SQL
WITH updated AS (
    UPDATE ${STAGE_SCHEMA}.events s
    SET redacted_by_missing = TRUE,
        redacted_by = NULL
    WHERE s.redacted_by IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM events e WHERE e.event_id = s.redacted_by)
      AND NOT EXISTS (SELECT 1 FROM ${STAGE_SCHEMA}.events b WHERE b.event_id = s.redacted_by)
    RETURNING 1
)
SELECT count(*) FROM updated;
SQL
        )"
        echo "已按 --allow-dangling-redaction 置空 ${UPDATED_MISSING_BY} 行悬空 redacted_by" >&2
    fi
    echo "已按 --allow-dangling-redaction 放行 ${DANGLING_REDACTIONS} 行悬空 redacts（保留原值）" >&2
fi

TRIGGER_ENABLED="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 <<'SQL'
SELECT CASE
    WHEN EXISTS (
        SELECT 1
        FROM pg_trigger t
        WHERE t.tgrelid = 'events'::regclass
          AND t.tgname = 'trg_event_search_insert'
          AND NOT t.tgisinternal
          AND t.tgenabled IN ('O', 'A')
    ) THEN 1 ELSE 0 END;
SQL
)"

# ⑥ 事务内幂等导入（advisory lock + ON CONFLICT DO NOTHING），失败自动回滚
IMPORT_SQL="${WORK_DIR}/restore.sql"
cat >"${IMPORT_SQL}" <<SQL
SELECT CASE
    WHEN pg_try_advisory_xact_lock(hashtext('archive_restore_into_public:' || :'room_id')) THEN 'true'
    ELSE 'false'
END AS got_lock \gset
\if :got_lock
\else
\warn 同一房间已有回灌在执行（advisory lock 未获取）
DO \$\$ BEGIN RAISE EXCEPTION 'another archive restore is running for this room'; END \$\$;
\endif

WITH inserted AS (
    INSERT INTO events (
        event_id, room_id, sender, event_type, content, origin_server_ts,
        state_key, is_redacted, redacted_at, redacted_by, unsigned, redacts
    )
    SELECT
        event_id, room_id, sender, event_type, content, origin_server_ts,
        state_key, COALESCE(is_redacted, FALSE), redacted_at, redacted_by, unsigned, redacts
    FROM ${STAGE_SCHEMA}.events
    ON CONFLICT (event_id) DO NOTHING
    RETURNING 1
)
SELECT count(*) AS inserted_count FROM inserted \gset
SQL

if [ "${TRIGGER_ENABLED}" = "1" ]; then
    cat >>"${IMPORT_SQL}" <<SQL

WITH expected AS (
    SELECT e.event_id, src.field
    FROM ${STAGE_SCHEMA}.events s
    JOIN events e ON e.event_id = s.event_id
    CROSS JOIN LATERAL (VALUES
        ('content.body', e.content->>'body'),
        ('content.topic', e.content->>'topic'),
        ('content.name', e.content->>'name')
    ) AS src(field, value)
    WHERE e.event_type IN ('m.room.message', 'm.room.name', 'm.room.topic')
      AND NOT COALESCE(e.is_redacted, FALSE)
      AND COALESCE(e.stream_ordering, 0) > 0
      AND src.value IS NOT NULL
      AND btrim(src.value) <> ''
)
SELECT count(*) AS expected_search FROM expected \gset
SELECT count(*) AS actual_search
FROM event_search es
JOIN ${STAGE_SCHEMA}.events s ON s.event_id = es.event_id \gset
SELECT (:'expected_search'::bigint = :'actual_search'::bigint) AS search_ok \gset
\if :search_ok
\else
\warn event_search 触发器核对失败：expected=:expected_search actual=:actual_search
DO \$\$ BEGIN RAISE EXCEPTION 'event_search trigger verification failed'; END \$\$;
\endif
SQL
fi

cat >>"${IMPORT_SQL}" <<'SQL'
SELECT :'inserted_count'::bigint;
SQL

IMPORT_OUTPUT=""
if ! IMPORT_OUTPUT="$(psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 --single-transaction -v room_id="${ROOM_ID}" -f "${IMPORT_SQL}")"; then
    if [ -n "${IMPORT_OUTPUT}" ]; then
        printf '%s\n' "${IMPORT_OUTPUT}" >&2
    fi
    echo "回灌失败：事务已回滚，目标库 events 未写入任何行" >&2
    exit 1
fi
INSERTED_COUNT="$(printf '%s\n' "${IMPORT_OUTPUT}" | tail -n 1 | tr -d '[:space:]')"
if ! printf '%s' "${INSERTED_COUNT}" | grep -Eq '^[0-9]+$'; then
    echo "回灌结果异常：无法解析 inserted_count（output=${IMPORT_OUTPUT}）" >&2
    exit 1
fi
SKIPPED_CONFLICTS=$((ROW_COUNT - INSERTED_COUNT))

# ⑦ 触发器被禁用/缺失时，后置分批重建 event_search（幂等、每批独立事务）
if [ "${TRIGGER_ENABLED}" = "1" ]; then
    DERIVED_ACTION="trigger"
else
    DERIVED_ACTION="rebuild(trigger_disabled)"
    REBUILD_REMAINING="$(
        psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 <<SQL
SELECT count(*) FROM ${STAGE_SCHEMA}.events WHERE NOT search_rebuilt;
SQL
    )"
    while [ "${REBUILD_REMAINING}" -gt 0 ]; do
        if ! psql "${DATABASE_URL_ARG}" -q -tAX -v ON_ERROR_STOP=1 <<SQL; then
BEGIN;
DELETE FROM event_search es
USING (
    SELECT event_id
    FROM ${STAGE_SCHEMA}.events
    WHERE NOT search_rebuilt
    ORDER BY event_id
    LIMIT ${REBUILD_BATCH_SIZE}
) b
WHERE es.event_id = b.event_id;

INSERT INTO event_search (event_id, room_id, key, vector, stream_ordering, origin_server_ts)
SELECT e.event_id,
       e.room_id,
       src.field,
       to_tsvector('english', src.value),
       COALESCE(e.stream_ordering, 0),
       COALESCE(e.origin_server_ts, 0)
FROM (
    SELECT event_id
    FROM ${STAGE_SCHEMA}.events
    WHERE NOT search_rebuilt
    ORDER BY event_id
    LIMIT ${REBUILD_BATCH_SIZE}
) b
JOIN events e ON e.event_id = b.event_id
CROSS JOIN LATERAL (VALUES
    ('content.body', e.content->>'body'),
    ('content.topic', e.content->>'topic'),
    ('content.name', e.content->>'name')
) AS src(field, value)
WHERE e.event_type IN ('m.room.message', 'm.room.name', 'm.room.topic')
  AND NOT COALESCE(e.is_redacted, FALSE)
  AND COALESCE(e.stream_ordering, 0) > 0
  AND src.value IS NOT NULL
  AND btrim(src.value) <> ''
ON CONFLICT (event_id, key) DO NOTHING;

UPDATE ${STAGE_SCHEMA}.events
SET search_rebuilt = TRUE
WHERE event_id IN (
    SELECT event_id
    FROM ${STAGE_SCHEMA}.events
    WHERE NOT search_rebuilt
    ORDER BY event_id
    LIMIT ${REBUILD_BATCH_SIZE}
);
COMMIT;
SQL
            echo "event_search 重建失败（触发器被禁用）；已回灌的 events 保留，修复后可幂等重跑" >&2
            exit 1
        fi
        NEW_REMAINING="$(
            psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 <<SQL
SELECT count(*) FROM ${STAGE_SCHEMA}.events WHERE NOT search_rebuilt;
SQL
        )"
        if [ "${NEW_REMAINING}" -ge "${REBUILD_REMAINING}" ]; then
            echo "event_search 重建未取得进展：remaining=${NEW_REMAINING}" >&2
            exit 1
        fi
        REBUILD_REMAINING="${NEW_REMAINING}"
    done
fi

# ⑧ 回灌后核对：行数/时间范围、event_search、全文检索样例、外键孤儿
VERIFY_STATS="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -F '|' -v room_id="${ROOM_ID}" <<SQL
WITH restored AS (
    SELECT e.event_id, e.origin_server_ts, e.event_type
    FROM events e
    JOIN ${STAGE_SCHEMA}.events s ON s.event_id = e.event_id
    WHERE e.room_id = :'room_id'
), bounds AS (
    SELECT coalesce(min(origin_server_ts), 0) AS ts_min,
           coalesce(max(origin_server_ts), 0) AS ts_max
    FROM restored
)
SELECT
    (SELECT count(*) FROM restored),
    (SELECT ts_min FROM bounds),
    (SELECT ts_max FROM bounds),
    (SELECT count(DISTINCT event_type) FROM restored),
    (SELECT count(*)
     FROM events e, bounds b
     WHERE e.room_id = :'room_id'
       AND e.origin_server_ts BETWEEN b.ts_min AND b.ts_max),
    (SELECT count(*) FROM events WHERE room_id = :'room_id');
SQL
)"
IFS='|' read -r RESTORED_TOTAL VERIFY_TS_MIN VERIFY_TS_MAX RESTORED_EVENT_TYPES ROOM_TS_RANGE_ROWS ROOM_ROWS_AFTER <<<"${VERIFY_STATS}"
if [ "${RESTORED_TOTAL}" != "${ROW_COUNT}" ]; then
    echo "回灌后行数核对失败：restored=${RESTORED_TOTAL} manifest=${ROW_COUNT}" >&2
    exit 1
fi

SEARCH_COUNTS="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -F '|' <<SQL
WITH expected AS (
    SELECT e.event_id, src.field
    FROM ${STAGE_SCHEMA}.events s
    JOIN events e ON e.event_id = s.event_id
    CROSS JOIN LATERAL (VALUES
        ('content.body', e.content->>'body'),
        ('content.topic', e.content->>'topic'),
        ('content.name', e.content->>'name')
    ) AS src(field, value)
    WHERE e.event_type IN ('m.room.message', 'm.room.name', 'm.room.topic')
      AND NOT COALESCE(e.is_redacted, FALSE)
      AND COALESCE(e.stream_ordering, 0) > 0
      AND src.value IS NOT NULL
      AND btrim(src.value) <> ''
)
SELECT
    (SELECT count(*) FROM expected),
    (SELECT count(*)
     FROM event_search es
     JOIN ${STAGE_SCHEMA}.events s ON s.event_id = es.event_id);
SQL
)"
IFS='|' read -r EXPECTED_SEARCH ACTUAL_SEARCH <<<"${SEARCH_COUNTS}"
if [ "${EXPECTED_SEARCH}" != "${ACTUAL_SEARCH}" ]; then
    echo "event_search 核对失败：expected=${EXPECTED_SEARCH} actual=${ACTUAL_SEARCH}" >&2
    exit 1
fi

SAMPLE_LEXEME="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 <<SQL
SELECT lexeme
FROM (
    SELECT unnest(tsvector_to_array(to_tsvector('english', src.value))) AS lexeme
    FROM ${STAGE_SCHEMA}.events s
    JOIN events e ON e.event_id = s.event_id
    CROSS JOIN LATERAL (VALUES
        (e.content->>'body'),
        (e.content->>'topic'),
        (e.content->>'name')
    ) AS src(value)
    WHERE e.event_type IN ('m.room.message', 'm.room.name', 'm.room.topic')
      AND NOT COALESCE(e.is_redacted, FALSE)
      AND COALESCE(e.stream_ordering, 0) > 0
      AND src.value IS NOT NULL
      AND btrim(src.value) <> ''
) tokens
WHERE lexeme IS NOT NULL AND lexeme <> ''
LIMIT 1;
SQL
)"
if [ -z "${SAMPLE_LEXEME}" ]; then
    SEARCH_SAMPLE="skipped(no-searchable-text)"
    SAMPLE_HITS="0"
else
    SAMPLE_HITS="$(
        psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 -v lexeme="${SAMPLE_LEXEME}" <<SQL
SELECT count(*)
FROM event_search es
JOIN ${STAGE_SCHEMA}.events s ON s.event_id = es.event_id
WHERE es.vector @@ plainto_tsquery('english', :'lexeme');
SQL
    )"
    if [ "${SAMPLE_HITS}" -lt 1 ]; then
        echo "全文检索样例核对失败：lexeme=${SAMPLE_LEXEME} hits=${SAMPLE_HITS}" >&2
        exit 1
    fi
    SEARCH_SAMPLE="hit(${SAMPLE_LEXEME})"
fi

FK_ORPHANS="$(
    psql "${DATABASE_URL_ARG}" -tAX -v ON_ERROR_STOP=1 <<SQL
SELECT
    (SELECT count(*)
     FROM events e
     JOIN ${STAGE_SCHEMA}.events s ON s.event_id = e.event_id
     WHERE e.redacted_by IS NOT NULL
       AND NOT EXISTS (SELECT 1 FROM events r WHERE r.event_id = e.redacted_by))
  + (SELECT count(*)
     FROM event_search es
     JOIN ${STAGE_SCHEMA}.events s ON s.event_id = es.event_id
     WHERE NOT EXISTS (SELECT 1 FROM events e WHERE e.event_id = es.event_id));
SQL
)"
if [ "${FK_ORPHANS}" != "0" ]; then
    echo "外键孤儿核对失败：fk_orphans=${FK_ORPHANS}" >&2
    exit 1
fi

ELAPSED_SECONDS=$(($(date +%s) - START_TS))

echo "backend=${BACKEND} manifest_id=${MANIFEST_ID} room_id=${ROOM_ID} status=${STATUS} format=${FORMAT} target_schema=${TARGET_SCHEMA}"
echo "object_key=${OBJECT_KEY} bytes=${ACTUAL_BYTES} sha256=${ACTUAL_CHECKSUM}"
echo "ndjson_rows=${ACTUAL_ROWS} staged_rows=${STAGE_TOTAL} restored_rows=${RESTORED_TOTAL} inserted_rows=${INSERTED_COUNT} skipped_conflicts=${SKIPPED_CONFLICTS}"
echo "dangling_redaction: allowed=${ALLOW_DANGLING_REDACTION} redacted_by_missing=${DANGLING_BY} redacts_missing=${DANGLING_REDACTIONS}"
echo "derived_action=${DERIVED_ACTION} search_rows: expected=${EXPECTED_SEARCH} actual=${ACTUAL_SEARCH}"
echo "query: restored_total=${RESTORED_TOTAL} ts_min=${VERIFY_TS_MIN} ts_max=${VERIFY_TS_MAX} event_types=${RESTORED_EVENT_TYPES} room_ts_range_rows=${ROOM_TS_RANGE_ROWS} room_rows_after=${ROOM_ROWS_AFTER}"
echo "search_sample=${SEARCH_SAMPLE} sample_hits=${SAMPLE_HITS} fk_orphans=${FK_ORPHANS} elapsed_seconds=${ELAPSED_SECONDS}"
if [ "${KEEP_STAGE_SCHEMA}" -eq 1 ]; then
    echo "PASS: archive restore into public succeeded (kept staging schema ${STAGE_SCHEMA})"
else
    echo "PASS: archive restore into public succeeded (staging schema ${STAGE_SCHEMA} cleaned up)"
fi
