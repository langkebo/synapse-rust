#!/usr/bin/env bash
# PERF-03/04/05 与 PRF-02/03/04 的 EXPLAIN 门禁：把「索引能不能被用上」钉成可失败断言。
#
# 存在理由：审计 W4 第一层的验收口径是**只能看 EXPLAIN**——测试通过不代表走了索引。
# `LOWER(name) LIKE '%x%'` 与建在原始 `name` 上的 trgm 索引是**两个不同的表达式**，
# 逻辑等价、计划天差地别；任何「功能测试」都察觉不到退化成顺序扫描。
#
# 用法：
#   TEST_DATABASE_URL=postgresql://synapse:synapse@localhost:55432/synapse_test \
#     bash scripts/quality/explain_check.sh
#   EXPLAIN_CHECK_EXISTING_DB=1 DATABASE_URL=<已灌好基线的库> \
#     bash scripts/quality/explain_check.sh     # CI 复用现成库，不 clone
# 退出码：0 = 全部断言通过；非 0 = 有退化，或分区触及数与基线不符（明细已在 stdout）。
#
# 实现要点：
#   * schema 来自 `scripts/test_db_template.sh`（与测试夹具同一套 base + 契约 SQL），
#     不手写 DDL，避免门禁验证的是"另一份 schema"。
#   * `SET enable_seqscan = off`：表是空的，规划器按代价本来就会选顺序扫描；
#     关掉它才能区分「索引存在但规划器嫌贵」与「索引根本用不上」——后者即使关掉
#     顺序扫描也只能 Seq Scan（实测确认，见 W4 回填）。
#   * 断言索引名/谓词形态，而不是断言"计划与某份快照逐字相同"：后者对 PG 版本敏感，
#     会把一次正常的小版本升级变成一次无意义的重录。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
cd "${REPO_ROOT}"

DATABASE_URL="${DATABASE_URL:-${TEST_DATABASE_URL:-}}"
if [ -z "${DATABASE_URL}" ]; then
    echo "未提供连接串：设置 TEST_DATABASE_URL（本地测试库是 127.0.0.1:55432/synapse_test）。" >&2
    exit 2
fi
command -v psql >/dev/null 2>&1 || {
    echo "未找到 psql：把它放进 PATH。" >&2
    exit 2
}

SCRATCH_DB="synapse_explain_check_$$"
FAILED=0
MAINT_URL="$(printf '%s' "${DATABASE_URL}" | sed -E 's#/[^/?]+(\?|$)#/postgres\1#')"

# ── 源码形态断言 ─────────────────────────────────────────────────────────────
# EXPLAIN 只能证明"schema 支持这种写法"，证明不了"代码真的这么写"：
# 把 `name ILIKE $1` 改回 `LOWER(name) LIKE $1`，索引仍在、下面的计划断言仍绿。
# 所以先把三条查询的**写法**钉住（只查承载这三条查询的四个文件，不扫全仓）。
assert_source() {
    local title="$1" file="$2" pattern="$3"
    if grep -Eq "${pattern}" "${file}"; then
        echo "FAIL ${title}：${file} 仍出现 /${pattern}/" >&2
        FAILED=1
        return
    fi
    echo "ok   ${title}"
}

assert_source "PERF-03 房间目录谓词不再对列做 LOWER()" \
    synapse-storage/src/room/models.rs \
    'LOWER\(r\.(name|topic|canonical_alias)\) LIKE'
assert_source "PERF-03 用户房间搜索谓词不再对列做 LOWER()" \
    synapse-storage/src/room/mod.rs \
    'LOWER\((name|topic)\) LIKE'
assert_source "PERF-04 消息搜索不再对 content 做 LOWER()" \
    synapse-storage/src/event/search.rs \
    'LOWER\(content::text\) LIKE'
assert_source "PERF-05 成员服务器查询不再用前导通配 LIKE" \
    synapse-storage/src/membership/mod.rs \
    "user_id LIKE '%:%'"

