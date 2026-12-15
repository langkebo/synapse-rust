#!/usr/bin/env bash
# ARCH-04 归档观测面板/巡检脚本自测（隔离 schema，不触碰 public）。
#
# 覆盖：
#   1. local 后端 + metrics 文件：events 分区行数/体积、manifest 五状态/活跃/停滞/字节、
#      对象目录统计与漂移、归档/retention 指标解析、巡检通过；
#   2. 默认阈值：存在 failed 与 stale 活跃 manifest 时 exit 1 且面板仍完整输出；
#   3. lag 阈值：42.5s 超过 40s 失败、放宽到 43s 通过；
#   4. 对象体积漂移：多出 1 字节时 --max-object-drift-bytes 0 失败、1 通过；
#   5. --skip-metrics：不采集 metrics 且禁止 --max-lag-seconds；
#   6. metrics 缺少必需指标：exit 1 并指出缺失名称；
#   7. metrics URL + Bearer token：mock HTTP 正常/鉴权失败；
#   8. S3 ListObjectsV2 mock：SigV4 请求、前缀、分页累加、对象计数与字节一致；
#   9. 参数/环境校验：缺参数、非法整数、互斥选项、未知参数均 exit 2。
#
# 用法：bash scripts/ops/archive_observation_selftest.sh
# 连接串优先取 TEST_DATABASE_URL，否则按 scripts/lib/db_credentials.sh 解析（库名 synapse_test）。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
# shellcheck source=../lib/db_credentials.sh
source "${REPO_ROOT}/scripts/lib/db_credentials.sh"

DB_URL="${TEST_DATABASE_URL:-$(db_url "${TEST_DB_NAME:-synapse_test}")}"
SCHEMA_NAME="archive_obs_selftest_$$"
OBS_SCRIPT="${SCRIPT_DIR}/archive_observation.sh"
INIT_SCRIPT="${REPO_ROOT}/scripts/init_test_public_schema.sh"

for tool in psql python3; do
    if ! command -v "${tool}" >/dev/null 2>&1; then
        echo "缺少命令：${tool}" >&2
        exit 2
    fi
done

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/archive_observation_selftest.XXXXXX")"
ARCHIVE_DIR="${WORK_DIR}/archive"
METRICS_FILE="${WORK_DIR}/metrics.txt"
MOCK_METRICS_PID=""
MOCK_S3_PID=""

cleanup() {
    local status=$?
    if [ -n "${MOCK_METRICS_PID}" ]; then
        kill "${MOCK_METRICS_PID}" 2>/dev/null || true
    fi
    if [ -n "${MOCK_S3_PID}" ]; then
        kill "${MOCK_S3_PID}" 2>/dev/null || true
    fi
    psql "${DB_URL}" -tAX -v ON_ERROR_STOP=1 \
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
    psql "${DB_URL}" -tAX -v ON_ERROR_STOP=1 -c "$1"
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
}

run_obs() {
    bash "${OBS_SCRIPT}" --backend local --local-dir "${ARCHIVE_DIR}" \
        --database-url "${DB_URL}" "$@"
}

run_expect_exit() {
    local expected_rc="${1}"
    local label="${2}"
    shift 2
    local output rc
    set +e
    output="$("$@" 2>&1)"
    rc=$?
    set -e
    [ "${rc}" -eq "${expected_rc}" ] || fail "${label}：退出码期望 ${expected_rc}，实际 ${rc}（输出：${output}）"
    printf '%s' "${output}"
}

# 准备归档目录文件与 metrics 文本
python3 - "${ARCHIVE_DIR}" <<'PY'
import os
import sys

root = sys.argv[1]
os.makedirs(root, exist_ok=True)
for name, size in (("a.ndjson.zst", 100), ("b.ndjson.zst", 200), ("c.ndjson.zst", 300)):
    with open(os.path.join(root, name), "wb") as handle:
        handle.write(b"x" * size)
PY

