-- 2-R1：清理 event_receipts / event_receipts_stream / notifications 中
-- rooms 或 users 已不存在的孤儿行，然后校验外键。
--
-- 使用方式（先在目标库重放基线，基线会以 NOT VALID 追加外键）：
--   psql "$DATABASE_URL" -f scripts/migration/cleanup_receipt_notifications_orphans.sql
--
-- 分批删除（每批 5000 行）以限制单条语句的内存与锁范围；脚本可重复执行。
-- 外键是 ON DELETE CASCADE，新产生的孤儿会随父行删除自动消失，因此本脚本只需
-- 处理加约束之前的历史数据。

DO $$
DECLARE
    deleted BIGINT;
BEGIN
    LOOP
        WITH victims AS (
            SELECT r.ctid
            FROM event_receipts r
            WHERE (
                    r.room_id IS NOT NULL
                    AND NOT EXISTS (SELECT 1 FROM rooms rm WHERE rm.room_id = r.room_id)
                )
               OR NOT EXISTS (SELECT 1 FROM users u WHERE u.user_id = r.user_id)
            LIMIT 5000
        )
        DELETE FROM event_receipts r
        USING victims v
        WHERE r.ctid = v.ctid;

        GET DIAGNOSTICS deleted = ROW_COUNT;
        RAISE NOTICE 'cleanup_receipt_notifications_orphans: event_receipts deleted % rows', deleted;
        EXIT WHEN deleted = 0;
    END LOOP;

    LOOP
        WITH victims AS (
            SELECT r.ctid
            FROM event_receipts_stream r
            WHERE (
                    r.room_id IS NOT NULL
                    AND NOT EXISTS (SELECT 1 FROM rooms rm WHERE rm.room_id = r.room_id)
                )
               OR NOT EXISTS (SELECT 1 FROM users u WHERE u.user_id = r.user_id)
            LIMIT 5000
        )
        DELETE FROM event_receipts_stream r
        USING victims v
        WHERE r.ctid = v.ctid;

        GET DIAGNOSTICS deleted = ROW_COUNT;
        RAISE NOTICE 'cleanup_receipt_notifications_orphans: event_receipts_stream deleted % rows', deleted;
        EXIT WHEN deleted = 0;
    END LOOP;

    LOOP
        WITH victims AS (
            SELECT n.ctid
            FROM notifications n
            WHERE (
                    n.room_id IS NOT NULL
                    AND NOT EXISTS (SELECT 1 FROM rooms rm WHERE rm.room_id = n.room_id)
                )
               OR NOT EXISTS (SELECT 1 FROM users u WHERE u.user_id = n.user_id)
            LIMIT 5000
        )
        DELETE FROM notifications n
        USING victims v
        WHERE n.ctid = v.ctid;

        GET DIAGNOSTICS deleted = ROW_COUNT;
        RAISE NOTICE 'cleanup_receipt_notifications_orphans: notifications deleted % rows', deleted;
        EXIT WHEN deleted = 0;
    END LOOP;
END $$;

ALTER TABLE event_receipts VALIDATE CONSTRAINT fk_event_receipts_room;
ALTER TABLE event_receipts VALIDATE CONSTRAINT fk_event_receipts_user;
ALTER TABLE event_receipts_stream VALIDATE CONSTRAINT fk_event_receipts_stream_room;
ALTER TABLE event_receipts_stream VALIDATE CONSTRAINT fk_event_receipts_stream_user;
ALTER TABLE notifications VALIDATE CONSTRAINT fk_notifications_room;
ALTER TABLE notifications VALIDATE CONSTRAINT fk_notifications_user;
