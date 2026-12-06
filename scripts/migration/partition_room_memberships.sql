-- STO-34b 阶段 1：把存量库里的普通表 `room_memberships` 转换为
-- HASH(room_id) 16 分区表。
--
-- 使用方式（先确认目标库已应用当前基线）：
--   psql "$DATABASE_URL" -f scripts/migration/partition_room_memberships.sql
--
-- 幂等性：只在 `room_memberships` 仍是普通表（relkind='r'）时执行；
-- 若它已经是分区表（relkind='p'），脚本打印 NOTICE 后直接返回。
--
-- DESTRUCTIVE-REVIEW: 重建 `room_memberships` 全表（rename/copy/drop）；发布前备份路径
--   docs/runbook/DB_RESTORE_DRILL.md；回滚方式=恢复发布前备份。
--
-- 与基线的关系：
--   * 新库由 `migrations/00000000_unified_schema_v12.sql` 直接建成分区表；
--   * 存量库用本脚本一次性重建为分区表，之后重放基线只会走 `IF NOT EXISTS` 路径，
--     不会重复建对象（唯一会重新执行的是 DROP/CREATE TRIGGER 与 CHECK 的 VALIDATE）。
--
-- 为什么必须显式重建：PostgreSQL 不支持 `ALTER TABLE ... PARTITION BY`，
-- 只能“建新表 → 迁数据 → 换名”。分区表的主键必须包含分区键，因此主键从
-- 旧的 `(id)` 改为 `(room_id, id)`；`UNIQUE(room_id, user_id)` 天然包含分区键，保持不变。
--
-- ⚠️ 表被 rename 后，依赖它的对象（本 schema 的 `rooms_summaries_mv` 及其下游
--    `public_room_directory`）仍按 OID 绑定旧表 ⇒ 必须在转换前保存定义并 DROP，
--    转换后按依赖顺序重建。脚本用 `pg_depend` 递归收集，不硬编码视图名。
--
-- ⚠️ 迁移期间会持有 `room_memberships` 的 AccessExclusiveLock（rename/drop），
--    请在低峰期执行；建议先做逻辑备份（见 docs/runbook/DB_RESTORE_DRILL.md）。

DO $$
DECLARE
    is_plain_table BOOLEAN;
    sequence_exists BOOLEAN;
    part_no INT;
    mv RECORD;
    idx RECORD;
