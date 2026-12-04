//! Dead-letter observability and manual replay (B36).
//!
//! 阅后即焚有两条死信通道，这里提供管理端可见列与重放所需的存储方法：
//!
//! * `burn_after_read_pending.is_dead_letter`：作者确实缺失、sweep 永远无法
//!   撤回的待焚毁行（列表在 [`super::pending`]，重放在本文文件）。
//! * `burn_events.state = 'media_purge_failed'`：媒体清理在内存退避预算耗尽后
//!   落入的终态；内存表随进程重启清空，因此必须能从库里查出来并重放。

use super::BurnAfterReadStorage;

impl BurnAfterReadStorage {
    /// 管理端可见的媒体清理死信（`media_purge_failed` 登记行）。
    ///
    /// 列表只给 `event_id`：运维不需要媒体 URL 就能定位并重放。
    /// `room_id` 非空时只列该会话的死信。
    pub async fn list_dead_letter_media_events(
        &self,
        limit: i64,
        room_id: Option<&str>,
    ) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar!(
            r"
            SELECT event_id
            FROM burn_events
            WHERE state = 'media_purge_failed'
              AND ($2::text IS NULL OR room_id = $2)
            ORDER BY created_at ASC
            LIMIT $1
            ",
            limit,
            room_id,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// 把媒体清理死信重新放回清理队列。
    ///
    /// 只把登记状态从 `media_purge_failed` 改回 `redacted`——`list_media_purge_due`
    /// 正是以 `e.state = 'redacted'` 为条件，重放后下一轮媒体清理会重新扫到它。
    /// 返回实际重放的行数。
    pub async fn requeue_dead_letter_media_events(&self, limit: i64) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(
            r"
            UPDATE burn_events
            SET state = 'redacted'
            WHERE event_id IN (
                SELECT event_id
                FROM burn_events
                WHERE state = 'media_purge_failed'
                ORDER BY created_at ASC
                LIMIT $1
            )
            ",
            limit,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }
}
