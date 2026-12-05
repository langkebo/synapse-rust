//! STO-21：有界清理到期 beacon。
//!
//! 拆到子模块以守住 `beacon.rs` 的文件行数棘轮，并让 SQL 走静态宏
//! （`sqlx::query!`）以满足 SQLx 动态 SQL 棘轮。

use super::*;

impl BeaconStorage {
    /// See [`cleanup_expired_beacons`](BeaconStorage::cleanup_expired_beacons).
    ///
    /// 每批 1000 行：到期 beacon 可能一次积压数万行，单条无上限 `DELETE`
    /// 会长时间持锁并放大 WAL，拖慢同期信标写入。循环直到不足一批。
    pub async fn cleanup_expired_beacons(&self) -> Result<u64, sqlx::Error> {
        const BATCH_SIZE: i64 = 1000;

        let now = current_timestamp_millis();
        let mut total = 0u64;

        loop {
            let result = sqlx::query!(
                r#"
                DELETE FROM beacon_info
                WHERE id IN (
                    SELECT id FROM beacon_info
                    WHERE expires_at IS NOT NULL AND expires_at < $1
                    ORDER BY id
                    LIMIT $2
                )
                "#,
                now,
                BATCH_SIZE,
            )
            .execute(&*self.pool)
            .await?;

            let deleted = result.rows_affected();
            total += deleted;
            if deleted < BATCH_SIZE as u64 {
                break;
            }
        }

        Ok(total)
    }
}
