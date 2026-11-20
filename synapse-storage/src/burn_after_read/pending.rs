use super::*;
use synapse_common::current_timestamp_millis;

impl BurnAfterReadStorage {
    /// See [`schedule_burn`].
    pub async fn schedule_burn(
        &self,
        user_id: &str,
        room_id: &str,
        event_id: &str,
        delete_ts: i64,
    ) -> Result<BurnPendingRow, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            BurnPendingRow,
            r"
            INSERT INTO burn_after_read_pending (user_id, room_id, event_id, created_ts, delete_ts)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (user_id, room_id, event_id) DO UPDATE SET
                delete_ts = LEAST(burn_after_read_pending.delete_ts, EXCLUDED.delete_ts)
            RETURNING id, user_id, room_id, event_id, created_ts, delete_ts, is_processed,
                      retry_count, last_error, is_dead_letter
            ",
            user_id,
            room_id,
            event_id,
            now,
            delete_ts,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`cancel_burn`].
    pub async fn cancel_burn(&self, user_id: &str, room_id: &str, event_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            UPDATE burn_after_read_pending
            SET is_processed = TRUE
            WHERE user_id = $1 AND room_id = $2 AND event_id = $3 AND is_processed = FALSE
            ",
            user_id,
            room_id,
            event_id,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`get_pending_burns`].
    pub async fn get_pending_burns(&self, user_id: &str, room_id: &str) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        let rows = sqlx::query_as!(
            BurnPendingRow,
            r"
            SELECT id, user_id, room_id, event_id, created_ts, delete_ts, is_processed,
                   retry_count, last_error, is_dead_letter
            FROM burn_after_read_pending
            WHERE user_id = $1 AND room_id = $2 AND is_processed = FALSE
            ORDER BY delete_ts ASC, id ASC
            ",
            user_id,
            room_id,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`get_processed_burns`].
    ///
    /// 用 `query_as!` 静态校验：SQL 文本是固定的，走编译期描述才能在列/类型漂移时
    /// 直接编译失败。早前为"免去 `.sqlx` 重生成"而写成运行期 `query_as`，代价是这条
    /// 查询脱离校验面（且生产动态 SQL 棘轮把字面量实参记为债务）。
    pub async fn get_processed_burns(
        &self,
        user_id: &str,
        room_id: &str,
        min_delete_ts: i64,
    ) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        sqlx::query_as!(
            BurnPendingRow,
            r"
            SELECT p.id, p.user_id, p.room_id, p.event_id, p.created_ts, p.delete_ts,
                   p.is_processed, p.retry_count, p.last_error, p.is_dead_letter
            FROM burn_after_read_pending p
            INNER JOIN burn_after_read_log l
                ON l.user_id = p.user_id AND l.event_id = p.event_id
            WHERE p.user_id = $1
              AND p.room_id = $2
              AND p.is_processed = TRUE
              AND p.delete_ts >= $3
            ORDER BY p.delete_ts ASC, p.id ASC
            ",
            user_id,
            room_id,
            min_delete_ts,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`purge_processed_burns`].
    pub async fn purge_processed_burns(&self, cutoff_ts: i64) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(
            r"
            DELETE FROM burn_after_read_pending
            WHERE (is_processed = TRUE OR is_dead_letter = TRUE)
              AND delete_ts < $1
            ",
            cutoff_ts,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// See [`purge_burn_log`].
    pub async fn purge_burn_log(&self, cutoff_ts: i64) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!("DELETE FROM burn_after_read_log WHERE burned_ts < $1", cutoff_ts)
            .execute(&*self.pool)
            .await?;

        Ok(result.rows_affected())
    }

    /// See [`get_expired_burns`].
    /// Excludes dead-letter rows to bound retry storms on persistently-failing rows.
    pub async fn get_expired_burns(&self, now_ms: i64) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        let rows = sqlx::query_as!(
            BurnPendingRow,
            r"
            SELECT id, user_id, room_id, event_id, created_ts, delete_ts, is_processed,
                   retry_count, last_error, is_dead_letter
            FROM burn_after_read_pending
            WHERE delete_ts <= $1
              AND is_processed = FALSE
              AND is_dead_letter = FALSE
            ORDER BY delete_ts ASC, id ASC
            ",
            now_ms,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`mark_burn_processed`].
    pub async fn mark_burn_processed(&self, id: i64) -> Result<(), sqlx::Error> {
        sqlx::query!(
            "UPDATE burn_after_read_pending SET is_processed = TRUE WHERE id = $1 AND is_processed = FALSE",
            id,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`mark_burn_processed_batch`].
    pub async fn mark_burn_processed_batch(&self, ids: &[i64]) -> Result<(), sqlx::Error> {
        if ids.is_empty() {
            return Ok(());
        }
        sqlx::query!(
            "UPDATE burn_after_read_pending SET is_processed = TRUE WHERE id = ANY($1) AND is_processed = FALSE",
            ids,
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// Increment retry_count by 1 and set last_error for a list of burn IDs.
    /// Used when the redact+create steps succeed but a subsequent step (mark_processed
    /// or log_burned) fails: the row is left in unprocessed state for the next sweep
    /// and we want to count how many times we've already retried it.
    pub async fn increment_retry_count(&self, ids: &[i64], last_error: &str) -> Result<(), sqlx::Error> {
        if ids.is_empty() {
            return Ok(());
        }
        sqlx::query!(
            r"
            UPDATE burn_after_read_pending
            SET retry_count = retry_count + 1,
                last_error = $2
            WHERE id = ANY($1) AND is_processed = FALSE
            ",
            ids,
            last_error,
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// Mark a list of burn IDs as dead letters. The scanner will exclude these rows.
    /// Called when retry_count has reached the maximum allowed threshold.
    pub async fn mark_dead_letter(&self, ids: &[i64]) -> Result<(), sqlx::Error> {
        if ids.is_empty() {
            return Ok(());
        }
        sqlx::query!(
            r"
            UPDATE burn_after_read_pending
            SET is_dead_letter = TRUE,
                last_error = COALESCE(last_error, '') || ' [moved to dead-letter]'
            WHERE id = ANY($1) AND is_processed = FALSE
            ",
            ids,
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }
}
