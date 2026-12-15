#!/usr/bin/env bash
# ARCH-04 真实库回灌工具自测（隔离 schema，不触碰 public）。
#
# 覆盖：
#   1. 正常回灌：行数、event_search 触发器自动填充、样例关键词可检索、其他房间不变、staging 清理；
#   2. 幂等重跑：ON CONFLICT DO NOTHING，零新增行；
#   3. 悬空引用预检：默认中止且零写入；--allow-dangling-redaction 显式放行并置空 redacted_by；
#   4. 对象校验失败：sha256 不一致时中止且零写入；
#   5. 中途断连：事务回滚无半恢复房间；解除故障后幂等重跑成功；
#   6. 同房间并发互斥：advisory lock 阻塞同房间回灌；
#   7. 触发器禁用：event_search 后置分批重建且幂等；
#   8. --confirm-room 不匹配：入口拒绝。
#
# 用法：bash scripts/ops/archive_restore_into_public_selftest.sh
# 连接串优先取 TEST_DATABASE_URL，否则按 scripts/lib/db_credentials.sh 解析（库名 synapse_test）。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
# shellcheck source=../lib/db_credentials.sh
source "${REPO_ROOT}/scripts/lib/db_credentials.sh"

DB_URL="${TEST_DATABASE_URL:-$(db_url "${TEST_DB_NAME:-synapse_test}")}"
SCHEMA_NAME="f2_restore_selftest_$$"
RESTORE_SCRIPT="${SCRIPT_DIR}/archive_restore_into_public.sh"
INIT_SCRIPT="${REPO_ROOT}/scripts/init_test_public_schema.sh"

for tool in psql zstd python3; do
    if ! command -v "${tool}" >/dev/null 2>&1; then
        echo "缺少命令：${tool}" >&2
        exit 2
    fi
done
if ! command -v shasum >/dev/null 2>&1 && ! command -v sha256sum >/dev/null 2>&1; then
    echo "缺少命令：shasum / sha256sum" >&2
    exit 2
fi

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/archive_restore_selftest.XXXXXX")"

cleanup() {
    local status=$?
    psql "${DB_URL}" -tAX -v ON_ERROR_STOP=1 \
        -c "DROP SCHEMA IF EXISTS ${SCHEMA_NAME} CASCADE" >/dev/null 2>&1 || true
    rm -rf "${WORK_DIR}"
    exit "${status}"
}
trap cleanup EXIT

export PGOPTIONS="-c search_path=${SCHEMA_NAME},public"

PASS_COUNT=0
fail() {
    echo "FAIL: $*" >&2
    exit 1
}
pass() {
    echo "  PASS: $*"
    PASS_COUNT=$((PASS_COUNT + 1))
}

sql() {
    psql "${DB_URL}" -tAX -v ON_ERROR_STOP=1 -c "$1"
}

# 生成 fixtures.sh（归档对象 + 预期 bytes/rows/sha256）
python3 - "${WORK_DIR}" <<'PY' >"${WORK_DIR}/fixtures.sh"
import hashlib
import json
import os
import shlex
import subprocess
import sys

work = sys.argv[1]
archive_root = os.path.join(work, "archive")
os.makedirs(archive_root, exist_ok=True)


def ev(eid, room, sender, etype, content, ts, state_key=None, is_redacted=False,
       redacted_at=None, redacted_by=None, unsigned=None, redacts=None):
    return {
        "event_id": eid,
        "room_id": room,
        "sender": sender,
        "event_type": etype,
        "content": content,
        "origin_server_ts": ts,
        "state_key": state_key,
        "is_redacted": is_redacted,
        "redacted_at": redacted_at,
        "redacted_by": redacted_by,
        "unsigned": unsigned,
        "redacts": redacts,
    }


fixtures = {}


def add(name, room, cutoff_ts, rows):
    ndjson_path = os.path.join(work, f"{name}.ndjson")
    with open(ndjson_path, "w", encoding="utf-8") as fh:
        for row in rows:
            fh.write(json.dumps(row, ensure_ascii=False, separators=(",", ":")) + "\n")
    object_key = f"{room}/{cutoff_ts}-selftest.ndjson.zst"
    object_path = os.path.join(archive_root, object_key)
    os.makedirs(os.path.dirname(object_path), exist_ok=True)
    with open(object_path, "wb") as out:
        subprocess.run(["zstd", "-q", "-c", ndjson_path], stdout=out, check=True)
    data = open(object_path, "rb").read()
    fixtures[name] = {
        "room": room,
        "cutoff_ts": cutoff_ts,
        "object_key": object_key,
        "bytes": len(data),
        "rows": len(rows),
        "sha256": hashlib.sha256(data).hexdigest(),
    }