cat >"${METRICS_FILE}" <<'EOF'
# HELP event_archive_runs_total Total archive cycles completed
# TYPE event_archive_runs_total counter
event_archive_runs_total 4
event_archive_exported_rows_total 123
event_archive_exported_bytes_total 4567
event_archive_deleted_rows_total 120
event_archive_failures_total 1
event_archive_pending_manifests 2
event_archive_lag_seconds 42.5
event_archive_last_run_ts 1700000000000
event_archive_last_duration_ms 88.5
event_archive_cycle_duration_ms_bucket{le="10"} 1
event_archive_cycle_duration_ms_bucket{le="100"} 3
event_archive_cycle_duration_ms_bucket{le="+Inf"} 3
event_archive_cycle_duration_ms_sum 200
event_archive_cycle_duration_ms_count 3
retention_lifecycle_cycles_total 10
retention_lifecycle_cycles_failed_total 2
retention_lifecycle_events_deleted_total 1000
retention_lifecycle_last_run_ts 1700000000123
retention_lifecycle_last_failure_ts 1700000000001
retention_lifecycle_last_duration_ms 55.5
retention_lifecycle_last_failed_tasks 1
retention_lifecycle_last_events_deleted 100
retention_lifecycle_cycle_duration_ms_count 10
retention_lifecycle_cycle_duration_ms_sum 555
EOF

echo "== 初始化隔离 schema ${SCHEMA_NAME} =="
TARGET_SCHEMA="${SCHEMA_NAME}" TEST_DATABASE_URL="${DB_URL}" \
    bash "${INIT_SCRIPT}" >"${WORK_DIR}/init_schema.log" 2>&1 || {
    tail -30 "${WORK_DIR}/init_schema.log" >&2
    fail "init_test_public_schema.sh 失败"
}

export PGOPTIONS="-c search_path=${SCHEMA_NAME},public"

FRESH_TS="$(sql "SELECT (EXTRACT(EPOCH FROM now()) * 1000)::bigint")"
sql "
INSERT INTO rooms (room_id, created_ts) VALUES ('!obs:example.com', 1700000000000)
ON CONFLICT DO NOTHING;
INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts)
VALUES
    ('\$obs1:example.com', '!obs:example.com', '@alice:example.com', 'm.room.message', '{\"body\":\"e1\"}', 1700000001000),
    ('\$obs2:example.com', '!obs:example.com', '@alice:example.com', 'm.room.message', '{\"body\":\"e2\"}', 1700000002000),
    ('\$obs3:example.com', '!obs:example.com', '@alice:example.com', 'm.room.message', '{\"body\":\"e3\"}', 1700000003000)
ON CONFLICT DO NOTHING;
INSERT INTO event_archive_manifests
    (id, room_id, cutoff_ts, object_key, format, row_count, bytes, checksum, status, started_ts, completed_ts)
VALUES
    (201, '!obs1:example.com', 1000, 'obs/1.ndjson.zst', 'ndjson.zst', 1, 50, 'sha1', 'exporting', 1, NULL),
    (202, '!obs2:example.com', 1000, 'obs/2.ndjson.zst', 'ndjson.zst', 2, 100, 'sha2', 'exported', ${FRESH_TS}, NULL),
    (203, '!obs3:example.com', 1000, 'obs/3.ndjson.zst', 'ndjson.zst', 3, 200, 'sha3', 'deleting', 1, 1700000000500),
    (204, '!obs4:example.com', 1000, 'obs/4.ndjson.zst', 'ndjson.zst', 4, 300, 'sha4', 'deleted', 1000, 1700000001000),
    (205, '!obs5:example.com', 1000, 'obs/5.ndjson.zst', 'ndjson.zst', 5, 999, 'sha5', 'failed', 2000, NULL),
    (206, '!obs6:example.com', 1000, 'obs/6.ndjson.zst', 'ndjson.zst', 6, 777, 'sha6', 'exporting', ${FRESH_TS}, NULL);
"

echo "== 1. local 后端 + metrics 文件基础巡检 =="
OUT="$(run_obs --metrics-file "${METRICS_FILE}" --max-failed-manifests 1 --max-stale-manifests 2 2>&1)" ||
    fail "基础巡检失败：${OUT}"
