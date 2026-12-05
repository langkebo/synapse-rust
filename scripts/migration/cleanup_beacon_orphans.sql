-- STO-21：清理 beacon_locations 中 beacon_info 已不存在的孤儿行，然后校验外键。
--
-- 使用方式（先在目标库重放基线，基线会以 NOT VALID 追加外键）：
--   psql "$DATABASE_URL" -f scripts/migration/cleanup_beacon_orphans.sql
--
-- 分批删除（每批 5000 行）以限制单条语句的内存与锁范围；脚本可重复执行。

DO $$
DECLARE
    deleted BIGINT;
BEGIN
    LOOP
        WITH victims AS (
            SELECT bl.ctid
            FROM beacon_locations bl
            WHERE NOT EXISTS (
                SELECT 1 FROM beacon_info bi WHERE bi.event_id = bl.beacon_info_id
            )
            LIMIT 5000
        )
        DELETE FROM beacon_locations bl
        USING victims v
        WHERE bl.ctid = v.ctid;

        GET DIAGNOSTICS deleted = ROW_COUNT;
        RAISE NOTICE 'cleanup_beacon_orphans: deleted % rows', deleted;
        EXIT WHEN deleted = 0;
    END LOOP;
END $$;

ALTER TABLE beacon_locations VALIDATE CONSTRAINT fk_beacon_locations_info;