room1 = "!f2s1:example.com"
add("a1", room1, 1700000099000, [
    ev("$f2s1e1:example.com", room1, "@alice:example.com", "m.room.create",
       {"creator": "@alice:example.com"}, 1700000001000, state_key=""),
    ev("$f2s1e2:example.com", room1, "@alice:example.com", "m.room.message",
       {"msgtype": "m.text", "body": "hello zebralexeme alpha"}, 1700000002000),
    ev("$f2s1e3:example.com", room1, "@alice:example.com", "m.room.message",
       {"msgtype": "m.text", "body": "will be redacted"}, 1700000003000,
       is_redacted=True, redacted_at=1700000004000, redacted_by="$f2s1e4:example.com"),
    ev("$f2s1e4:example.com", room1, "@mod:example.com", "m.room.redaction",
       {"reason": "spam"}, 1700000004000, unsigned={"age": 1}, redacts="$f2s1e3:example.com"),
    ev("$f2s1e5:example.com", room1, "@alice:example.com", "m.room.topic",
       {"topic": "zebralexeme topic"}, 1700000005000, state_key=""),
])

room2 = "!f2s2:example.com"
add("a2", room2, 1700000199000, [
    ev("$f2s2e1:example.com", room2, "@alice:example.com", "m.room.name",
       {"name": "zebralexeme name"}, 1700000101000, state_key=""),
    ev("$f2s2e2:example.com", room2, "@alice:example.com", "m.room.message",
       {"msgtype": "m.text", "body": "second room zebralexeme"}, 1700000102000),
])

room3 = "!f2s3:example.com"
add("a3", room3, 1700000299000, [
    ev("$f2s3e1:example.com", room3, "@alice:example.com", "m.room.message",
       {"msgtype": "m.text", "body": "dangling by"}, 1700000201000,
       is_redacted=True, redacted_at=1700000202000, redacted_by="$missingredactor:example.com"),
    ev("$f2s3e2:example.com", room3, "@alice:example.com", "m.room.redaction",
       {"reason": "x"}, 1700000202000, redacts="$missingtarget:example.com"),
])

room4 = "!f2s4:example.com"
add("a4", room4, 1700000399000, [
    ev("$f2s4e1:example.com", room4, "@alice:example.com", "m.room.message",
       {"msgtype": "m.text", "body": "first"}, 1700000301000),
    ev("$f2s4e2:example.com", room4, "@alice:example.com", "m.room.message",
       {"msgtype": "m.text", "body": "second"}, 1700000302000),
    ev("$f2s4e3:example.com", room4, "@alice:example.com", "m.room.message",
       {"msgtype": "m.text", "body": "third"}, 1700000303000),
])

room_missing = "!f2s5:example.com"
add("a5", room_missing, 1700000499000, [
    ev("$f2s5e1:example.com", room_missing, "@alice:example.com", "m.room.message",
       {"msgtype": "m.text", "body": "no room row"}, 1700000401000),
])

print(f"ARCHIVE_DIR={shlex.quote(archive_root)}")
for name, meta in fixtures.items():
    key = name.upper()
    print(f"FIX_{key}_ROOM={shlex.quote(meta['room'])}")
    print(f"FIX_{key}_CUTOFF={meta['cutoff_ts']}")
    print(f"FIX_{key}_KEY={shlex.quote(meta['object_key'])}")
    print(f"FIX_{key}_BYTES={meta['bytes']}")
    print(f"FIX_{key}_ROWS={meta['rows']}")
    print(f"FIX_{key}_SHA={shlex.quote(meta['sha256'])}")
PY
# shellcheck source=/dev/null
source "${WORK_DIR}/fixtures.sh"

echo "== 初始化隔离 schema ${SCHEMA_NAME} =="
TARGET_SCHEMA="${SCHEMA_NAME}" TEST_DATABASE_URL="${DB_URL}" \
    bash "${INIT_SCRIPT}" >"${WORK_DIR}/init_schema.log" 2>&1 || {
    tail -30 "${WORK_DIR}/init_schema.log" >&2
    fail "init_test_public_schema.sh 失败"
}

sql "
INSERT INTO rooms (room_id, created_ts) VALUES
    ('${FIX_A1_ROOM}', 1700000000000),
    ('${FIX_A2_ROOM}', 1700000000000),
    ('${FIX_A3_ROOM}', 1700000000000),
    ('${FIX_A4_ROOM}', 1700000000000),
    ('!f2sother:example.com', 1700000000000)
