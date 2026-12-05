-- STO-16：清理 thread_subscriptions 中房间/用户已删除的孤儿行，然后校验外键。
--
-- 使用方式（先在目标库重放基线，基线会以 NOT VALID 追加外键）：
--   psql "$DATABASE_URL" -f scripts/migration/cleanup_thread_orphans.sql
--
-- 分批删除（每批 5000 行）以限制单条语句的内存与锁范围；脚本可重复执行。
-- 外键是 ON DELETE CASCADE，新产生的孤儿会随父行删除自动消失，因此本脚本
-- 只需处理加约束之前的历史数据。

DO $$
DECLARE
    deleted BIGINT;
BEGIN
    LOOP
        WITH victims AS (
            SELECT ts.ctid
            FROM thread_subscriptions ts
            WHERE NOT EXISTS (SELECT 1 FROM rooms r WHERE r.room_id = ts.room_id)
               OR NOT EXISTS (SELECT 1 FROM users u WHERE u.user_id = ts.user_id)
            LIMIT 5000
        )
        DELETE FROM thread_subscriptions ts
        USING victims v
        WHERE ts.ctid = v.ctid;

        GET DIAGNOSTICS deleted = ROW_COUNT;
        RAISE NOTICE 'cleanup_thread_orphans: deleted % rows', deleted;
        EXIT WHEN deleted = 0;
    END LOOP;
END $$;

ALTER TABLE thread_subscriptions VALIDATE CONSTRAINT fk_thread_subscriptions_room;
ALTER TABLE thread_subscriptions VALIDATE CONSTRAINT fk_thread_subscriptions_user;
