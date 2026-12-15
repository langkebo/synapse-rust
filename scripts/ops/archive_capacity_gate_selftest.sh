#!/usr/bin/env bash
# ARCH-04 F4/F5 容量门槛度量脚本自测（隔离 schema，不触碰 public）。
#
# 覆盖：
#   1. F4：membership 分布/行数/体积、墓碑候选谓词（仅 leave + 超 TTL + 房间无 join + 无近期事件）；
#   2. F5：events 行数/体积/分区/索引/vacuum 字段、manifest 状态计数；
#   3. 时间线 EXPLAIN (ANALYZE, BUFFERS)：自动选房、显式 --room-id、扫描分区数与输出文件；
#   4. 门槛判定：默认 BELOW_THRESHOLD、低阈值 OVER_THRESHOLD（行数与字节两条独立判定）；
#   5. --estimate-rows 与参数校验（非法整数/缺省值 exit 2）。
#
# 用法：bash scripts/ops/archive_capacity_gate_selftest.sh
# 连接串优先取 TEST_DATABASE_URL，否则按 scripts/lib/db_credentials.sh 解析（库名 synapse_test）。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
# shellcheck source=../lib/db_credentials.sh
source "${REPO_ROOT}/scripts/lib/db_credentials.sh"

DB_URL="${TEST_DATABASE_URL:-$(db_url "${TEST_DB_NAME:-synapse_test}")}"
SCHEMA_NAME="archive_capacity_selftest_$$"
GATE_SCRIPT="${SCRIPT_DIR}/archive_capacity_gate.sh"
INIT_SCRIPT="${REPO_ROOT}/scripts/init_test_public_schema.sh"

for tool in psql python3; do
    if ! command -v "${tool}" >/dev/null 2>&1; then
        echo "缺少命令：${tool}" >&2
        exit 2
    fi
