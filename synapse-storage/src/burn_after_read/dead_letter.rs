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
    /// B40：`room_id` / `user_id`（`burn_events.sender`）精确过滤，
    /// `(after_created_at, after_event_id)` 是 `created_at, event_id` 升序的
    /// 复合游标（`after_event_id` 缺省为空串，可只按时间翻页）。媒体死信只有
    /// `media_purge_failed` 一个终态，因此没有失败原因维度的过滤。
    pub async fn list_dead_letter_media_events(
        &self,
        limit: i64,
        room_id: Option<&str>,
        user_id: Option<&str>,
        after_created_at: Option<i64>,
        after_event_id: Option<&str>,
    ) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar!(
            r"
            SELECT event_id
            FROM burn_events
            WHERE state = 'media_purge_failed'
              AND ($2::text IS NULL OR room_id = $2)
              AND ($3::text IS NULL OR sender = $3)
              AND ($4::bigint IS NULL OR (created_at, event_id) > ($4, COALESCE($5, '')))
            ORDER BY created_at ASC, event_id ASC
            LIMIT $1
            ",
            limit,
            room_id,
            user_id,
            after_created_at,
            after_event_id,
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