# require_source：与 assert_source 相反，要求写法**必须存在**。
# PRF-02/03/04 的收益完全来自 SQL 的形状（`LATERAL` 逐房间取、keyset 游标、批量 LATERAL），
# 把它们改回「一次算全量再过滤」时，索引仍在、下面的计划断言也仍可能绿 —— 例如
# `ROW_NUMBER() OVER (PARTITION BY room_id)` 同样能用上 (room_id, stream_ordering) 索引。
# 因此这里必须同时钉住「代码仍是这个形状」。
require_source() {
    local title="$1" file="$2" pattern="$3"
    if grep -Eq "${pattern}" "${file}"; then
        echo "ok   ${title}"
        return
    fi
    echo "FAIL ${title}：${file} 里找不到 /${pattern}/" >&2
    FAILED=1
}

require_source "PRF-02 批量取事件仍是 unnest + LATERAL 逐房间 LIMIT" \
    synapse-storage/src/event/batch.rs \
    'CROSS JOIN LATERAL'
require_source "PRF-03 同步房间列表仍走 keyset 分页" \
    synapse-storage/src/membership/sync_rooms.rs \
    'fn get_sync_rooms_page'
require_source "PRF-04 未读计数仍按房间 LATERAL 聚合" \
    synapse-storage/src/event/unread.rs \
    'LEFT JOIN LATERAL'

cleanup() {
    psql "${MAINT_URL}" -q -v ON_ERROR_STOP=0 -c "DROP DATABASE IF EXISTS \"${SCRATCH_DB}\" WITH (FORCE)" >/dev/null 2>&1 || true
}

# 默认 clone 一份 scratch 库：本地测试库是共享的，门禁不该依赖它此刻的状态。
# CI 的 `schema-health-check` 车道已经把基线灌进一个专用库，设
# `EXPLAIN_CHECK_EXISTING_DB=1` 直接复用，省掉一次建库；此时绝不能挂 cleanup，
# 否则会把那个库一起删掉。
if [ "${EXPLAIN_CHECK_EXISTING_DB:-0}" = "1" ]; then
    CHECK_URL="${DATABASE_URL}"
else
    trap cleanup EXIT
    bash scripts/test_db_template.sh ensure >/dev/null
    bash scripts/test_db_template.sh clone "${SCRATCH_DB}" >/dev/null
    CHECK_URL="$(printf '%s' "${DATABASE_URL}" | sed -E "s#/[^/?]+(\\?|\$)#/${SCRATCH_DB}\\1#")"
fi

# 逐条断言可追加规划器开关（见 PERF-04：空表下规划器会优先选覆盖索引）。
PLAN_EXTRA_SETTINGS=()

plan_of() {
    local sql="$1"
    local args=(-tAX -v ON_ERROR_STOP=1 -c "SET enable_seqscan = off")
    local setting
    if [ "${#PLAN_EXTRA_SETTINGS[@]}" -gt 0 ]; then
        for setting in "${PLAN_EXTRA_SETTINGS[@]}"; do
            args+=(-c "SET ${setting}")
        done
    fi
    psql "${CHECK_URL}" "${args[@]}" -c "EXPLAIN (COSTS OFF) ${sql}"
}

# assert_plan <标题> <EXPLAIN 的 SQL> <必须出现的正则> [<不得出现的正则>]
assert_plan() {
    local title="$1" sql="$2" want="$3" unwanted="${4:-}"
    local plan
    plan="$(plan_of "${sql}")"
    PLAN_EXTRA_SETTINGS=()
    if ! grep -Eq "${want}" <<<"${plan}"; then
        echo "FAIL ${title}：计划里没有 /${want}/" >&2
        echo "${plan}" >&2
        FAILED=1
        return
    fi
    if [ -n "${unwanted}" ] && grep -Eq "${unwanted}" <<<"${plan}"; then
        echo "FAIL ${title}：计划里仍出现 /${unwanted}/" >&2
        echo "${plan}" >&2
        FAILED=1
        return
    fi
    echo "ok   ${title}"
    echo "${plan}" | sed 's/^/       /'
}

