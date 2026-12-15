//! F4：非活跃房间的 `leave` 成员墓碑分批清理（静态 SQL）。

use super::RetentionStorage;

/// 单批删除上限，避免单条 DELETE 长时间持锁。
const MEMBERSHIP_TOMBSTONE_BATCH_SIZE: i64 = 1_000;

impl RetentionStorage {
    /// 分批删除 `updated_ts < cutoff_ts` 的 `leave` 成员墓碑，返回实际删除行数。
    ///
    /// 仅命中同时满足以下条件的行：
    /// * `membership = 'leave'`（`join` / `invite` / `ban` 永不清）；
    /// * 房间当前没有任何 `join` 成员（唯一键 `(room_id, user_id)` 保证同用户不会并存 join 行）；
    /// * 房间没有 `origin_server_ts >= cutoff_ts` 的近期事件。
    ///
    /// TTL 为 0 时应由调用方直接短路，不得调用本方法（保证零查询）。
    pub async fn delete_membership_tombstones_before(&self, cutoff_ts: i64) -> Result<u64, sqlx::Error> {
        let mut total = 0_u64;
        loop {
            let deleted = sqlx::query!(
                r#"
                DELETE FROM room_memberships AS m
                USING (
                    SELECT c.room_id, c.user_id
                    FROM room_memberships AS c
                    WHERE c.membership = 'leave'
                      AND c.updated_ts < $1
                      AND NOT EXISTS (
                          SELECT 1 FROM room_memberships AS j
                          WHERE j.room_id = c.room_id AND j.membership = 'join'
                      )
                      AND NOT EXISTS (
                          SELECT 1 FROM events AS e
                          WHERE e.room_id = c.room_id AND e.origin_server_ts >= $1
                      )
                    ORDER BY c.room_id, c.user_id
                    LIMIT $2
                ) AS victims
                WHERE m.room_id = victims.room_id
                  AND m.user_id = victims.user_id
                  AND m.membership = 'leave'
                  AND m.updated_ts < $1
                "#,
                cutoff_ts,
                MEMBERSHIP_TOMBSTONE_BATCH_SIZE,
            )
            .execute(&*self.pool)
            .await?
            .rows_affected();

            total += deleted;
            if deleted < MEMBERSHIP_TOMBSTONE_BATCH_SIZE as u64 {
                break;
            }
        }

        Ok(total)
    }
}

#[cfg(test)]
mod db_tests;