ON CONFLICT DO NOTHING;
INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts)
VALUES ('\$f2sother1:example.com', '!f2sother:example.com', '@bob:example.com',
        'm.room.message', '{\"body\":\"other room\"}', 1800000000000)
ON CONFLICT DO NOTHING;
INSERT INTO event_archive_manifests
    (id, room_id, cutoff_ts, object_key, format, row_count, bytes, checksum, status, started_ts, completed_ts)
VALUES
    (101, '${FIX_A1_ROOM}', ${FIX_A1_CUTOFF}, '${FIX_A1_KEY}', 'ndjson.zst', ${FIX_A1_ROWS}, ${FIX_A1_BYTES}, '${FIX_A1_SHA}', 'deleted', 1700000000000, 1700000001000),
    (102, '${FIX_A2_ROOM}', ${FIX_A2_CUTOFF}, '${FIX_A2_KEY}', 'ndjson.zst', ${FIX_A2_ROWS}, ${FIX_A2_BYTES}, '${FIX_A2_SHA}', 'exported', 1700000000000, 1700000001000),
    (103, '${FIX_A3_ROOM}', ${FIX_A3_CUTOFF}, '${FIX_A3_KEY}', 'ndjson.zst', ${FIX_A3_ROWS}, ${FIX_A3_BYTES}, '${FIX_A3_SHA}', 'deleted', 1700000000000, 1700000001000),
    (104, '${FIX_A4_ROOM}', ${FIX_A4_CUTOFF}, '${FIX_A4_KEY}', 'ndjson.zst', ${FIX_A4_ROWS}, ${FIX_A4_BYTES}, '${FIX_A4_SHA}', 'deleted', 1700000000000, 1700000001000),
    (105, '${FIX_A4_ROOM}', ${FIX_A4_CUTOFF}, '${FIX_A4_KEY}', 'ndjson.zst', ${FIX_A4_ROWS}, ${FIX_A4_BYTES}, '0000000000000000000000000000000000000000000000000000000000000000', 'deleted', 1700000000000, 1700000001000),
    (106, '${FIX_A5_ROOM}', ${FIX_A5_CUTOFF}, '${FIX_A5_KEY}', 'ndjson.zst', ${FIX_A5_ROWS}, ${FIX_A5_BYTES}, '${FIX_A5_SHA}', 'deleted', 1700000000000, 1700000001000)
ON CONFLICT (id) DO UPDATE SET
    room_id = EXCLUDED.room_id, cutoff_ts = EXCLUDED.cutoff_ts, object_key = EXCLUDED.object_key,
    row_count = EXCLUDED.row_count, bytes = EXCLUDED.bytes, checksum = EXCLUDED.checksum,
    status = EXCLUDED.status;
"

run_restore() {
    local manifest_id="$1" room="$2"
    shift 2
    bash "${RESTORE_SCRIPT}" \
        --local-dir "${ARCHIVE_DIR}" \
        --manifest-id "${manifest_id}" \
        --confirm-room "${room}" \
        --database-url "${DB_URL}" "$@"
}

count_rows() {
    sql "SELECT count(*) FROM events WHERE room_id = '$1'"
}

count_search() {
    sql "SELECT count(*) FROM event_search es JOIN events e ON e.event_id = es.event_id WHERE e.room_id = '$1'"
}

assert_no_stage_schema() {
    local left
    left="$(sql "SELECT count(*) FROM pg_namespace WHERE nspname LIKE 'archive_restore_public_%'")"
    [ "${left}" = "0" ] || fail "残留 staging schema：${left}"
}

echo "== 1. 正常回灌 =="
OUT="$(run_restore 101 "${FIX_A1_ROOM}" 2>&1)" || fail "正常回灌失败：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'inserted_rows=5' || fail "inserted_rows 不符：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'derived_action=trigger' || fail "derived_action 不符：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'search_rows: expected=2 actual=2' || fail "search_rows 不符：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'fk_orphans=0' || fail "fk_orphans 应为 0：${OUT}"
[ "$(count_rows "${FIX_A1_ROOM}")" = "5" ] || fail "room1 events 行数不是 5"
[ "$(count_search "${FIX_A1_ROOM}")" = "2" ] || fail "room1 event_search 行数不是 2"
[ "$(count_rows '!f2sother:example.com')" = "1" ] || fail "其他房间数据被改动"
HITS="$(sql "SELECT count(*) FROM event_search es JOIN events e ON e.event_id = es.event_id
    WHERE e.room_id = '${FIX_A1_ROOM}' AND es.vector @@ plainto_tsquery('english', 'zebralexeme')")"