done

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/archive_capacity_gate_selftest.XXXXXX")"
cleanup() {
    local status=$?
    psql "${DB_URL}" -q -tAX -v ON_ERROR_STOP=1 \
        -c "DROP SCHEMA IF EXISTS ${SCHEMA_NAME} CASCADE" >/dev/null 2>&1 || true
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

sql() {
    psql "${DB_URL}" -q -tAX -v ON_ERROR_STOP=1 -c "$1"
}

field() {
    local output="${1}" key="${2}"
    printf '%s\n' "${output}" | awk -F= -v k="${key}" \
        '$1 == k { print substr($0, index($0, "=") + 1); exit }'
}

assert_field() {
    local output="${1}" key="${2}" expected="${3}"
    local actual
    actual="$(field "${output}" "${key}")"
    [ "${actual}" = "${expected}" ] || fail "字段 ${key} 期望 ${expected} 实际 ${actual:-<空>}"
    pass "${key}=${expected}"
}

run_gate() {
    bash "${GATE_SCRIPT}" --database-url "${DB_URL}" "$@"
}

echo "== 初始化隔离 schema ${SCHEMA_NAME} =="
TARGET_SCHEMA="${SCHEMA_NAME}" TEST_DATABASE_URL="${DB_URL}" \
    bash "${INIT_SCRIPT}" >"${WORK_DIR}/init_schema.log" 2>&1 || {
    tail -30 "${WORK_DIR}/init_schema.log" >&2
    fail "init_test_public_schema.sh 失败"
}

export PGOPTIONS="-c search_path=${SCHEMA_NAME},public"

if [ -z "$(sql "SELECT to_regclass('event_archive_manifests')")" ]; then
    echo "  SKIP: 当前基线缺少 event_archive_manifests，跳过 manifest 断言"
fi

FRESH_TS="$(sql "SELECT (EXTRACT(EPOCH FROM now()) * 1000)::bigint")"
OLD_TS=$((FRESH_TS - 40 * 86400 * 1000))
RECENT_TS=$((FRESH_TS - 1 * 86400 * 1000))

sql "
INSERT INTO users (user_id, username, created_ts) VALUES
    ('@u_clean:example.com', 'clean', 1700000000000),
    ('@u_recent:example.com', 'recent', 1700000000000),
    ('@u_active:example.com', 'active', 1700000000000),
    ('@u_active2:example.com', 'active2', 1700000000000),
    ('@u_keep_ban:example.com', 'keep_ban', 1700000000000),
    ('@u_keep_invite:example.com', 'keep_invite', 1700000000000)
ON CONFLICT DO NOTHING;
INSERT INTO rooms (room_id, created_ts) VALUES
    ('!clean:example.com', 1700000000000),
    ('!recent:example.com', 1700000000000),
    ('!active:example.com', 1700000000000),
    ('!keep:example.com', 1700000000000),
    ('!timeline:example.com', 1700000000000)
ON CONFLICT DO NOTHING;
INSERT INTO room_memberships (room_id, user_id, membership, updated_ts) VALUES
    ('!clean:example.com', '@u_clean:example.com', 'leave', ${OLD_TS}),
    ('!recent:example.com', '@u_recent:example.com', 'leave', ${OLD_TS}),
    ('!active:example.com', '@u_active:example.com', 'leave', ${OLD_TS}),
    ('!active:example.com', '@u_active2:example.com', 'join', ${OLD_TS}),
    ('!keep:example.com', '@u_keep_ban:example.com', 'ban', ${OLD_TS}),
    ('!keep:example.com', '@u_keep_invite:example.com', 'invite', ${OLD_TS});
INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts) VALUES
    ('\$gate1:example.com', '!clean:example.com', '@u_clean:example.com', 'm.room.message', '{\"body\":\"old\"}', ${OLD_TS}),
    ('\$gate2:example.com', '!recent:example.com', '@u_recent:example.com', 'm.room.message', '{\"body\":\"recent\"}', ${RECENT_TS}),
    ('\$gate3:example.com', '!active:example.com', '@u_active:example.com', 'm.room.message', '{\"body\":\"active\"}', ${OLD_TS}),
    ('\$gate4:example.com', '!timeline:example.com', '@alice:example.com', 'm.room.message', '{\"body\":\"t1\"}', ${RECENT_TS}),
    ('\$gate5:example.com', '!timeline:example.com', '@alice:example.com', 'm.room.message', '{\"body\":\"t2\"}', ${RECENT_TS}),
    ('\$gate6:example.com', '!timeline:example.com', '@alice:example.com', 'm.room.message', '{\"body\":\"t3\"}', ${RECENT_TS});
INSERT INTO event_archive_manifests
    (id, room_id, cutoff_ts, object_key, format, row_count, bytes, checksum, status, started_ts, completed_ts)
VALUES
    (301, '!clean:example.com', 1000, 'gate/1.ndjson.zst', 'ndjson.zst', 1, 50, 'sha1', 'exported', 1, NULL),
    (302, '!recent:example.com', 1000, 'gate/2.ndjson.zst', 'ndjson.zst', 2, 100, 'sha2', 'deleted', 1000, 1700000001000);
"

