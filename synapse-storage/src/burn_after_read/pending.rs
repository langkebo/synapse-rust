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
    ///
    /// 返回 `true` 表示确实取消了一条未处理行；`false` 表示没有匹配行
    /// （消息不存在、已取消或已处理），调用方应据此返回 404 而不是假成功（B35）。
    pub async fn cancel_burn(&self, user_id: &str, room_id: &str, event_id: &str) -> Result<bool, sqlx::Error> {
        let result = sqlx::query!(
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

        Ok(result.rows_affected() > 0)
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
    ///
    /// B30：除了有审计日志的「真焚毁」行，还要返回登记表 `state = 'cancelled'`
    /// 的行。这类行由 sweep 在房间失格时产生，**不写** `burn_after_read_log`；
    /// 若继续只按日志内连接过滤，它们对客户端就彻底不可见，本地副本会一直留到
    /// `delete_ts`（服务端已放弃撤回，永远不会删）。用户主动 `cancel_burn` 的行
    /// 登记状态仍是 `sent`，不会进入结果，避免被误报成焚毁。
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
            WHERE p.user_id = $1
              AND p.room_id = $2
              AND p.is_processed = TRUE
              AND p.delete_ts >= $3
              AND (
                  EXISTS (
                      SELECT 1 FROM burn_after_read_log l
                      WHERE l.user_id = p.user_id AND l.event_id = p.event_id
                  )
                  OR EXISTS (
                      SELECT 1 FROM burn_events e
                      WHERE e.event_id = p.event_id AND e.state = 'cancelled'
                  )
              )
            ORDER BY p.delete_ts ASC, p.id ASC
            ",
            user_id,
            room_id,
            min_delete_ts,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`list_burn_readers`].
    ///
    /// 只返回去重后的 `user_id`：调用方只关心「还有谁在等这条消息焚毁」，
    /// 不关心其行状态或重试次数。
    pub async fn list_burn_readers(&self, event_id: &str) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar!("SELECT DISTINCT user_id FROM burn_after_read_pending WHERE event_id = $1", event_id,)
            .fetch_all(&*self.pool)
            .await
    }

    /// See [`purge_processed_burns`].
    ///
    /// 分批删除（每批最多 `limit` 行），避免小时级清理在积压时对大表做一次
    /// 全量 DELETE 长时间持锁。批大小由调用方（配置 `burn_purge_batch`）传入
    /// （B26），服务层循环直到返回 0（B27）。
    pub async fn purge_processed_burns(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(
            r"
            WITH doomed AS (
                SELECT id FROM burn_after_read_pending
                WHERE is_dead_letter = FALSE AND is_processed = TRUE AND delete_ts < $1
                ORDER BY delete_ts ASC, id ASC
                LIMIT $2
            ), doomed_dead AS (
                SELECT id FROM burn_after_read_pending
                WHERE is_dead_letter = TRUE AND delete_ts < $1
                ORDER BY delete_ts ASC, id ASC
                LIMIT $2
            )
            DELETE FROM burn_after_read_pending
            WHERE id IN (SELECT id FROM doomed UNION ALL SELECT id FROM doomed_dead)
            ",
            cutoff_ts,
            limit,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// See [`purge_burn_log`].
    ///
    /// 同样分批：`burned_ts` 有索引，删除按 `id` 定界以控制单次扫描行数，
    /// 批大小由配置 `burn_purge_batch` 传入（B26）。
    pub async fn purge_burn_log(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(
            r"
            DELETE FROM burn_after_read_log
            WHERE id IN (
                SELECT id FROM burn_after_read_log
                WHERE burned_ts < $1
                ORDER BY burned_ts ASC, id ASC
                LIMIT $2
            )
            ",
            cutoff_ts,
            limit,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// See [`get_expired_burns`].
    /// Excludes dead-letter rows to bound retry storms on persistently-failing rows.
    /// `limit` 由配置 `burn_sweep_batch` 传入（B26），避免积压时单个 tick
    /// 把整张表读进内存。
    pub async fn get_expired_burns(&self, now_ms: i64, limit: i64) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        let rows = sqlx::query_as!(
            BurnPendingRow,
            r"
            SELECT id, user_id, room_id, event_id, created_ts, delete_ts, is_processed,
                   retry_count, last_error, is_dead_letter
            FROM burn_after_read_pending
            WHERE delete_ts <= $1
              AND is_processed = FALSE
              AND is_dead_letter = FALSE
              AND next_retry_ts <= $1
            ORDER BY delete_ts ASC, id ASC
            LIMIT $2
            ",
            now_ms,
            limit,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`list_dead_letter_burns`].
    ///
    /// B36：死信行不再被 sweep 扫到，没有这个列表运维就完全看不见它们。
    /// 只返回尚未进入终态（`is_processed = FALSE`）的行——已处理行即使带死信
    /// 标记也已经是结束态，重放没有意义。
    ///
    /// B40：`room_id` / `user_id` 精确过滤，`error_contains` 对 `last_error`
    /// 做子串匹配（`strpos` 而非 `LIKE`，参数里的 `%`/`_` 不会被当成通配符），
    /// `after_id` 是 `id` 升序的游标（上一页最后一行的 `id`）。
    pub async fn list_dead_letter_burns(
        &self,
        limit: i64,
        room_id: Option<&str>,
        user_id: Option<&str>,
        error_contains: Option<&str>,
        after_id: Option<i64>,
    ) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        sqlx::query_as!(
            BurnPendingRow,
            r"
            SELECT id, user_id, room_id, event_id, created_ts, delete_ts, is_processed,
                   retry_count, last_error, is_dead_letter
            FROM burn_after_read_pending
            WHERE is_dead_letter = TRUE AND is_processed = FALSE
              AND ($2::text IS NULL OR room_id = $2)
              AND ($3::text IS NULL OR user_id = $3)
              AND ($4::text IS NULL OR strpos(COALESCE(last_error, ''), $4) > 0)
              AND ($5::bigint IS NULL OR id > $5)
            ORDER BY id ASC
            LIMIT $1
            ",
            limit,
            room_id,
            user_id,
            error_contains,
            after_id,
        )
        .fetch_all(&*self.pool)
        .await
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

    /// Increment retry_count by 1、记录 last_error，并写入指数退避的
    /// `next_retry_ts`（P1-3）。
    ///
    /// Used when the redact+create steps succeed but a subsequent step
    /// (mark_processed or log_burned) fails: the row is left in unprocessed state
    /// for the next sweep and we want to count how many times we've already
    /// retried it. 退避在 SQL 内按每行自己的 `retry_count` 计算，批次内各行的
    /// 重试次数不同也能各自拿到正确的下次到期时间。
    ///
    /// 同 B42 的媒体清理：在指数退避上叠加**确定性**抖动（按行 `id` 取模，
    /// 范围 `0..=backoff/4`），避免同一批同时失败的行在退避到期时又被同一轮
    /// sweep 一起扫到，形成新的重试尖峰。用 `id` 而非随机数，保证同一行在任意
    /// 实例、任意时刻都得到相同偏移，便于复现与排障。
    pub async fn increment_retry_count(&self, ids: &[i64], now_ms: i64, last_error: &str) -> Result<(), sqlx::Error> {
        if ids.is_empty() {
            return Ok(());
        }
        sqlx::query!(
            r"
            WITH targets AS (
                SELECT id,
                       LEAST(($4 * power(2.0, LEAST(retry_count, $6)))::bigint, $5) AS backoff_ms
                FROM burn_after_read_pending
                WHERE id = ANY($1) AND is_processed = FALSE
            )
            UPDATE burn_after_read_pending p
            SET retry_count = p.retry_count + 1,
                next_retry_ts = $3 + t.backoff_ms
                    + (p.id % (GREATEST(t.backoff_ms / 4, 1) + 1)),
                last_error = $2
            FROM targets t
            WHERE p.id = t.id
            ",
            ids,
            last_error,
            now_ms,
            BURN_RETRY_BASE_MS as f64,
            BURN_RETRY_MAX_MS,
            BURN_RETRY_MAX_EXPONENT,
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// Mark a list of burn IDs as dead letters. The scanner excludes these rows
    /// until an operator replays them via [`Self::requeue_dead_letter_burns`].
    ///
    /// Used when the original sender is confirmed missing (`Ok(None)`), i.e. the
    /// row can never be redacted by the sweep. Transient failures are *not*
    /// dead-lettered: they back off through [`Self::increment_retry_count`].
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

    /// See [`BurnAfterReadStoreApi::requeue_dead_letter_burns`].
    pub async fn requeue_dead_letter_burns(&self, now_ms: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(
            r"
            UPDATE burn_after_read_pending
            SET is_dead_letter = FALSE,
                retry_count = 0,
                next_retry_ts = $1,
                last_error = COALESCE(last_error, '') || ' [manual replay]'
            WHERE id IN (
                SELECT id FROM burn_after_read_pending
                WHERE is_dead_letter = TRUE AND is_processed = FALSE
                ORDER BY id ASC
                LIMIT $2
            )
            ",
            now_ms,
            limit,
        )
        .execute(&*self.pool)
        .await?;
        Ok(result.rows_affected())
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
    ) -> Result<bool, sqlx::Error> {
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

        // 数据修改型 CTE：`lock` 决定本次是否真的写入（多实例去重），
        // 最终 `SELECT` 回传该布尔值，调用方据此决定是否计入指标。
        let committed = sqlx::query_scalar!(
            r"
            WITH lock AS MATERIALIZED (
                SELECT pg_try_advisory_xact_lock($12) AS acquired
            ), logged AS (
                INSERT INTO burn_after_read_log (user_id, room_id, event_id, burned_ts)
                SELECT u, r, e, t
                FROM UNNEST($1::text[], $2::text[], $3::text[], $4::bigint[]) AS x(u, r, e, t)
                WHERE (SELECT acquired FROM lock)
                ON CONFLICT (user_id, event_id) DO NOTHING
            ), jobs AS (
                INSERT INTO burn_redaction_jobs (event_id, room_id, sender, due_ts, created_at)
                SELECT e, r, s, d, $5
                FROM UNNEST($6::text[], $7::text[], $8::text[], $9::bigint[]) AS x(e, r, s, d)
                WHERE (SELECT acquired FROM lock)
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
                WHERE (p.id = ANY($10) OR p.id = ANY($11))
                  AND p.is_processed = FALSE
                  AND (SELECT acquired FROM lock)
            )
            SELECT COALESCE((SELECT acquired FROM lock), FALSE) AS committed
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
            BURN_SWEEP_ADVISORY_KEY,
        )
        .fetch_one(&*self.pool)
        .await?;
        Ok(committed.unwrap_or(false))
    }
}