# PERF-03：房间目录搜索。`search_room_directory` / `count_public_rooms_matching` /
# `search_rooms_for_user` 都对原始列做 `ILIKE $1`，而 trgm 索引就建在这些列上。
assert_plan "PERF-03 rooms(name) trgm" \
    "SELECT room_id FROM rooms WHERE name ILIKE '%test%'" \
    "idx_rooms_name_trgm"
assert_plan "PERF-03 rooms(topic) trgm" \
    "SELECT room_id FROM rooms WHERE topic ILIKE '%test%'" \
    "idx_rooms_topic_trgm"
assert_plan "PERF-03 rooms(canonical_alias) trgm" \
    "SELECT room_id FROM rooms WHERE canonical_alias ILIKE '%test%'" \
    "idx_rooms_canonical_alias_trgm"

# PERF-04：消息搜索。`jsonb_path_ops` 只服务 `@>`，子串匹配必须走 trgm 表达式索引。
# 空表下 events 的其它索引（普通 Index Scan）比 trgm 的 Bitmap Heap Scan 便宜，
# 规划器会先选它们——那是代价差异、不是索引不可用。故这里额外关掉普通/仅索引扫描，
# 把候选收窄到「顺序扫描 vs 位图索引扫描」，才能证明 trgm 索引真的可用。
# （BE-12 后 `idx_events_sync_covering` 不再 INCLUDE `content`，本查询也不可能对它
# 做 Index Only Scan；关掉的开关只是让规划器候选收敛。）
# STO-34b 后 `events` 是 HASH(event_id) 分区表：父表索引 `idx_events_content_trgm`
# 会由 PostgreSQL 自动传播为子分区索引 `events_p<N>_content_idx1`，计划里出现的是
# 后者而非父表名。因此断言同时接受父表索引名与子分区索引名。
PLAN_EXTRA_SETTINGS=("enable_indexscan = off" "enable_indexonlyscan = off")
assert_plan "PERF-04 events(content::text) trgm" \
    "SELECT event_id FROM events WHERE content::text ILIKE '%test%'" \
    "(idx_events_content_trgm|events_p[0-9]+_content_idx1?)"

# PERF-05：成员所在服务器。`user_id LIKE '%:%'` 是前导通配，行集本来就被
# (room_id, membership) 收窄 ⇒ 断言的是「不再有 LIKE 谓词」而不是「走索引」。
# STO-34b 后 `room_memberships` 是 HASH(room_id) 分区表：等值 room_id 会剪枝到单个
# 分区，计划里出现的是 PostgreSQL 为子分区自动命名的索引
# `room_memberships_p<N>_<列名>_idx`，父表索引名 `idx_*` 不会出现在计划中。
# 因此断言同时接受父表索引名与子分区索引名。
assert_plan "PERF-05 room_memberships 无前导通配 LIKE" \
    "SELECT DISTINCT SUBSTRING(user_id FROM POSITION(':' IN user_id) + 1) FROM room_memberships WHERE room_id = 'x' AND membership = 'join' AND POSITION(':' IN user_id) > 0" \
    "(Index (Only )?Scan using|Bitmap Index Scan on) (idx_room_memberships|idx_memberships_|room_memberships_p[0-9]+_)" \
    "%:%'::text\\)"

# ── PRF-02/03/04：初始 /sync 的三条热点查询 ─────────────────────────────────
# 这三条都因为 `events` 按 **event_id** 哈希分区、而谓词落在 room_id / user_id 上，
# 无法剪枝，必然全分区 Append（PRF-11 的门禁把「触及几个分区」单独钉住）。所以
# 「每个分区各自走索引」就是这类查询的上限形态。断言口径与上面一致：接受父表索引名
# 与子分区自动命名的索引名，只禁止对基表做 Seq Scan。

