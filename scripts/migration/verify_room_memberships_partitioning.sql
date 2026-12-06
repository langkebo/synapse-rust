-- STO-34b 阶段 1：`room_memberships` 分区结构验收脚本（只读）。
--
-- 用途：在存量库执行 `partition_room_memberships.sql` 之后（或新库应用基线之后），
-- 校验转换结果符合设计文档 §8.9 的验收口径。脚本只读，不改数据/结构。
--
-- 用法（必须带 ON_ERROR_STOP，否则失败只打印 ERROR、不影响退出码）：
--   psql -v ON_ERROR_STOP=1 "$DATABASE_URL" \
--     -f scripts/migration/verify_room_memberships_partitioning.sql
--
-- 退出码：0 = 全部通过；非 0 = 至少一项不满足（DO 块 RAISE EXCEPTION 汇总全部失败项）。
--
-- 验收项：
--   1. room_memberships 存在且是分区表（relkind='p'）
--   2. 叶子分区数 = 16（与基线 / schema 契约测试一致）
--   3. 父表自身行数 = 0（`SELECT ... FROM ONLY room_memberships` 必须为空）
--   4. 主键 (room_id, id)、唯一键 (room_id, user_id)、两个外键均在父表上
--   5. 8 个业务索引与成员数同步触发器仍在
--   6. room_memberships.id 仍绑定 room_memberships_id_seq
--   7. 等值查分区键时发生 Partition Pruning（仅 1 个分区被扫描）

DO $$
DECLARE
    failures   TEXT[] := ARRAY[]::TEXT[];
    v_relkind  TEXT;
    v_parts    INT;
    v_only_rows BIGINT;
    v_hits     INT;
    v_default  TEXT;
    v_plan     JSON;
    v_missing  TEXT;
    i          INT;
BEGIN
    -- 0) 表存在性
    SELECT c.relkind::text INTO v_relkind
    FROM pg_class c
    JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relname = 'room_memberships' AND n.nspname = current_schema();

    IF v_relkind IS NULL THEN
        RAISE EXCEPTION 'verify_room_memberships: room_memberships not found in current schema';
    END IF;

    -- 1) 是分区表
    IF v_relkind <> 'p' THEN
        failures := array_append(failures,
            format('relkind=%s（期望 p；说明尚未执行 partition_room_memberships.sql）', v_relkind));
    END IF;

    -- 2) 叶子分区数
    SELECT count(*) INTO v_parts
    FROM pg_inherits
    WHERE inhparent = 'room_memberships'::regclass;
    IF v_parts <> 16 THEN
        failures := array_append(failures, format('叶子分区数=%s（期望 16）', v_parts));
    END IF;

    -- 3) 父表自身行数必须为 0：所有行都应落在子分区
    EXECUTE 'SELECT count(*) FROM ONLY room_memberships' INTO v_only_rows;
    IF v_only_rows <> 0 THEN
        failures := array_append(failures,
            format('SELECT count(*) FROM ONLY room_memberships=%s（必须为 0）', v_only_rows));
    END IF;

    -- 4) 约束
    IF NOT EXISTS (SELECT 1 FROM pg_constraint
                   WHERE conrelid = 'room_memberships'::regclass
                     AND conname = 'pk_room_memberships') THEN
        failures := array_append(failures, '缺少主键 pk_room_memberships (room_id, id)');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint
                   WHERE conrelid = 'room_memberships'::regclass
                     AND conname = 'uq_room_memberships_room_user') THEN
        failures := array_append(failures, '缺少唯一键 uq_room_memberships_room_user (room_id, user_id)');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint
                   WHERE conrelid = 'room_memberships'::regclass
                     AND conname = 'fk_room_memberships_room') THEN
        failures := array_append(failures, '缺少外键 fk_room_memberships_room');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint
                   WHERE conrelid = 'room_memberships'::regclass
                     AND conname = 'fk_room_memberships_user') THEN
        failures := array_append(failures, '缺少外键 fk_room_memberships_user');
    END IF;

    -- 5) 业务索引 + 成员数同步触发器
    SELECT string_agg(x.name, ', ') INTO v_missing
    FROM (VALUES
        ('idx_room_memberships_room'),
        ('idx_room_memberships_user'),
        ('idx_room_memberships_membership'),
        ('idx_room_memberships_user_membership'),
        ('idx_room_memberships_joined'),
        ('idx_room_memberships_user_status'),
        ('idx_room_memberships_room_status'),
        ('idx_memberships_user_room')
    ) AS x(name)
    WHERE NOT EXISTS (
        SELECT 1 FROM pg_indexes
        WHERE schemaname = current_schema()
          AND tablename = 'room_memberships'
          AND indexname = x.name
    );
    IF v_missing IS NOT NULL THEN
        failures := array_append(failures, format('缺少索引: %s', v_missing));
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_trigger
        WHERE tgrelid = 'room_memberships'::regclass
          AND tgname = 'trg_sync_member_count'
          AND NOT tgisinternal
    ) THEN
        failures := array_append(failures, '缺少触发器 trg_sync_member_count');
    END IF;

    -- 6) id 默认值仍由 room_memberships_id_seq 生成（分区表不能用 BIGSERIAL，
    --    改用显式序列 + DEFAULT nextval；这里校验功能不变式：新行 ID 仍由该序列分配）
    SELECT column_default INTO v_default
    FROM information_schema.columns
    WHERE table_schema = current_schema()
      AND table_name = 'room_memberships'
      AND column_name = 'id';
    IF v_default IS NULL OR v_default NOT LIKE '%room_memberships_id_seq%' THEN
        failures := array_append(failures,
            format('room_memberships.id 默认值未绑定 room_memberships_id_seq（当前: %s）', coalesce(v_default, '<NULL>')));
    END IF;

    -- 7) Partition Pruning：等值查分区键时只应扫描 1 个分区。
    --    只统计"分区表名"（带闭合引号），避免把分区上的索引名（room_memberships_pN_*）也算进来。
    EXECUTE format(
        'EXPLAIN (FORMAT JSON) SELECT 1 FROM room_memberships WHERE room_id = %L',
        '!sto34b-pruning-check:example.org'
    ) INTO v_plan;

    v_hits := 0;
    FOR i IN 0..15 LOOP
        IF strpos(v_plan::text, format('"room_memberships_p%s"', i)) > 0 THEN
            v_hits := v_hits + 1;
        END IF;
    END LOOP;
    IF v_hits <> 1 THEN
        failures := array_append(failures,
            format('Partition Pruning 异常：等值查询命中 %s 个分区（期望 1）', v_hits));
    END IF;

    -- 汇总：有任一失败即抛错（配合 psql -v ON_ERROR_STOP=1 得到非 0 退出码）
    IF array_length(failures, 1) IS NOT NULL THEN
        RAISE EXCEPTION 'verify_room_memberships: % 项验收失败: %',
            array_length(failures, 1), array_to_string(failures, ' | ');
    END IF;

    RAISE NOTICE 'verify_room_memberships: OK（分区表, % 个分区, ONLY 行数=0, 约束/索引/触发器/序列/Partition Pruning 均通过）', v_parts;
END $$;