[ "${HITS}" = "2" ] || fail "样例关键词检索命中不是 2：${HITS}"
assert_no_stage_schema
pass "正常回灌：5 行事件、2 行全文索引、样例关键词命中、其他房间不变、staging 已清理"

echo "== 2. 幂等重跑 =="
OUT="$(run_restore 101 "${FIX_A1_ROOM}" 2>&1)" || fail "幂等重跑失败：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'inserted_rows=0' || fail "幂等重跑 inserted_rows 应为 0：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'skipped_conflicts=5' || fail "幂等重跑 skipped_conflicts 应为 5：${OUT}"
[ "$(count_rows "${FIX_A1_ROOM}")" = "5" ] || fail "幂等重跑后 room1 行数变化"
[ "$(count_search "${FIX_A1_ROOM}")" = "2" ] || fail "幂等重跑后 room1 搜索索引行数变化"
pass "幂等重跑：零新增、零冲突副作用"

echo "== 3. 悬空引用预检 =="
set +e
OUT="$(run_restore 103 "${FIX_A3_ROOM}" 2>&1)"
RC=$?
set -e
[ "${RC}" -ne 0 ] || fail "悬空引用未中止"
printf '%s\n' "${OUT}" | grep -q '悬空' || fail "悬空引用错误信息不明确：${OUT}"
[ "$(count_rows "${FIX_A3_ROOM}")" = "0" ] || fail "悬空中止后不应写入任何行"
OUT="$(run_restore 103 "${FIX_A3_ROOM}" --allow-dangling-redaction 2>&1)" || fail "显式放行回灌失败：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'dangling_redaction: allowed=1' || fail "dangling_redaction 统计不符：${OUT}"
[ "$(count_rows "${FIX_A3_ROOM}")" = "2" ] || fail "显式放行后 room3 行数不是 2"
REDACTED_BY="$(sql "SELECT coalesce(redacted_by, '<null>') FROM events WHERE event_id = '\$f2s3e1:example.com'")"
[ "${REDACTED_BY}" = "<null>" ] || fail "悬空 redacted_by 未置空：${REDACTED_BY}"
REDACTS="$(sql "SELECT redacts FROM events WHERE event_id = '\$f2s3e2:example.com'")"
[ "${REDACTS}" = "\$missingtarget:example.com" ] || fail "红撤目标被意外改写：${REDACTS}"
assert_no_stage_schema
pass "悬空引用：默认零写入中止；显式放行后 redacted_by 置空、redacts 原样保留"

echo "== 4. 对象校验失败 =="
set +e
OUT="$(run_restore 105 "${FIX_A4_ROOM}" 2>&1)"
RC=$?
set -e
[ "${RC}" -ne 0 ] || fail "sha256 不一致未中止"
printf '%s\n' "${OUT}" | grep -q 'sha256 不一致' || fail "sha256 失败信息不明确：${OUT}"
[ "$(count_rows "${FIX_A4_ROOM}")" = "0" ] || fail "校验失败后不应写入任何行"
pass "对象校验失败：中止且零写入"

echo "== 5. 中途断连回滚与重跑 =="
sql "
CREATE OR REPLACE FUNCTION f2_kill_trigger() RETURNS trigger LANGUAGE plpgsql AS \$\$
BEGIN
    IF NEW.event_id = '\$f2s4e2:example.com' THEN
        PERFORM pg_terminate_backend(pg_backend_pid());
    END IF;
    RETURN NEW;
END \$\$;
CREATE TRIGGER trg_f2_kill BEFORE INSERT ON events FOR EACH ROW EXECUTE FUNCTION f2_kill_trigger();
"
set +e
OUT="$(run_restore 104 "${FIX_A4_ROOM}" 2>&1)"
RC=$?
set -e
[ "${RC}" -ne 0 ] || fail "断连注入未失败"
[ "$(count_rows "${FIX_A4_ROOM}")" = "0" ] || fail "断连后留下半恢复行"
assert_no_stage_schema
sql "DROP TRIGGER trg_f2_kill ON events; DROP FUNCTION f2_kill_trigger();"
OUT="$(run_restore 104 "${FIX_A4_ROOM}" 2>&1)" || fail "故障解除后重跑失败：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'inserted_rows=3' || fail "故障解除后 inserted_rows 应为 3：${OUT}"
[ "$(count_rows "${FIX_A4_ROOM}")" = "3" ] || fail "故障解除后 room4 行数不是 3"
pass "中途断连：事务回滚零残留；故障解除后幂等重跑成功"