# PRF-02：初始同步按房间批量取最新 N 条事件。`unnest + LATERAL ... ORDER BY
# stream_ordering DESC LIMIT N` 应让每个分区用 (room_id, stream_ordering) 索引走
# 有界扫描；改回 `ROW_NUMBER()` 全量排名时索引也可能出现，故源码形状断言在上面。
assert_plan "PRF-02 events 按房间取最新事件走 (room_id, stream_ordering)" \
    "SELECT e.event_id, e.room_id, e.origin_server_ts, e.stream_ordering FROM unnest(ARRAY['!r:localhost']::text[]) AS t(room_id) CROSS JOIN LATERAL (SELECT event_id, room_id, origin_server_ts, stream_ordering FROM events WHERE room_id = t.room_id AND soft_failed = FALSE ORDER BY stream_ordering DESC LIMIT 50) e ORDER BY e.room_id, e.origin_server_ts DESC" \
    "events_p[0-9]+_room_id_stream_ordering|idx_events_room_stream_ordering" \
    "Seq Scan on events"

# PRF-03：用户 /sync 房间列表。keyset 游标 + `(user_id, updated_ts, room_id)` 索引
# 让每页只取 500 行；退化成全量排序时索引仍会出现，靠上面的 `get_sync_rooms_page` 断言钉住。
assert_plan "PRF-03 room_memberships 按 (user_id, updated_ts) 走键集分页" \
    "SELECT room_id, membership, updated_ts FROM room_memberships WHERE user_id = '@a:localhost' AND (membership IN ('join','invite','knock') OR (false AND membership = 'leave')) AND (NULL::BIGINT IS NULL OR updated_ts < NULL::BIGINT OR (updated_ts = NULL::BIGINT AND room_id > '')) ORDER BY updated_ts DESC NULLS LAST, room_id ASC LIMIT 500" \
    "room_memberships_p[0-9]+_user_id_updated_ts|idx_room_memberships_user_updated" \
    "Seq Scan on room_memberships"

# PRF-04：批量未读计数。每个房间的计数应是一次 room_id 引导的分区索引扫描
# （部分索引 `idx_events_room_unread` 的子分区名为
# `events_p<N>_room_id_origin_server_ts_*`，覆盖索引则是
# `events_p<N>_room_id_stream_ordering_*`），而不是把 events 与房间列表做一次
# 交叉后再过滤，更不能退化成分区内的 Seq Scan。
# 水位线这一条**不钉**：它来自 LATERAL 上层，规划器只能把它当 Filter 用、落不到
# Index Cond；而空表上两种 room_id 引导索引的代价完全并列，「谁当头」由代价随机
# 决定（实测：HEAD 版本这条断言在本机就是红的——规划器选了
# `events_p<N>_room_id_stream_ordering_*`）。钉死索引名等于把一次正常的规划器
# 选择变成一次无意义的重录，故这里只断言「分区内走房间索引、不 Seq Scan」。
assert_plan "PRF-04 events 未读计数按房间走分区索引（无 Seq Scan）" \
    "WITH target_rooms AS (SELECT UNNEST(ARRAY['!r:localhost']::text[]) AS room_id, UNNEST(ARRAY[0::bigint]) AS floor_ts), last_reads AS (SELECT tr.room_id, GREATEST(COALESCE(MAX(e.origin_server_ts), MAX(rm.origin_server_ts), 0), tr.floor_ts) AS last_read_ts FROM target_rooms tr LEFT JOIN read_markers rm ON rm.room_id = tr.room_id AND rm.user_id = '@a:localhost' LEFT JOIN events e ON e.event_id = rm.event_id GROUP BY tr.room_id, tr.floor_ts) SELECT lr.room_id, COALESCE(counts.highlight_count, 0), COALESCE(counts.notification_count, 0) FROM last_reads lr LEFT JOIN LATERAL (SELECT COUNT(*) AS notification_count, COUNT(*) FILTER (WHERE strpos(ev.content::text, '@a:localhost') > 0 OR strpos(ev.content::text, '@room') > 0) AS highlight_count FROM events ev WHERE ev.room_id = lr.room_id AND ev.soft_failed = FALSE AND ev.state_key IS NULL AND ev.origin_server_ts > lr.last_read_ts AND COALESCE(ev.user_id, ev.sender) <> '@a:localhost' AND EXISTS (SELECT 1 FROM room_memberships m WHERE m.room_id = lr.room_id AND m.user_id = '@a:localhost' AND m.membership IN ('join','invite'))) counts ON TRUE" \
    "(Index (Only )?Scan using|Bitmap Index Scan on) (events_p[0-9]+_room_id_|idx_events_room_unread)" \
    "Seq Scan on events"