assert_field "${OUT}" schema "${SCHEMA_NAME}"
assert_field "${OUT}" events.relkind p
assert_field "${OUT}" events.partition_count 16
assert_field "${OUT}" events.total_rows 3
PART_ROWS_SUM="$(printf '%s\n' "${OUT}" | awk -F= '$1 ~ /^events\.partition\.events_p[0-9]+\.rows$/ { sum += $2 } END { print sum + 0 }')"
[ "${PART_ROWS_SUM}" = "3" ] || fail "分区行数之和应为 3，实际 ${PART_ROWS_SUM}"
TOTAL_BYTES="$(field "${OUT}" events.total_bytes)"
HEAP_BYTES="$(field "${OUT}" events.heap_bytes)"
[ -n "${TOTAL_BYTES}" ] && [ -n "${HEAP_BYTES}" ] || fail "events 体积字段缺失"
[ "${TOTAL_BYTES}" -ge "${HEAP_BYTES}" ] || fail "events.total_bytes 应 >= heap_bytes"
assert_field "${OUT}" manifests.total 6
assert_field "${OUT}" manifests.status.exporting 2
assert_field "${OUT}" manifests.status.exported 1
assert_field "${OUT}" manifests.status.deleting 1
assert_field "${OUT}" manifests.status.deleted 1
assert_field "${OUT}" manifests.status.failed 1
assert_field "${OUT}" manifests.active 3
assert_field "${OUT}" manifests.stale_active 2
assert_field "${OUT}" manifests.object_bytes 600
assert_field "${OUT}" manifests.last_started_ts "${FRESH_TS}"
assert_field "${OUT}" manifests.last_completed_ts 1700000001000
assert_field "${OUT}" objects.backend local
assert_field "${OUT}" objects.root "${ARCHIVE_DIR}"
assert_field "${OUT}" objects.count 3
assert_field "${OUT}" objects.bytes 600
assert_field "${OUT}" objects.bytes_delta 0
assert_field "${OUT}" metrics.status ok
assert_field "${OUT}" metrics.source "${METRICS_FILE}"
assert_field "${OUT}" archive.runs_total 4
assert_field "${OUT}" archive.exported_rows_total 123
assert_field "${OUT}" archive.exported_bytes_total 4567
assert_field "${OUT}" archive.deleted_rows_total 120
assert_field "${OUT}" archive.failures_total 1
assert_field "${OUT}" archive.pending_manifests 2
assert_field "${OUT}" archive.lag_seconds 42.5
assert_field "${OUT}" archive.last_run_ts 1700000000000
assert_field "${OUT}" archive.last_duration_ms 88.5
assert_field "${OUT}" archive.cycle_count 3
assert_field "${OUT}" archive.cycle_sum_ms 200
assert_field "${OUT}" retention.cycles_total 10
assert_field "${OUT}" retention.cycles_failed_total 2
assert_field "${OUT}" retention.events_deleted_total 1000
assert_field "${OUT}" retention.last_run_ts 1700000000123
assert_field "${OUT}" retention.last_failure_ts 1700000000001
assert_field "${OUT}" retention.last_duration_ms 55.5
assert_field "${OUT}" retention.last_failed_tasks 1
assert_field "${OUT}" retention.last_events_deleted 100
assert_field "${OUT}" retention.cycle_count 10
assert_field "${OUT}" retention.cycle_sum_ms 555
assert_field "${OUT}" checks.status PASS
assert_field "${OUT}" checks.failed_manifests 1
assert_field "${OUT}" checks.stale_manifests 2
assert_field "${OUT}" checks.object_bytes_delta 0
printf '%s\n' "${OUT}" | grep -q '^PASS: archive observation succeeded$' ||
    fail "缺少 PASS 汇总行：${OUT}"
pass "四类采集字段完整，阈值内巡检通过"

