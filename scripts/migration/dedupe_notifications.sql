-- STO-33：清理 notifications 中历史遗留的重复未读行。
--
-- 基线只保留部分唯一索引 `uq_notifications_user_event_unread`，去重 DML 从基线
-- 移到本脚本按需手动执行：
--   psql "$DATABASE_URL" -f scripts/migration/dedupe_notifications.sql
--
-- 同一 (user_id, event_id) 只保留 id 最小的一条未读行；脚本可重复执行。

WITH ranked AS (
    SELECT id,
           row_number() OVER (PARTITION BY user_id, event_id ORDER BY id) AS rn
    FROM notifications
    WHERE COALESCE(is_read, FALSE) = FALSE
      AND event_id IS NOT NULL
)
DELETE FROM notifications n
USING ranked r
WHERE n.id = r.id
  AND r.rn > 1;
