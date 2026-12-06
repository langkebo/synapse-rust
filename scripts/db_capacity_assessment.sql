-- synapse-rust 容量 / 检索 / 归档评估（BE-20）
--
-- 目的：为三个待决策项提供**同一份可复现的实测输入**，而不是凭印象决定：
--   ① ctype：当前库是否为 C，CJK 检索是否已经明显退化；
--   ② 分区：events 是否到了“按 origin_server_ts 分区”的体量；
--   ③ 归档：room_memberships 里 leave/ban 的陈旧行是否值得迁出。
--
-- 只读：全部是 SELECT / EXPLAIN，不写任何数据、不建任何对象。
-- 用法：psql "$DATABASE_URL" -f scripts/db_capacity_assessment.sql
-- 建议在只读副本或低峰期执行（第 5 段是 EXPLAIN ANALYZE，会真实扫描）。

\pset pager off

\echo '== 1. 实例与库：编码 / collate / ctype =='
SELECT version();
SELECT datname,
       pg_encoding_to_char(encoding) AS encoding,
       datcollate,
       datctype
FROM pg_database
WHERE datname = current_database();

\echo '== 2. 库与关键表体积（heap / indexes / total）=='
-- STO-34b 后 `room_memberships` 是分区表（relkind='p'），父表自身不存数据：
-- `pg_total_relation_size(parent)` / `reltuples` 恒为 0 / -1，直接按 'r' 过滤会让它
-- 从报表里"消失"。因此同时接受 'p'，并对父表汇总各分区子表的体积与行估计。
SELECT pg_size_pretty(pg_database_size(current_database())) AS db_size;
SELECT c.relname,
       pg_size_pretty(sz.total)          AS total,
       pg_size_pretty(sz.heap)           AS heap,
       pg_size_pretty(sz.indexes)        AS indexes,
       sz.estimated_rows
FROM pg_class c
JOIN pg_namespace n ON n.oid = c.relnamespace
CROSS JOIN LATERAL (
    SELECT CASE WHEN c.relkind = 'p'
                THEN (SELECT COALESCE(sum(pg_total_relation_size(i.inhrelid)), 0) FROM pg_inherits i WHERE i.inhparent = c.oid)
                ELSE pg_total_relation_size(c.oid) END AS total,
           CASE WHEN c.relkind = 'p'
                THEN (SELECT COALESCE(sum(pg_relation_size(i.inhrelid)), 0) FROM pg_inherits i WHERE i.inhparent = c.oid)
                ELSE pg_relation_size(c.oid) END AS heap,
           CASE WHEN c.relkind = 'p'
                THEN (SELECT COALESCE(sum(pg_indexes_size(i.inhrelid)), 0) FROM pg_inherits i WHERE i.inhparent = c.oid)
                ELSE pg_indexes_size(c.oid) END AS indexes,
           CASE WHEN c.relkind = 'p'
                THEN (SELECT COALESCE(sum(GREATEST(pc.reltuples, 0)), 0)::bigint
                      FROM pg_inherits i JOIN pg_class pc ON pc.oid = i.inhrelid
                      WHERE i.inhparent = c.oid)
                ELSE c.reltuples::bigint END AS estimated_rows
) sz
WHERE n.nspname = 'public'
  AND c.relkind IN ('r', 'p')
  AND c.relname IN ('events', 'room_memberships', 'rooms', 'users', 'audit_events')
ORDER BY sz.total DESC;

\echo '== 3. events 行数与时间跨度（分区判据）=='
SELECT count(*)                                                         AS events_rows,
       min(origin_server_ts)                                            AS min_origin_ts,
       max(origin_server_ts)                                            AS max_origin_ts,
       to_timestamp(min(origin_server_ts) / 1000.0)                     AS min_at,
       to_timestamp(max(origin_server_ts) / 1000.0)                     AS max_at
FROM events;

\echo '== 4. room_memberships 构成与可归档候选（180 天）=='
SELECT count(*)                                                         AS memberships_rows,
       count(*) FILTER (WHERE membership = 'join')                      AS joined,
       count(*) FILTER (WHERE membership IN ('leave', 'ban'))           AS left_or_banned
FROM room_memberships;

SELECT count(*) AS archival_candidates_180d
FROM room_memberships
WHERE membership IN ('leave', 'ban')
  AND COALESCE(updated_ts, left_ts, banned_ts, joined_ts, 0)
      < (EXTRACT(EPOCH FROM now())::bigint * 1000 - 180::bigint * 86400000);

\echo '== 5. 检索现状：CJK 走 ILIKE 的全表最坏路径（EXPLAIN ANALYZE）=='
-- 与 synapse-storage/src/event/search.rs 同形：content::text ILIKE '%…%'
-- 替换 '%测试%' 为真实高频查询词；关注 actual time 与是否 Seq Scan。
EXPLAIN (ANALYZE, BUFFERS)
SELECT event_id
FROM events
WHERE event_type = 'm.room.message'
  AND content::text ILIKE '%测试%'
  AND is_redacted = false
  AND soft_failed = FALSE
ORDER BY origin_server_ts DESC
LIMIT 20;

\echo '== 6. 可用检索扩展与 events 索引（判断 trigram/bigm 是否可用）=='
SELECT extname FROM pg_extension WHERE extname IN ('pg_trgm', 'pg_bigm', 'pgroonga');
SELECT indexname, indexdef
FROM pg_indexes
WHERE schemaname = 'public' AND tablename = 'events'
ORDER BY indexname;

\echo '== 7. events 是否已分区 =='
SELECT c.relkind,
       (SELECT count(*) FROM pg_inherits WHERE inhparent = c.oid) AS partition_children
FROM pg_class c
WHERE c.oid = to_regclass('public.events');
