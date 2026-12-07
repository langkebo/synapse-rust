-- STO-34b 阶段 2：把存量库里的普通表 `events` 转换为
-- HASH(event_id) 16 分区表。
--
-- 使用方式（先确认目标库已应用当前基线）：
--   psql "$DATABASE_URL" -f scripts/migration/partition_events.sql
--
-- 幂等性：只在 `events` 仍是普通表（relkind='r'）时执行；
-- 若它已经是分区表（relkind='p'），脚本打印 NOTICE 后直接返回。
-- 若发现上次失败遗留的 `events_legacy`，直接报错要求人工检查，避免覆盖数据。
--
-- DESTRUCTIVE-REVIEW: 重建 `events` 全表（rename/copy/drop）；发布前备份路径
--   docs/runbook/DB_RESTORE_DRILL.md；回滚方式=恢复发布前备份。
--
-- ⚠️ 锁与时长：rename/drop 需要 AccessExclusiveLock，`INSERT ... SELECT` 与全部
--    索引重建在单个事务内完成，大表请在低峰期/维护窗口执行，并预留足够磁盘
--    （新表 + 索引 ≈ 旧表 + 索引）。
-- ⚠️ 数据前提：`redacted_by` 若存在指向不存在事件的孤儿引用，重建
--    `fk_events_redacted_by` 会失败；失败时脚本整体回滚，旧表不受影响。
--
-- 与基线的关系：
--   * 新库由 `migrations/00000000_unified_schema_v12.sql` 直接建成分区表；
--   * 存量库用本脚本一次性重建为分区表，之后重放基线只会走 `IF NOT EXISTS` 路径。
--
-- 为什么分区键是 event_id（HASH）而不是 room_id / origin_server_ts：
--   现有 `PK(event_id)`、4 个入向外键、自引用 `fk_events_redacted_by` 以及生产侧
--   `ON CONFLICT (event_id)` 都依赖 event_id 的全局唯一性。HASH(event_id) 让这些
--   对象逐字不变；代价是房间时间线按 room_id 查询会跨 16 分区走 MergeAppend。
--
-- 为什么必须显式重建：PostgreSQL 不支持 `ALTER TABLE ... PARTITION BY`，
-- 只能“建新表 → 迁数据 → 换名”。表被 rename 后，依赖它的对象仍按 OID 绑定旧表：
--   * 4 个入向外键（state_groups / event_to_state_groups / state_group_state /
--     event_search）会阻止 DROP 旧表 ⇒ 先 DROP、转换后按原定义重建；
--   * `rooms_summaries_mv`（及其下游 `public_room_directory`）按 OID 绑定旧表
--     ⇒ 先保存定义并 DROP，转换后按依赖顺序重建。
-- 脚本用 `pg_depend`/`pg_constraint` 动态收集，不硬编码视图名与外键名。
--
-- 索引：分区表不支持 `CREATE INDEX CONCURRENTLY`，脚本从旧表读取
-- `pg_get_indexdef()`（此时表名仍是 events），在新表上逐条同步重建；
-- 因此新增/调整索引时无需同步修改本脚本。

DO $$
DECLARE
    is_plain_table BOOLEAN;
    sequence_exists BOOLEAN;
    part_no INT;
    mv RECORD;
    idx RECORD;
    fk RECORD;