echo "== 1. 默认口径（TTL=30 天，默认阈值） =="
OUT="$(run_gate 2>&1)" || fail "默认度量失败：${OUT}"
assert_field "${OUT}" schema "${SCHEMA_NAME}"
assert_field "${OUT}" f4.memberships.total_rows 6
assert_field "${OUT}" f4.memberships.leave_rows 3
assert_field "${OUT}" f4.memberships.ban_rows 1
assert_field "${OUT}" f4.memberships.count.join 1
assert_field "${OUT}" f4.memberships.count.leave 3
assert_field "${OUT}" f4.memberships.count.ban 1
assert_field "${OUT}" f4.memberships.count.invite 1
assert_field "${OUT}" f4.memberships.tombstone_candidates 1
assert_field "${OUT}" f4.gate CLEANUP_CANDIDATES_PRESENT
assert_field "${OUT}" f5.events.relkind p
assert_field "${OUT}" f5.events.partition_key "HASH (event_id)"
assert_field "${OUT}" f5.events.partition_count 16
assert_field "${OUT}" f5.events.rows_source exact
assert_field "${OUT}" f5.events.rows 6
assert_field "${OUT}" f5.events.row_threshold 100000000
assert_field "${OUT}" f5.events.bytes_threshold 214748364800
assert_field "${OUT}" f5.gate BELOW_THRESHOLD
assert_field "${OUT}" f5.timeline.status measured
assert_field "${OUT}" f5.timeline.room_selection most_active_30d
assert_field "${OUT}" f5.timeline.room_id "!timeline:example.com"
assert_field "${OUT}" f5.timeline.limit 50
assert_field "${OUT}" f5.timeline.scanned_partitions 16
if [ -n "$(sql "SELECT to_regclass('event_archive_manifests')")" ]; then
    assert_field "${OUT}" f5.manifests.total 2
    assert_field "${OUT}" f5.manifests.count.exported 1
    assert_field "${OUT}" f5.manifests.count.deleted 1
fi

echo "== 2. 显式 room-id + limit + explain 输出 =="
EXPLAIN_FILE="${WORK_DIR}/plan.json"
OUT="$(run_gate --membership-ttl-days 30 --room-id '!clean:example.com' --timeline-limit 1 --explain-output "${EXPLAIN_FILE}" 2>&1)" ||
    fail "显式 room-id 度量失败：${OUT}"
assert_field "${OUT}" f5.timeline.room_selection explicit
assert_field "${OUT}" f5.timeline.room_id "!clean:example.com"
assert_field "${OUT}" f5.timeline.limit 1
assert_field "${OUT}" f5.timeline.scanned_partitions 16
python3 - "${EXPLAIN_FILE}" <<'PY' || fail "explain 输出不是合法 JSON"
import json
import sys

with open(sys.argv[1], "r", encoding="utf-8") as handle:
    data = json.load(handle)
if not isinstance(data, list) or not data:
    raise SystemExit(1)
PY
pass "explain_output 合法 JSON"

echo "== 3. 门槛判定（行数/字节两条独立判定） =="
OUT="$(run_gate --events-row-threshold 5 2>&1)" || fail "行数门槛度量失败：${OUT}"
assert_field "${OUT}" f5.gate OVER_THRESHOLD
OUT="$(run_gate --events-bytes-threshold 1 2>&1)" || fail "字节门槛度量失败：${OUT}"
assert_field "${OUT}" f5.gate OVER_THRESHOLD
OUT="$(run_gate --events-row-threshold 100 --events-bytes-threshold 999999999999 2>&1)" ||
    fail "放宽阈值度量失败：${OUT}"
assert_field "${OUT}" f5.gate BELOW_THRESHOLD

echo "== 4. estimate-rows 与 F4 无候选分支 =="
OUT="$(run_gate --estimate-rows --membership-ttl-days 100000 2>&1)" || fail "estimate 度量失败：${OUT}"
assert_field "${OUT}" f5.events.rows_source estimate
assert_field "${OUT}" f4.memberships.tombstone_candidates 0
assert_field "${OUT}" f4.gate NO_TOMBSTONE_CANDIDATES

echo "== 5. 参数/环境校验 =="
run_expect_exit_2() {
    local label="${1}"
    shift
    local rc output
    set +e
    output="$(run_gate "$@" 2>&1)"
    rc=$?
    set -e
    [ "${rc}" -eq 2 ] || fail "${label}：退出码期望 2，实际 ${rc}（输出：${output}）"
    pass "${label}"
}
run_expect_exit_2 "ttl 为 0 拒绝" --membership-ttl-days 0
run_expect_exit_2 "非整数 limit 拒绝" --timeline-limit abc
run_expect_exit_2 "未知参数拒绝" --not-a-flag

echo "== 全部通过（${PASS_COUNT} 项断言） =="