echo "== 2. 默认阈值拦截 failed / stale =="
OUT="$(run_expect_exit 1 "默认阈值" run_obs --metrics-file "${METRICS_FILE}")"
printf '%s\n' "${OUT}" | grep -q 'checks.status=FAIL' || fail "默认阈值未输出 FAIL：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'failed manifests 1 > 0' || fail "未报告 failed 阈值：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'stale manifests 2 > 0' || fail "未报告 stale 阈值：${OUT}"
pass "默认阈值：failed=1 / stale=2 拦截并完整输出面板"

echo "== 3. lag 阈值 =="
OUT="$(run_expect_exit 1 "lag 超限" run_obs --metrics-file "${METRICS_FILE}" \
    --max-failed-manifests 1 --max-stale-manifests 2 --max-lag-seconds 40)"
printf '%s\n' "${OUT}" | grep -q 'archive lag 42.5s > 40s' || fail "未报告 lag 超限：${OUT}"
OUT="$(run_obs --metrics-file "${METRICS_FILE}" --max-failed-manifests 1 \
    --max-stale-manifests 2 --max-lag-seconds 43 2>&1)" || fail "lag 放宽后应通过：${OUT}"
assert_field "${OUT}" checks.status PASS
pass "lag 阈值：42.5s 超 40s 失败、放宽到 43s 通过"

echo "== 4. 对象体积漂移 =="
printf 'x' >"${ARCHIVE_DIR}/extra.bin"
OUT="$(run_expect_exit 1 "对象漂移超限" run_obs --metrics-file "${METRICS_FILE}" \
    --max-failed-manifests 1 --max-stale-manifests 2 --max-object-drift-bytes 0)"
printf '%s\n' "${OUT}" | grep -q 'objects.bytes_delta=1' || fail "漂移字节数不符：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'object bytes delta 1 exceeds 0' || fail "未报告漂移超限：${OUT}"
OUT="$(run_obs --metrics-file "${METRICS_FILE}" --max-failed-manifests 1 \
    --max-stale-manifests 2 --max-object-drift-bytes 1 2>&1)" || fail "漂移放宽后应通过：${OUT}"
assert_field "${OUT}" checks.object_bytes_delta 1
rm -f "${ARCHIVE_DIR}/extra.bin"
pass "对象漂移：多 1 字节时阈值 0 失败、1 通过"

echo "== 5. --skip-metrics =="
OUT="$(run_obs --skip-metrics --max-failed-manifests 1 --max-stale-manifests 2 2>&1)" ||
    fail "--skip-metrics 应通过：${OUT}"
assert_field "${OUT}" metrics.status skipped
assert_field "${OUT}" metrics.source none
if printf '%s\n' "${OUT}" | grep -q '^archive\.runs_total='; then
    fail "跳过 metrics 时不应输出归档指标"
fi
run_expect_exit 2 "--skip-metrics 与 --max-lag-seconds 互斥" run_obs \
    --skip-metrics --max-lag-seconds 10 >/dev/null
pass "--skip-metrics：跳过采集且禁止 lag 阈值"

echo "== 6. metrics 缺少必需指标 =="
grep -v '^event_archive_last_run_ts ' "${METRICS_FILE}" >"${WORK_DIR}/metrics_missing.txt"
OUT="$(run_expect_exit 1 "缺少必需指标" run_obs --metrics-file "${WORK_DIR}/metrics_missing.txt" \
    --max-failed-manifests 1 --max-stale-manifests 2)"
printf '%s\n' "${OUT}" | grep -q 'metrics 缺少必需指标' || fail "缺少必需指标报错不明确：${OUT}"
printf '%s\n' "${OUT}" | grep -q 'event_archive_last_run_ts' || fail "未指出缺失指标名：${OUT}"
pass "metrics 缺指标：exit 1 并列出缺失名称"

echo "== 7. metrics URL + Bearer token =="
cat >"${WORK_DIR}/mock_metrics.py" <<'PY'
import http.server
import sys

metrics_path, port_path = sys.argv[1], sys.argv[2]
expected_token = "test-metrics-token"
body = open(metrics_path, "rb").read()


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.headers.get("Authorization") != f"Bearer {expected_token}":
            self.send_response(401)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if self.path != "/metrics":
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/plain; version=0.0.4")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
with open(port_path, "w", encoding="utf-8") as handle:
    handle.write(str(server.server_address[1]))