# ── PRF-11：分区触及数 ───────────────────────────────────────────────────────
# `events` 是 `HASH (event_id)` 的 16 分区表（基线 00000000_unified_schema_v12.sql）。
# 因此除「等值 event_id」以外，任何查询都必然 Append 全部 16 个分区：room_id /
# origin_server_ts 与分区键无关，剪枝不了。这条成本是**结构性**的，上面那些「每个
# 分区都走了索引」的断言看不见它——16 次索引扫描是 16 次，1 次也是 1 次。
# 这里把「计划里实际出现几个分区表」钉成数字，分区策略或分区数一变就必须显式改基线；
# 改善（触及数下降）同样要改，这是有意的棘轮：没有基线的数字，退化就无从发现。
#
# 计数口径与 scripts/migration/verify_events_partitioning.sql 一致：只匹配带结束引号
# 的分区表名 `"events_pN"`，索引名 `events_pN_xxx` 因此不会被算成一次触及。
plan_json_of() {
    local sql="$1"
    psql "${CHECK_URL}" -tAX -v ON_ERROR_STOP=1 -c "SET enable_seqscan = off" \
        -c "EXPLAIN (FORMAT JSON, COSTS OFF) ${sql}"
}

# assert_partition_hits <标题> <EXPLAIN 的 SQL> <期望触及的分区数>
assert_partition_hits() {
    local title="$1" sql="$2" want="$3"
    local plan hits=0 i
    plan="$(plan_json_of "${sql}")"
    for i in $(seq 0 15); do
        if grep -Fq "\"events_p${i}\"" <<<"${plan}"; then
            hits=$((hits + 1))
        fi
    done
    if [ "${hits}" -ne "${want}" ]; then
        echo "FAIL ${title}：触及 ${hits} 个分区（期望 ${want}）" >&2
        echo "${plan}" >&2
        FAILED=1
        return
    fi
    echo "ok   ${title}（触及 ${hits} 个分区）"
}

# 1) 唯一能剪枝的形态：等值 event_id。
assert_partition_hits "PRF-11 event_id 等值查只触及 1 个分区（剪枝生效）" \
    "SELECT event_id FROM events WHERE event_id = '!prf11:example.org'" \
    1

# 2) 按 room_id 取最新事件（PRF-02 的形状）：16 个分区全触及。
assert_partition_hits "PRF-11 按 room_id 取最新事件触及全部 16 个分区" \
    "SELECT event_id FROM events WHERE room_id = '!r:localhost' AND soft_failed = FALSE ORDER BY stream_ordering DESC LIMIT 50" \
    16

# 3) 按 room_id 算未读（PRF-04 的形状）：16 个分区全触及。
assert_partition_hits "PRF-11 按 room_id 算未读触及全部 16 个分区" \
    "SELECT count(*) FROM events WHERE room_id = '!r:localhost' AND soft_failed = FALSE AND state_key IS NULL AND origin_server_ts > 0" \
    16

# 4) 无房间谓词的全局时间扫（事件回溯 / 清理）：16 个分区全触及。
assert_partition_hits "PRF-11 全局 origin_server_ts 扫描触及全部 16 个分区" \
    "SELECT count(*) FROM events WHERE origin_server_ts > 0" \
    16

if [ "${FAILED}" -ne 0 ]; then
    echo "❌ EXPLAIN 门禁未通过（见上）。" >&2
    exit 1
fi
echo "✅ 全部 EXPLAIN 与源码形态断言通过。"
