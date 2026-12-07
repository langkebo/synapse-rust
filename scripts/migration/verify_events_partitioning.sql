-- STO-34b 阶段 2：`events` 分区结构验收脚本（只读）。
--
-- 用途：在存量库执行 `partition_events.sql` 之后（或新库应用基线之后），
-- 校验转换结果符合 STO-34b 的验收口径。脚本只读，不改数据/结构。
--
-- 用法（必须带 ON_ERROR_STOP，否则失败只打印 ERROR、不影响退出码）：
--   psql -v ON_ERROR_STOP=1 "$DATABASE_URL" \
--     -f scripts/migration/verify_events_partitioning.sql
--
-- 退出码：0 = 全部通过；非 0 = 至少一项不满足（DO 块 RAISE EXCEPTION 汇总全部失败项）。
--
-- 验收项：
--   1. events 存在且是分区表（relkind='p'），分区策略为 HASH (event_id)
--   2. 叶子分区数 = 16（与基线 / schema 契约测试一致）
--   3. 父表自身行数 = 0（`SELECT ... FROM ONLY events` 必须为空）
--   4. 主键 pk_events(event_id)、外键 fk_events_room / fk_events_redacted_by 均在父表上
--   5. 4 个入向外键（state_groups / event_to_state_groups / state_group_state /
--      event_search）都指回新的 events
--   6. 父表上的每个索引都有效，且已在 16 个子分区上挂好
--   7. events.stream_ordering 仍绑定 events_stream_ordering_seq
--   8. event_search 的两个同步触发器仍在
--   9. 等值查分区键时发生 Partition Pruning（仅 1 个分区被扫描）

DO $$
DECLARE
    failures     TEXT[] := ARRAY[]::TEXT[];
    v_relkind    TEXT;
    v_partkeydef TEXT;
    v_parts      INT;
    v_only_rows  BIGINT;
    v_inbound    INT;
    v_default    TEXT;
    v_bad_idx    TEXT;
    v_plan       JSON;
    v_missing    TEXT;
    v_hits       INT;
    i            INT;