server.serve_forever()
PY
printf 'test-metrics-token\n' >"${WORK_DIR}/metrics-token"
python3 "${WORK_DIR}/mock_metrics.py" "${METRICS_FILE}" "${WORK_DIR}/metrics_port" \
    >"${WORK_DIR}/mock_metrics.log" 2>&1 &
MOCK_METRICS_PID=$!
for _ in $(seq 1 50); do
    if [ -s "${WORK_DIR}/metrics_port" ]; then
        break
    fi
    sleep 0.1
done
[ -s "${WORK_DIR}/metrics_port" ] || fail "metrics mock 未启动"
METRICS_PORT="$(cat "${WORK_DIR}/metrics_port")"
METRICS_URL="http://127.0.0.1:${METRICS_PORT}/metrics"
OUT="$(run_obs --metrics-url "${METRICS_URL}" --metrics-token-file "${WORK_DIR}/metrics-token" \
    --max-failed-manifests 1 --max-stale-manifests 2 2>&1)" || fail "metrics URL 巡检失败：${OUT}"
assert_field "${OUT}" metrics.status ok
assert_field "${OUT}" metrics.source "${METRICS_URL}"
assert_field "${OUT}" archive.runs_total 4
OUT="$(run_expect_exit 1 "metrics 鉴权失败" run_obs --metrics-url "${METRICS_URL}" \
    --metrics-token wrong-token --max-failed-manifests 1 --max-stale-manifests 2)"
printf '%s\n' "${OUT}" | grep -q '抓取 metrics 失败：HTTP 401' || fail "鉴权失败报错不明确：${OUT}"
kill "${MOCK_METRICS_PID}" 2>/dev/null || true
wait "${MOCK_METRICS_PID}" 2>/dev/null || true
MOCK_METRICS_PID=""
pass "metrics URL：Bearer token 通过、鉴权失败 exit 1"

echo "== 8. S3 ListObjectsV2 mock 分页统计 =="
cat >"${WORK_DIR}/mock_s3.py" <<'PY'
import http.server
import sys
import urllib.parse

port_path, hits_path = sys.argv[1], sys.argv[2]
PAGE1 = """<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>obs-bucket</Name>
  <Prefix>archive/</Prefix>
  <KeyCount>2</KeyCount>
  <MaxKeys>1000</MaxKeys>
  <IsTruncated>true</IsTruncated>
  <NextContinuationToken>page2</NextContinuationToken>
  <Contents><Key>archive/a.ndjson.zst</Key><Size>100</Size></Contents>
  <Contents><Key>archive/b.ndjson.zst</Key><Size>200</Size></Contents>
</ListBucketResult>
"""
PAGE2 = """<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>obs-bucket</Name>
  <Prefix>archive/</Prefix>
  <KeyCount>1</KeyCount>
  <MaxKeys>1000</MaxKeys>
  <IsTruncated>false</IsTruncated>
  <Contents><Key>archive/c.ndjson.zst</Key><Size>300</Size></Contents>
</ListBucketResult>
"""


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        parsed = urllib.parse.urlsplit(self.path)
        query = urllib.parse.parse_qs(parsed.query)
        with open(hits_path, "a", encoding="utf-8") as handle:
            handle.write(self.path + "\n")
        if parsed.path != "/obs-bucket":
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if not self.headers.get("Authorization", "").startswith(
            "AWS4-HMAC-SHA256 Credential=obs-key/"
        ):
            self.send_response(403)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if query.get("list-type") != ["2"] or query.get("prefix") != ["archive/"]:
            self.send_response(400)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        token = query.get("continuation-token", [""])[0]
        if token == "":
            body = PAGE1.encode()
        elif token == "page2":
            body = PAGE2.encode()
        else:
            self.send_response(400)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/xml")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
with open(port_path, "w", encoding="utf-8") as handle:
    handle.write(str(server.server_address[1]))