BEGIN
    SELECT EXISTS (
        SELECT 1
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relname = 'events'
          AND c.relkind = 'r'
          AND n.nspname = current_schema()
    ) INTO is_plain_table;

    IF NOT is_plain_table THEN
        RAISE NOTICE 'partition_events: events is not a plain table; nothing to do';
        RETURN;
    END IF;

    IF EXISTS (
        SELECT 1
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relname = 'events_legacy'
          AND n.nspname = current_schema()
    ) THEN
        RAISE EXCEPTION 'partition_events: events_legacy already exists; inspect/drop it before retrying';
    END IF;

    -- 0a) 收集依赖本表的物化视图（含传递依赖），保存定义与索引定义。
    --     depth = 依赖层级：越小越靠近本表（创建时先建小 depth，删除时先删大 depth）。
    CREATE TEMP TABLE _sto34b_event_mv_defs (
        mv_name TEXT PRIMARY KEY,
        viewdef TEXT NOT NULL,
        depth INT NOT NULL
    ) ON COMMIT DROP;

    CREATE TEMP TABLE _sto34b_event_mv_indexes (
        idx_name TEXT PRIMARY KEY,
        idxdef TEXT NOT NULL
    ) ON COMMIT DROP;

    INSERT INTO _sto34b_event_mv_defs (mv_name, viewdef, depth)
    WITH RECURSIVE dependants(mv_oid, mv_name, depth) AS (
        SELECT c.oid, c.relname, 1
        FROM pg_depend d
        JOIN pg_rewrite rw ON rw.oid = d.objid
        JOIN pg_class c ON c.oid = rw.ev_class
        WHERE d.refobjid = 'events'::regclass
          AND c.relkind = 'm'
          AND c.oid <> 'events'::regclass
        UNION
        SELECT c.oid, c.relname, dep.depth + 1
        FROM dependants dep
        JOIN pg_depend d ON d.refobjid = dep.mv_oid
        JOIN pg_rewrite rw ON rw.oid = d.objid
        JOIN pg_class c ON c.oid = rw.ev_class
        WHERE c.relkind = 'm'
          AND c.oid <> dep.mv_oid
    )
    SELECT c.relname, pg_get_viewdef(c.oid, true), MAX(dep.depth)
    FROM dependants dep
    JOIN pg_class c ON c.oid = dep.mv_oid
    GROUP BY c.relname, c.oid;

    INSERT INTO _sto34b_event_mv_indexes (idx_name, idxdef)
    SELECT ic.relname, pg_get_indexdef(i.indexrelid)
    FROM pg_index i
    JOIN pg_class ic ON ic.oid = i.indexrelid
    JOIN pg_class tc ON tc.oid = i.indrelid
    JOIN _sto34b_event_mv_defs m ON m.mv_name = tc.relname;

    -- 0b) 收集 events 上的全部非约束索引定义（在 rename 前读取，def 里的表名是 events）。
    --     PK/UNIQUE/EXCLUDE 的底层索引由约束负责重建，这里排除。
    CREATE TEMP TABLE _sto34b_event_indexes (
        idx_name TEXT PRIMARY KEY,
        idxdef TEXT NOT NULL
    ) ON COMMIT DROP;

    INSERT INTO _sto34b_event_indexes (idx_name, idxdef)
    SELECT ic.relname, pg_get_indexdef(i.indexrelid)
    FROM pg_index i
    JOIN pg_class ic ON ic.oid = i.indexrelid
    WHERE i.indrelid = 'events'::regclass
      AND NOT EXISTS (
          SELECT 1 FROM pg_constraint con
          WHERE con.conindid = i.indexrelid
            AND con.contype IN ('p', 'u', 'x')
      );

    -- 0c) 收集指着 events 的入向外键（自引用 fk_events_redacted_by 随旧表一起丢弃，
    --     不需在这里处理；转换后按基线重新添加）。
    CREATE TEMP TABLE _sto34b_event_inbound_fks (
        tbl_name TEXT NOT NULL,
        conname TEXT NOT NULL,
        condef TEXT NOT NULL,
        PRIMARY KEY (tbl_name, conname)
    ) ON COMMIT DROP;

    INSERT INTO _sto34b_event_inbound_fks (tbl_name, conname, condef)
    SELECT c.relname, con.conname, pg_get_constraintdef(con.oid)
    FROM pg_constraint con
    JOIN pg_class c ON c.oid = con.conrelid
    WHERE con.contype = 'f'
      AND con.confrelid = 'events'::regclass
      AND con.conrelid <> 'events'::regclass;

    -- 1) 先删依赖视图（大 depth 在前），避免 rename 后 DROP 旧表被依赖阻断。
    FOR mv IN SELECT mv_name FROM _sto34b_event_mv_defs ORDER BY depth DESC LOOP
        EXECUTE format('DROP MATERIALIZED VIEW IF EXISTS %I CASCADE', mv.mv_name);
    END LOOP;

    -- 2) 删除入向外键（否则 12) 的 DROP TABLE 会被这些依赖阻断）。
    FOR fk IN SELECT tbl_name, conname FROM _sto34b_event_inbound_fks LOOP
        EXECUTE format('ALTER TABLE %I DROP CONSTRAINT IF EXISTS %I', fk.tbl_name, fk.conname);
    END LOOP;

    -- 3) 旧表改名，让 `events` 这个名字空出来。
    ALTER TABLE events RENAME TO events_legacy;

    -- 4) 释放全局唯一的索引名：分区表稍后要用同名索引重建。
    --    PK 的底层索引名与约束名相同，必须先 DROP CONSTRAINT。
    --    注意顺序：自引用 fk_events_redacted_by 依赖 PK 的索引，必须先删外键。
    ALTER TABLE events_legacy DROP CONSTRAINT IF EXISTS fk_events_redacted_by;
    ALTER TABLE events_legacy DROP CONSTRAINT IF EXISTS fk_events_room;
    ALTER TABLE events_legacy DROP CONSTRAINT IF EXISTS pk_events;
    FOR idx IN SELECT idx_name FROM _sto34b_event_indexes LOOP
        EXECUTE format('DROP INDEX IF EXISTS %I.%I', current_schema(), idx.idx_name);
    END LOOP;

    -- 5) 建分区父表：列定义/默认值/CHECK/NOT NULL/注释与旧表逐字对齐。
    --    注意 `INCLUDING CONSTRAINTS` 只复制 CHECK 与 NOT NULL，不复制 PK/FK，
    --    这正是我们需要的（主键会在 8) 显式建立）。
    CREATE TABLE events (
        LIKE events_legacy
        INCLUDING DEFAULTS
        INCLUDING CONSTRAINTS
        INCLUDING STORAGE
        INCLUDING COMMENTS
    ) PARTITION BY HASH (event_id);

    -- 6) 16 个 HASH 分区（与基线、schema 契约测试一致）。
    FOR part_no IN 0..15 LOOP
        EXECUTE format(
            'CREATE TABLE events_p%s PARTITION OF events '
            'FOR VALUES WITH (MODULUS 16, REMAINDER %s)',
            part_no, part_no
        );
    END LOOP;

    -- 7) 迁数据。此时新表尚未建触发器，不会把历史行重复写入 event_search。
    INSERT INTO events SELECT * FROM events_legacy;

    -- 8) 约束：PK(event_id) 包含分区键，HASH 分区下合法；FK 与基线逐字一致。
    ALTER TABLE events
        ADD CONSTRAINT pk_events PRIMARY KEY (event_id),
        ADD CONSTRAINT fk_events_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE,
        ADD CONSTRAINT fk_events_redacted_by FOREIGN KEY (redacted_by) REFERENCES events(event_id) ON DELETE SET NULL;

    -- 9) 索引（从旧表读取的定义逐条重建；分区父表上的索引会自动传播到 16 个子分区）。
    FOR idx IN SELECT idxdef FROM _sto34b_event_indexes LOOP
        EXECUTE idx.idxdef;
    END LOOP;

    -- 10) 触发器（函数由基线定义）。必须在数据迁完之后建，避免重复写入 event_search。
    DROP TRIGGER IF EXISTS trg_event_search_insert ON events;
    CREATE TRIGGER trg_event_search_insert
        AFTER INSERT ON events
        FOR EACH ROW
        WHEN (NEW.event_type IN ('m.room.message', 'm.room.name', 'm.room.topic'))
        EXECUTE FUNCTION sync_event_search();

    DROP TRIGGER IF EXISTS trg_event_search_update ON events;
    CREATE TRIGGER trg_event_search_update
        AFTER UPDATE ON events
        FOR EACH ROW
        WHEN (OLD.content IS DISTINCT FROM NEW.content
              OR OLD.is_redacted IS DISTINCT FROM NEW.is_redacted
              OR OLD.event_type IS DISTINCT FROM NEW.event_type)
        EXECUTE FUNCTION sync_event_search();

    -- 11) 确保 CHECK 约束是“已验证”状态（LIKE 复制过来的一般已是 VALID）。
    IF EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'ck_events_event_id_format'
          AND conrelid = 'events'::regclass
    ) THEN
        ALTER TABLE events VALIDATE CONSTRAINT ck_events_event_id_format;
    END IF;

    -- 12) 序列归属：先摘掉旧表的归属，否则 DROP 旧表会级联删除序列。
    SELECT EXISTS (
        SELECT 1 FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relname = 'events_stream_ordering_seq'
          AND c.relkind = 'S'
          AND n.nspname = current_schema()
    ) INTO sequence_exists;

    IF sequence_exists THEN
        ALTER SEQUENCE events_stream_ordering_seq OWNED BY NONE;
    END IF;

    DROP TABLE events_legacy;

    IF sequence_exists THEN
        ALTER SEQUENCE events_stream_ordering_seq OWNED BY events.stream_ordering;

        IF EXISTS (SELECT 1 FROM events) THEN
            PERFORM setval(
                'events_stream_ordering_seq',
                GREATEST(
                    (SELECT MAX(stream_ordering) FROM events),
                    (SELECT last_value FROM events_stream_ordering_seq)
                )
            );
        END IF;
    END IF;

    -- 13) 按原定义重建入向外键（此时 events 已有 PK(event_id)）。
    FOR fk IN SELECT tbl_name, conname, condef FROM _sto34b_event_inbound_fks LOOP
        EXECUTE format('ALTER TABLE %I ADD CONSTRAINT %I %s', fk.tbl_name, fk.conname, fk.condef);
    END LOOP;

    -- 14) 按依赖顺序重建物化视图并回填数据，再重建其索引。
    FOR mv IN SELECT mv_name, viewdef FROM _sto34b_event_mv_defs ORDER BY depth ASC LOOP
        EXECUTE format('CREATE MATERIALIZED VIEW %I AS %s', mv.mv_name, mv.viewdef);
    END LOOP;

    FOR idx IN SELECT idxdef FROM _sto34b_event_mv_indexes LOOP
        EXECUTE idx.idxdef;
    END LOOP;

    RAISE NOTICE 'partition_events: events converted to 16 HASH(event_id) partitions';
END $$;