echo "== 6. 同房间并发互斥 =="
LOCK_KEY="hashtext('archive_restore_into_public:${FIX_A4_ROOM}')"
psql "${DB_URL}" -q -tAX \
    -c "BEGIN; SELECT pg_advisory_xact_lock(${LOCK_KEY}); SELECT pg_sleep(3); COMMIT;" \
    >/dev/null 2>&1 &
LOCK_PID=$!
LOCKED=0
for _ in $(seq 1 50); do
    HOLDER_COUNT="$(sql "SELECT count(*) FROM pg_stat_activity
        WHERE datname = current_database() AND pid <> pg_backend_pid()
          AND state = 'active'
          AND query LIKE '%pg_advisory_xact_lock(hashtext%'
          AND query NOT LIKE '%pg_stat_activity%'")" || fail "并发锁探测查询失败"
    if [ "${HOLDER_COUNT}" != "0" ]; then
        LOCKED=1
        break
    fi
    sleep 0.1
done
[ "${LOCKED}" -eq 1 ] || {
    kill "${LOCK_PID}" 2>/dev/null || true
    wait "${LOCK_PID}" 2>/dev/null || true
    fail "并发锁测试未能确认持锁会话"
}
set +e
OUT="$(run_restore 104 "${FIX_A4_ROOM}" 2>&1)"
RC=$?
set -e
wait "${LOCK_PID}" 2>/dev/null || true
[ "${RC}" -ne 0 ] || fail "并发回灌未被互斥锁阻止"
printf '%s\n' "${OUT}" | grep -q 'advisory lock' || fail "并发失败信息不明确：${OUT}"
[ "$(count_rows "${FIX_A4_ROOM}")" = "3" ] || fail "并发失败后 room4 行数变化"
pass "同房间并发：advisory lock 拒绝第二次回灌"

echo "== 7. 触发器禁用后的重建 =="
sql "ALTER TABLE events DISABLE TRIGGER trg_event_search_insert;"
OUT="$(run_restore 102 "${FIX_A2_ROOM}" 2>&1)" || fail "触发器禁用回灌失败：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'derived_action=rebuild(trigger_disabled)' || fail "未走重建路径：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'search_rows: expected=2 actual=2' || fail "重建计数不符：${OUT}"
[ "$(count_rows "${FIX_A2_ROOM}")" = "2" ] || fail "room2 events 行数不是 2"
[ "$(count_search "${FIX_A2_ROOM}")" = "2" ] || fail "room2 event_search 行数不是 2"
HITS="$(sql "SELECT count(*) FROM event_search es JOIN events e ON e.event_id = es.event_id
    WHERE e.room_id = '${FIX_A2_ROOM}' AND es.vector @@ plainto_tsquery('english', 'zebralexeme')")"
[ "${HITS}" = "2" ] || fail "禁用触发器重建后关键词命中不是 2：${HITS}"
OUT="$(run_restore 102 "${FIX_A2_ROOM}" 2>&1)" || fail "禁用触发器幂等重跑失败：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'inserted_rows=0' || fail "禁用触发器重跑 inserted_rows 应为 0：${OUT}"
[ "$(count_search "${FIX_A2_ROOM}")" = "2" ] || fail "禁用触发器重跑后 event_search 行数变化"
sql "ALTER TABLE events ENABLE TRIGGER trg_event_search_insert;"
assert_no_stage_schema
pass "触发器禁用：event_search 后置分批重建、关键词命中、重跑幂等"

echo "== 8. 目标房间校验 =="
set +e
OUT="$(run_restore 101 "${FIX_A2_ROOM}" 2>&1)"
RC=$?
set -e
[ "${RC}" -ne 0 ] || fail "--confirm-room 不匹配未中止"
printf '%s\n' "${OUT}" | grep -q 'confirm-room' || fail "--confirm-room 错误信息不明确：${OUT}"
set +e
OUT="$(run_restore 106 "${FIX_A5_ROOM}" 2>&1)"
RC=$?
set -e
[ "${RC}" -ne 0 ] || fail "目标房间不存在未中止"
printf '%s\n' "${OUT}" | grep -q '不存在房间' || fail "目标房间缺失信息不明确：${OUT}"
pass "入口校验：--confirm-room 不匹配与目标房间缺失均中止"

echo "ALL PASS (${PASS_COUNT} checks)"