server.serve_forever()
PY
S3_HITS="${WORK_DIR}/s3_hits.txt"
python3 "${WORK_DIR}/mock_s3.py" "${WORK_DIR}/s3_port" "${S3_HITS}" \
    >"${WORK_DIR}/mock_s3.log" 2>&1 &
MOCK_S3_PID=$!
for _ in $(seq 1 50); do
    if [ -s "${WORK_DIR}/s3_port" ]; then
        break
    fi
    sleep 0.1
done
[ -s "${WORK_DIR}/s3_port" ] || fail "s3 mock 未启动"
S3_PORT="$(cat "${WORK_DIR}/s3_port")"
OUT="$(
    env AWS_ACCESS_KEY_ID=obs-key AWS_SECRET_ACCESS_KEY=obs-secret \
        bash "${OBS_SCRIPT}" \
        --backend s3 --s3-bucket obs-bucket --s3-prefix archive \
        --s3-endpoint "http://127.0.0.1:${S3_PORT}" --s3-region us-east-1 --s3-force-path-style \
        --database-url "${DB_URL}" --metrics-file "${METRICS_FILE}" \
        --max-failed-manifests 1 --max-stale-manifests 2 2>&1
)" || fail "S3 mock 巡检失败：${OUT}"
assert_field "${OUT}" objects.backend s3
assert_field "${OUT}" objects.bucket obs-bucket
assert_field "${OUT}" objects.prefix archive
assert_field "${OUT}" objects.count 3
assert_field "${OUT}" objects.bytes 600
assert_field "${OUT}" objects.bytes_delta 0
assert_field "${OUT}" checks.status PASS
[ "$(grep -c . "${S3_HITS}")" = "2" ] || fail "S3 分页请求次数不是 2：$(cat "${S3_HITS}")"
kill "${MOCK_S3_PID}" 2>/dev/null || true
wait "${MOCK_S3_PID}" 2>/dev/null || true
MOCK_S3_PID=""
pass "S3 mock：SigV4 列举、两页翻页累加 3 对象/600 字节"

echo "== 9. 参数与环境校验 =="
run_expect_exit 2 "缺 --local-dir" bash "${OBS_SCRIPT}" --backend local \
    --database-url "${DB_URL}" --skip-metrics >/dev/null
run_expect_exit 2 "本地目录不存在" bash "${OBS_SCRIPT}" --backend local \
    --local-dir "${WORK_DIR}/missing" --database-url "${DB_URL}" --skip-metrics >/dev/null
run_expect_exit 2 "metrics 来源缺失" bash "${OBS_SCRIPT}" --backend local \
    --local-dir "${ARCHIVE_DIR}" --database-url "${DB_URL}" >/dev/null
run_expect_exit 2 "metrics 来源互斥" bash "${OBS_SCRIPT}" --backend local \
    --local-dir "${ARCHIVE_DIR}" --database-url "${DB_URL}" \
    --metrics-file "${METRICS_FILE}" --metrics-url http://127.0.0.1:1/metrics >/dev/null
run_expect_exit 2 "token 互斥" bash "${OBS_SCRIPT}" --backend local \
    --local-dir "${ARCHIVE_DIR}" --database-url "${DB_URL}" \
    --metrics-url http://127.0.0.1:1/metrics --metrics-token x --metrics-token-file "${WORK_DIR}/metrics-token" >/dev/null
run_expect_exit 2 "非法整数" bash "${OBS_SCRIPT}" --backend local \
    --local-dir "${ARCHIVE_DIR}" --database-url "${DB_URL}" --skip-metrics \
    --stale-seconds abc >/dev/null
run_expect_exit 2 "未知参数" bash "${OBS_SCRIPT}" --nope >/dev/null
run_expect_exit 2 "S3 缺凭据" env -u AWS_ACCESS_KEY_ID -u MINIO_ROOT_USER -u MINIO_ACCESS_KEY \
    bash "${OBS_SCRIPT}" --backend s3 --s3-bucket obs-bucket \
    --database-url "${DB_URL}" --skip-metrics >/dev/null
pass "参数/环境校验：缺参、非法值、互斥项、缺凭据均 exit 2"

echo "ALL PASS (${PASS_COUNT} checks)"