BEGIN
    SELECT EXISTS (
        SELECT 1
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relname = 'room_memberships'
          AND c.relkind = 'r'
          AND n.nspname = current_schema()
    ) INTO is_plain_table;

    IF NOT is_plain_table THEN
        RAISE NOTICE 'partition_room_memberships: room_memberships is not a plain table; nothing to do';
        RETURN;
    END IF;

    IF EXISTS (
        SELECT 1
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relname = 'room_memberships_legacy'
          AND n.nspname = current_schema()
    ) THEN
        RAISE EXCEPTION 'partition_room_memberships: room_memberships_legacy already exists; inspect/drop it before retrying';
    END IF;

    -- 0) 收集依赖本表的物化视图（含传递依赖），保存定义与索引定义。
    --    depth = 依赖层级：越小越靠近本表（创建时先建小 depth，删除时先删大 depth）。
    CREATE TEMP TABLE _sto34b_mv_defs (
        mv_name TEXT PRIMARY KEY,
        viewdef TEXT NOT NULL,
        depth INT NOT NULL
    ) ON COMMIT DROP;

    CREATE TEMP TABLE _sto34b_mv_indexes (
        idx_name TEXT PRIMARY KEY,
        idxdef TEXT NOT NULL
    ) ON COMMIT DROP;

    INSERT INTO _sto34b_mv_defs (mv_name, viewdef, depth)
    WITH RECURSIVE dependants(mv_oid, mv_name, depth) AS (
        SELECT c.oid, c.relname, 1
        FROM pg_depend d
        JOIN pg_rewrite rw ON rw.oid = d.objid
        JOIN pg_class c ON c.oid = rw.ev_class
        WHERE d.refobjid = 'room_memberships'::regclass
          AND c.relkind = 'm'
          AND c.oid <> 'room_memberships'::regclass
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

    INSERT INTO _sto34b_mv_indexes (idx_name, idxdef)
    SELECT ic.relname, pg_get_indexdef(i.indexrelid)
    FROM pg_index i
    JOIN pg_class ic ON ic.oid = i.indexrelid
    JOIN pg_class tc ON tc.oid = i.indrelid
    JOIN _sto34b_mv_defs m ON m.mv_name = tc.relname;

    -- 1) 先删依赖视图（大 depth 在前），避免 rename 后 DROP 旧表被依赖阻断。
    FOR mv IN SELECT mv_name FROM _sto34b_mv_defs ORDER BY depth DESC LOOP
        EXECUTE format('DROP MATERIALIZED VIEW IF EXISTS %I CASCADE', mv.mv_name);
    END LOOP;

    -- 2) 旧表改名，让 `room_memberships` 这个名字空出来。
    ALTER TABLE room_memberships RENAME TO room_memberships_legacy;

    -- 3) 释放全局唯一的索引名：分区表稍后要用同名索引重建。
    --    PK / UNIQUE 约束的底层索引名与约束名相同，必须先 DROP CONSTRAINT。
    ALTER TABLE room_memberships_legacy DROP CONSTRAINT IF EXISTS pk_room_memberships;
    ALTER TABLE room_memberships_legacy DROP CONSTRAINT IF EXISTS uq_room_memberships_room_user;
    DROP INDEX IF EXISTS idx_room_memberships_room;
    DROP INDEX IF EXISTS idx_room_memberships_user;
    DROP INDEX IF EXISTS idx_room_memberships_membership;
    DROP INDEX IF EXISTS idx_room_memberships_user_membership;
    DROP INDEX IF EXISTS idx_room_memberships_joined;
    DROP INDEX IF EXISTS idx_room_memberships_user_status;
    DROP INDEX IF EXISTS idx_room_memberships_room_status;
    DROP INDEX IF EXISTS idx_memberships_user_room;

    -- 4) 建分区父表：列定义/默认值/CHECK/NOT NULL/注释与旧表逐字对齐。
    --    注意 `INCLUDING CONSTRAINTS` 只复制 CHECK 与 NOT NULL，不复制 PK/UNIQUE，
    --    这正是我们需要的（旧的单列主键在分区表上非法）。
    CREATE TABLE room_memberships (
        LIKE room_memberships_legacy
        INCLUDING DEFAULTS
        INCLUDING CONSTRAINTS
        INCLUDING STORAGE
        INCLUDING COMMENTS
    ) PARTITION BY HASH (room_id);

    -- 5) 16 个 HASH 分区（与基线、schema 契约测试一致）。
    FOR part_no IN 0..15 LOOP
        EXECUTE format(
            'CREATE TABLE room_memberships_p%s PARTITION OF room_memberships '
            'FOR VALUES WITH (MODULUS 16, REMAINDER %s)',
            part_no, part_no
        );
    END LOOP;

    -- 6) 迁数据。此时新表尚未建触发器，不会把历史行重复计入 room_summaries。
    INSERT INTO room_memberships SELECT * FROM room_memberships_legacy;

    -- 7) 约束：主键必须包含分区键 ⇒ (room_id, id)。
    ALTER TABLE room_memberships
        ADD CONSTRAINT pk_room_memberships PRIMARY KEY (room_id, id),
        ADD CONSTRAINT uq_room_memberships_room_user UNIQUE (room_id, user_id),
        ADD CONSTRAINT fk_room_memberships_room FOREIGN KEY (room_id) REFERENCES rooms(room_id) ON DELETE CASCADE,
        ADD CONSTRAINT fk_room_memberships_user FOREIGN KEY (user_id) REFERENCES users(user_id) ON DELETE CASCADE;

    -- 8) 索引（与基线逐条一致；分区父表上的索引会自动传播到 16 个子分区）。
    CREATE INDEX idx_room_memberships_room ON room_memberships(room_id);
    CREATE INDEX idx_room_memberships_user ON room_memberships(user_id);
    CREATE INDEX idx_room_memberships_membership ON room_memberships(membership);
    CREATE INDEX idx_room_memberships_user_membership ON room_memberships(user_id, membership);
    CREATE INDEX idx_room_memberships_joined ON room_memberships(user_id, room_id) WHERE membership = 'join';
    CREATE INDEX idx_room_memberships_user_status ON room_memberships(user_id, membership, joined_ts DESC);
    CREATE INDEX idx_room_memberships_room_status ON room_memberships(room_id, membership);
    CREATE INDEX idx_memberships_user_room ON room_memberships(user_id, room_id);

    -- 9) 触发器（函数由基线定义）。必须在数据迁完之后建，避免重复累计成员数。
    DROP TRIGGER IF EXISTS trg_sync_member_count ON room_memberships;
    CREATE TRIGGER trg_sync_member_count
    AFTER INSERT OR UPDATE OR DELETE ON room_memberships
    FOR EACH ROW EXECUTE FUNCTION sync_room_member_count();

    -- 10) 确保 CHECK 约束是“已验证”状态（LIKE 复制过来的可能仍是 NOT VALID）。
    IF EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'ck_room_memberships_valid'
          AND conrelid = 'room_memberships'::regclass
    ) THEN
        ALTER TABLE room_memberships VALIDATE CONSTRAINT ck_room_memberships_valid;
    END IF;

    -- 11) 序列归属：从旧表转给新表，否则 DROP 旧表会级联删除序列。
    SELECT EXISTS (
        SELECT 1 FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relname = 'room_memberships_id_seq'
          AND c.relkind = 'S'
          AND n.nspname = current_schema()
    ) INTO sequence_exists;

    IF sequence_exists THEN
        ALTER SEQUENCE room_memberships_id_seq OWNED BY room_memberships.id;

        IF EXISTS (SELECT 1 FROM room_memberships) THEN
            PERFORM setval(
                'room_memberships_id_seq',
                GREATEST(
                    (SELECT MAX(id) FROM room_memberships),
                    (SELECT last_value FROM room_memberships_id_seq)
                )
            );
        END IF;
    END IF;

    -- 12) 删除旧表（其索引/触发器随之消失）。
    DROP TABLE room_memberships_legacy;

    -- 13) 按依赖顺序重建物化视图并回填数据，再重建其索引。
    FOR mv IN SELECT mv_name, viewdef FROM _sto34b_mv_defs ORDER BY depth ASC LOOP
        EXECUTE format('CREATE MATERIALIZED VIEW %I AS %s', mv.mv_name, mv.viewdef);
    END LOOP;

    FOR idx IN SELECT idxdef FROM _sto34b_mv_indexes LOOP
        EXECUTE idx.idxdef;
    END LOOP;

    RAISE NOTICE 'partition_room_memberships: room_memberships converted to 16 HASH(room_id) partitions';
END $$;
