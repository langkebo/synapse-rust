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

    /// See [`BurnAfterReadStoreApi::finalize_expired_batch`].
    ///
    /// One data-modifying CTE statement so the audit log, the redaction-job
    /// enqueue, the `processed` marks and the dead-letter marks commit together
    /// or not at all.
    pub async fn finalize_expired_batch(
        &self,
        log_entries: &[(String, String, String, i64)],
        processed_ids: &[i64],
        jobs: &[BurnRedactionJobSpec],
        dead_letter_ids: &[i64],
    ) -> Result<(), sqlx::Error> {
        let log_user_ids: Vec<String> = log_entries.iter().map(|e| e.0.clone()).collect();
        let log_room_ids: Vec<String> = log_entries.iter().map(|e| e.1.clone()).collect();
        let log_event_ids: Vec<String> = log_entries.iter().map(|e| e.2.clone()).collect();
        let log_burned_ts: Vec<i64> = log_entries.iter().map(|e| e.3).collect();
        let job_event_ids: Vec<String> = jobs.iter().map(|j| j.event_id.clone()).collect();
        let job_room_ids: Vec<String> = jobs.iter().map(|j| j.room_id.clone()).collect();
        let job_senders: Vec<String> = jobs.iter().map(|j| j.sender.clone()).collect();
        let job_due_ts: Vec<i64> = jobs.iter().map(|j| j.due_ts).collect();
        let processed: Vec<i64> = processed_ids.to_vec();
        let dead_letters: Vec<i64> = dead_letter_ids.to_vec();
        let created_at = current_timestamp_millis();

        // 数据修改型 CTE：最终 `SELECT` 只为让语句可静态校验，结果丢弃。
        let _done = sqlx::query_scalar!(
            r"
            WITH logged AS (
                INSERT INTO burn_after_read_log (user_id, room_id, event_id, burned_ts)
                SELECT u, r, e, t
                FROM UNNEST($1::text[], $2::text[], $3::text[], $4::bigint[]) AS x(u, r, e, t)
                ON CONFLICT (user_id, event_id) DO NOTHING
            ), jobs AS (
                INSERT INTO burn_redaction_jobs (event_id, room_id, sender, due_ts, created_at)
                SELECT e, r, s, d, $5
                FROM UNNEST($6::text[], $7::text[], $8::text[], $9::bigint[]) AS x(e, r, s, d)
                ON CONFLICT (event_id) DO NOTHING
            ), finalized AS (
                UPDATE burn_after_read_pending p
                SET is_processed = (p.id = ANY($10)),
                    is_dead_letter = (p.id = ANY($11)),
                    last_error = CASE
                        WHEN p.id = ANY($11)
                        THEN COALESCE(p.last_error, '') || ' [moved to dead-letter]'
                        ELSE p.last_error
                    END
                WHERE (p.id = ANY($10) OR p.id = ANY($11)) AND p.is_processed = FALSE
            )
            SELECT 1 AS done
            ",
            &log_user_ids,
            &log_room_ids,
            &log_event_ids,
            &log_burned_ts,
            created_at,
            &job_event_ids,
            &job_room_ids,
            &job_senders,
            &job_due_ts,
            &processed,
            &dead_letters,
        )
        .fetch_optional(&*self.pool)
        .await?;
        Ok(())
    }
}