BEGIN
    -- 0) 表存在性
    SELECT c.relkind::text INTO v_relkind
    FROM pg_class c
    JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relname = 'events' AND n.nspname = current_schema();

    IF v_relkind IS NULL THEN
        RAISE EXCEPTION 'verify_events: events not found in current schema';
    END IF;

    -- 1) 是分区表，且分区策略正确
    IF v_relkind <> 'p' THEN
        failures := array_append(failures,
            format('relkind=%s（期望 p；说明尚未执行 partition_events.sql）', v_relkind));
    ELSE
        SELECT pg_get_partkeydef('events'::regclass) INTO v_partkeydef;
        IF v_partkeydef IS DISTINCT FROM 'HASH (event_id)' THEN
            failures := array_append(failures,
                format('分区策略为 %s（期望 HASH (event_id)）', coalesce(v_partkeydef, '<NULL>')));
        END IF;
    END IF;

    -- 2) 叶子分区数
    SELECT count(*) INTO v_parts
    FROM pg_inherits
    WHERE inhparent = 'events'::regclass;
    IF v_parts <> 16 THEN
        failures := array_append(failures, format('叶子分区数=%s（期望 16）', v_parts));
    END IF;

    -- 3) 父表自身行数必须为 0：所有行都应落在子分区
    EXECUTE 'SELECT count(*) FROM ONLY events' INTO v_only_rows;
    IF v_only_rows <> 0 THEN
        failures := array_append(failures,
            format('SELECT count(*) FROM ONLY events=%s（必须为 0）', v_only_rows));
    END IF;

    -- 4) 父表约束
    IF NOT EXISTS (SELECT 1 FROM pg_constraint
                   WHERE conrelid = 'events'::regclass
                     AND conname = 'pk_events'
                     AND contype = 'p') THEN
        failures := array_append(failures, '缺少主键 pk_events (event_id)');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint
                   WHERE conrelid = 'events'::regclass
                     AND conname = 'fk_events_room') THEN
        failures := array_append(failures, '缺少外键 fk_events_room');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint
                   WHERE conrelid = 'events'::regclass
                     AND conname = 'fk_events_redacted_by') THEN
        failures := array_append(failures, '缺少自引用外键 fk_events_redacted_by');
    END IF;

    -- 5) 入向外键：基线共有 4 个外部表引用 events(event_id)。
    --    注意：自引用 fk_events_redacted_by 会随分区自动克隆到 16 个子分区，
    --    这些克隆的 confrelid 也指向父表，必须排除，否则会数成 20。
    SELECT count(*) INTO v_inbound
    FROM pg_constraint
    WHERE contype = 'f'
      AND confrelid = 'events'::regclass
      AND conrelid <> 'events'::regclass
      AND conrelid NOT IN (SELECT inhrelid FROM pg_inherits WHERE inhparent = 'events'::regclass);
    IF v_inbound <> 4 THEN
        failures := array_append(failures,
            format('入向外键数=%s（期望 4：state_groups / event_to_state_groups / state_group_state / event_search）', v_inbound));
    END IF;

    -- 6) 索引：全部有效，且每个父索引都在 16 个子分区上挂好
    SELECT string_agg(ic.relname, ', ') INTO v_bad_idx
    FROM pg_index i
    JOIN pg_class ic ON ic.oid = i.indexrelid
    WHERE i.indrelid = 'events'::regclass
      AND (
          NOT i.indisvalid
          OR (SELECT count(*) FROM pg_inherits ih WHERE ih.inhparent = ic.oid) <> 16
      );
    IF v_bad_idx IS NOT NULL THEN
        failures := array_append(failures,
            format('以下索引无效或未在 16 个子分区就绪: %s', v_bad_idx));
    END IF;

    -- 7) stream_ordering 默认值仍由 events_stream_ordering_seq 生成
    SELECT column_default INTO v_default
    FROM information_schema.columns
    WHERE table_schema = current_schema()
      AND table_name = 'events'
      AND column_name = 'stream_ordering';
    IF v_default IS NULL OR v_default NOT LIKE '%events_stream_ordering_seq%' THEN
        failures := array_append(failures,
            format('events.stream_ordering 默认值未绑定 events_stream_ordering_seq（当前: %s）', coalesce(v_default, '<NULL>')));
    END IF;

    -- 8) event_search 同步触发器
    SELECT string_agg(x.name, ', ') INTO v_missing
    FROM (VALUES ('trg_event_search_insert'), ('trg_event_search_update')) AS x(name)
    WHERE NOT EXISTS (
        SELECT 1 FROM pg_trigger
        WHERE tgrelid = 'events'::regclass
          AND tgname = x.name
          AND NOT tgisinternal
    );
    IF v_missing IS NOT NULL THEN
        failures := array_append(failures, format('缺少触发器: %s', v_missing));
    END IF;

    -- 9) Partition Pruning：等值查分区键时只应扫描 1 个分区。
    --    只统计"分区表名"（带闭合引号），避免把分区上的索引名（events_pN_*）也算进来。
    EXECUTE format(
        'EXPLAIN (FORMAT JSON) SELECT 1 FROM events WHERE event_id = %L',
        '!sto34b-pruning-check:example.org'
    ) INTO v_plan;

    v_hits := 0;
    FOR i IN 0..15 LOOP
        IF strpos(v_plan::text, format('"events_p%s"', i)) > 0 THEN
            v_hits := v_hits + 1;
        END IF;
    END LOOP;
    IF v_hits <> 1 THEN
        failures := array_append(failures,
            format('Partition Pruning 异常：等值查询命中 %s 个分区（期望 1）', v_hits));
    END IF;

    -- 汇总：有任一失败即抛错（配合 psql -v ON_ERROR_STOP=1 得到非 0 退出码）
    IF array_length(failures, 1) IS NOT NULL THEN
        RAISE EXCEPTION 'verify_events: % 项验收失败: %',
            array_length(failures, 1), array_to_string(failures, ' | ');
    END IF;

    RAISE NOTICE 'verify_events: OK（HASH(event_id) 分区表, % 个分区, ONLY 行数=0, 约束/索引/触发器/序列/Partition Pruning 均通过）', v_parts;
END $$;
