use super::*;
use synapse_common::current_timestamp_millis;

/// States a burn event may move through. Anything else is rejected so a typo
/// cannot silently strand a registry row. `cancelled` is written when the room
/// stops being eligible before the burn could run (B15). `media_purge_failed`
/// is the media-cleanup dead-letter state for entries that could not be retried
/// because the in-memory retry table hit its cap (B33).
const BURN_EVENT_STATES: &[&str] =
    &["sent", "pending", "redacting", "redacted", "media_purged", "media_purge_failed", "cancelled"];

/// Maximum redaction attempts before a job is parked as `failed`.
const BURN_REDACTION_MAX_RETRY: i32 = 5;

impl BurnAfterReadStorage {
    /// See [`register_burn_event`].
    ///
    /// Idempotent: re-registering an event keeps the first TTL and state.
    pub async fn register_burn_event(
        &self,
        event_id: &str,
        room_id: &str,
        sender: &str,
        ttl_ms: i64,
    ) -> Result<BurnEventRegistryRow, sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query!(
            r"
            INSERT INTO burn_events (event_id, room_id, sender, ttl_ms, created_at)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (event_id) DO NOTHING
            ",
            event_id,
            room_id,
            sender,
            ttl_ms,
            now,
        )
        .execute(&*self.pool)
        .await?;

        let row = sqlx::query_as!(
            BurnEventRegistryRow,
            r"
            SELECT event_id, room_id, sender, ttl_ms, state, created_at
            FROM burn_events
            WHERE event_id = $1
            ",
            event_id,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_burn_event`].
    pub async fn get_burn_event(&self, event_id: &str) -> Result<Option<BurnEventRegistryRow>, sqlx::Error> {
        sqlx::query_as!(
            BurnEventRegistryRow,
            r"
            SELECT event_id, room_id, sender, ttl_ms, state, created_at
            FROM burn_events
            WHERE event_id = $1
            ",
            event_id,
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// 批量读取焚毁登记行，供到期扫描一次性解析整批作者，避免逐行 N+1。
    pub async fn get_burn_events_batch(&self, event_ids: &[String]) -> Result<Vec<BurnEventRegistryRow>, sqlx::Error> {
        if event_ids.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as!(
            BurnEventRegistryRow,
            r"
            SELECT event_id, room_id, sender, ttl_ms, state, created_at
            FROM burn_events
            WHERE event_id = ANY($1)
            ",
            event_ids,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`set_burn_event_state`].
    pub async fn set_burn_event_state(&self, event_id: &str, state: &str) -> Result<(), sqlx::Error> {
        if !BURN_EVENT_STATES.contains(&state) {
            return Err(sqlx::Error::Protocol(format!("invalid burn event state: {state}")));
        }

        sqlx::query!(
            r"
            UPDATE burn_events
            SET state = $1
            WHERE event_id = $2
            ",
            state,
            event_id,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`add_burn_media`].
    ///
    /// Idempotent per `(event_id, media_url)`.
    pub async fn add_burn_media(
        &self,
        event_id: &str,
        url: &str,
        thumbnail_url: Option<&str>,
        uploader: &str,
    ) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query!(
            r"
            INSERT INTO burn_event_media (event_id, media_url, thumbnail_url, uploader, created_at)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (event_id, media_url) DO NOTHING
            ",
            event_id,
            url,
            thumbnail_url,
            uploader,
            now,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`list_burn_media`].
    pub async fn list_burn_media(&self, event_id: &str) -> Result<Vec<BurnMediaRow>, sqlx::Error> {
        let rows = sqlx::query_as!(
            BurnMediaRow,
            r"
            SELECT event_id, media_url, thumbnail_url, uploader, created_at
            FROM burn_event_media
            WHERE event_id = $1
            ORDER BY created_at ASC, media_url ASC
            ",
            event_id,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`count_burn_media_refs`].
    ///
    /// Counts every other event that still references `url`, so the caller can
    /// avoid deleting media another message depends on. Besides the burn
    /// registry, the event graph is scanned too (B5): a reader may have sent the
    /// same `mxc://` in a non-burn event, which must keep the file alive. The
    /// burn event itself is excluded by id because its `events` row may still
    /// hold the pre-redaction content.
    pub async fn count_burn_media_refs(&self, url: &str, exclude_event_id: &str) -> Result<i64, sqlx::Error> {
        // 子串匹配用 `LIKE` 而不是 `strpos`：后者无法命中
        // `idx_events_content_trgm`，会退化为 events 全表扫描（每轮 sweep
        // 上百次）。`\` / `%` / `_` 必须转义，否则 URL 里的通配符会放宽匹配，
        // 把「无人引用」误判为「仍被引用」，最终导致媒体漏删。
        let like_pattern = format!("%{}%", escape_like_pattern(url));
        let count = sqlx::query_scalar!(
            r#"
            SELECT COUNT(*) AS "count!"
            FROM (
                SELECT 1 AS hit
                FROM burn_event_media
                WHERE (media_url = $1 OR thumbnail_url = $1) AND event_id <> $2
                UNION ALL
                SELECT 1 AS hit
                FROM events
                WHERE event_id <> $2 AND content::text LIKE $3
            ) refs
            "#,
            url,
            exclude_event_id,
            like_pattern,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(count)
    }

    /// See [`delete_burn_media`].
    pub async fn delete_burn_media(&self, event_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!("DELETE FROM burn_event_media WHERE event_id = $1", event_id).execute(&*self.pool).await?;

        Ok(())
    }

    /// See [`list_media_purge_due`].
    pub async fn list_media_purge_due(
        &self,
        grace_ms: i64,
        now_ms: i64,
        limit: i64,
        exclude_event_ids: &[String],
    ) -> Result<Vec<String>, sqlx::Error> {
        // `burn_redaction_jobs.created_at` 是入队时间，与实际到期时刻只差一个
        // sweep 周期（≤5s），因此用它作宽限期的起点足够准确。dry-run 的 job
        // 同样是 done，但登记表不会进入 redacted，天然被排除。
        //
        // `failed` 也纳入：redaction 已成功但审计日志连续写失败会把 job 标成
        // failed，此时媒体已经可以被安全清理；只看 `done` 会让这些事件的媒体
        // 永久残留并把登记行挡在保留期清理之外（与 B24 同类）。
        //
        // `exclude_event_ids`：服务层对删除失败的媒体做指数退避，退避窗口内
        // 的事件直接从结果里排除，避免它们按 `created_at` 堵在 `LIMIT` 头部
        // 造成饥饿。
        sqlx::query_scalar!(
            r"
            SELECT j.event_id
            FROM burn_redaction_jobs j
            JOIN burn_events e ON e.event_id = j.event_id
            WHERE j.state IN ('done', 'failed')
              AND e.state = 'redacted'
              AND j.created_at + $1 <= $2
              AND NOT (j.event_id = ANY($4::text[]))
            ORDER BY j.created_at ASC
            LIMIT $3
            ",
            grace_ms,
            now_ms,
            limit,
            exclude_event_ids,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`enqueue_redaction_job`].
    ///
    /// Idempotent per `event_id`.
    pub async fn enqueue_redaction_job(
        &self,
        event_id: &str,
        room_id: &str,
        sender: &str,
        due_ts: i64,
    ) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query!(
            r"
            INSERT INTO burn_redaction_jobs (event_id, room_id, sender, due_ts, created_at)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (event_id) DO NOTHING
            ",
            event_id,
            room_id,
            sender,
            due_ts,
            now,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`claim_due_redaction_jobs`].
    ///
    /// Single atomic statement so concurrent redactors cannot claim the same
    /// job twice.
    pub async fn claim_due_redaction_jobs(
        &self,
        now_ms: i64,
        limit: i64,
    ) -> Result<Vec<BurnRedactionJobRow>, sqlx::Error> {
        sqlx::query_as!(
            BurnRedactionJobRow,
            r"
            UPDATE burn_redaction_jobs
            SET state = 'redacting', due_ts = $1
            WHERE id IN (
                SELECT id FROM burn_redaction_jobs
                WHERE state = 'queued' AND due_ts <= $1
                ORDER BY due_ts ASC, id ASC
                LIMIT $2
                FOR UPDATE SKIP LOCKED
            )
            RETURNING id, event_id, room_id, sender, due_ts, retry_count, last_error, state, created_at
            ",
            now_ms,
            limit,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`reclaim_stale_redaction_jobs`].
    ///
    /// `claim_due_redaction_jobs` 认领时把 `due_ts` 改写为认领时刻，因此这里用
    /// `due_ts` 判断「已停留在 `redacting` 多久」。进程在 redaction 中途崩溃时
    /// 这些 job 会永远卡在 `redacting`，把它们放回队列即可在下一轮重试。
    ///
    /// B17：回收同样消耗重试预算。此前回收只改状态、不累加 `retry_count`，一个
    /// 每次都让 worker 崩溃的 job 可以无限循环；现在超过预算即转 `failed`，
    /// 交给管理员用 [`requeue_failed_redaction_jobs`] 决定是否重放。
    pub async fn reclaim_stale_redaction_jobs(&self, stale_before_ms: i64) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(
            r"
            UPDATE burn_redaction_jobs
            SET retry_count = retry_count + 1,
                state = CASE WHEN retry_count + 1 >= $2 THEN 'failed' ELSE 'queued' END,
                last_error = COALESCE(last_error, 'reclaimed after stale redacting')
            WHERE state = 'redacting' AND due_ts <= $1
            ",
            stale_before_ms,
            BURN_REDACTION_MAX_RETRY,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// See [`finish_redaction_job`].
    pub async fn finish_redaction_job(&self, id: i64) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            UPDATE burn_redaction_jobs
            SET state = 'done'
            WHERE id = $1
            ",
            id,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`fail_redaction_job`].
    ///
    /// B22：失败必须推进 `due_ts`，否则 job 仍是 `queued` 且 `due_ts <= now`，
    /// 下一轮 tick 会立刻再次认领——「重试」退化为同一时刻的忙等热循环。
    /// 退避沿用 pending 行同一套常量：`base * 2^retry_count`，上限
    /// `BURN_RETRY_MAX_MS`，指数截断在 `BURN_RETRY_MAX_EXPONENT`。
    ///
    /// 同 pending 行与 B42 的媒体清理：在指数退避上叠加**确定性**抖动
    /// （按 `id` 取模，范围 `0..=backoff/4`），避免同一批同时失败的 job 在
    /// 退避到期时又被同一轮 tick 一起认领；用 `id` 而非随机数，保证同一行
    /// 在任意实例、任意时刻都得到相同偏移，便于复现与排障。
    pub async fn fail_redaction_job(&self, id: i64, last_error: &str) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        sqlx::query!(
            r"
            WITH target AS (
                SELECT id,
                       LEAST(($5 * power(2.0, LEAST(retry_count, $6)))::bigint, $7) AS backoff_ms
                FROM burn_redaction_jobs
                WHERE id = $1
            )
            UPDATE burn_redaction_jobs j
            SET retry_count = j.retry_count + 1,
                last_error = $2,
                state = CASE WHEN j.retry_count + 1 >= $3 THEN 'failed' ELSE 'queued' END,
                due_ts = $4 + t.backoff_ms
                    + (j.id % (GREATEST(t.backoff_ms / 4, 1) + 1))
            FROM target t
            WHERE j.id = t.id
            ",
            id,
            last_error,
            BURN_REDACTION_MAX_RETRY,
            now,
            BURN_RETRY_BASE_MS as f64,
            BURN_RETRY_MAX_EXPONENT,
            BURN_RETRY_MAX_MS,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`requeue_failed_redaction_jobs`]。
    ///
    /// 只重排 `failed` 的 job：它们已经越过自动重试预算，必须由管理员确认后
    /// 才重新执行。重置 `retry_count` 让重放后的 job 重新拥有完整的重试次数，
    /// 并把 `due_ts` 拉到当前时刻，使下一轮 redaction tick 立即认领。
    pub async fn requeue_failed_redaction_jobs(&self, now_ms: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(
            r"
            UPDATE burn_redaction_jobs
            SET state = 'queued',
                retry_count = 0,
                last_error = COALESCE(last_error, '') || ' [manual replay]',
                due_ts = $1
            WHERE id IN (
                SELECT id FROM burn_redaction_jobs
                WHERE state = 'failed'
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

    /// See [`mark_redaction_job_dry_run`].
    ///
    /// 不修改 `due_ts`：job 离开 `queued` 后不会再被 claim，直到 rollout 关闭
    /// dry-run 时由 [`Self::requeue_dry_run_redaction_jobs`] 重新到期。
    pub async fn mark_redaction_job_dry_run(&self, id: i64) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            UPDATE burn_redaction_jobs
            SET state = 'dry_run'
            WHERE id = $1
            ",
            id,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`requeue_dry_run_redaction_jobs`].
    pub async fn requeue_dry_run_redaction_jobs(&self, now_ms: i64) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(
            r"
            UPDATE burn_redaction_jobs
            SET state = 'queued',
                due_ts = $1
            WHERE state = 'dry_run'
            ",
            now_ms,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// See [`purge_burn_events`].
    ///
    /// 只有 `redacted` 需要保留媒体引用守卫：媒体清理（`list_media_purge_due`）
    /// 依赖 `burn_events.state = 'redacted'` 定位待清理的媒体，提前删行会让
    /// 文件永久残留。`dry_run` 的 job 不会让登记表进入终态，天然被排除。
    ///
    /// B24：`sent` / `cancelled` / `media_purged` 不设媒体守卫，并一并删除它们的
    /// `burn_event_media` 登记。这不会误删文件：
    /// * `sent` 表示消息登记后从未被读过（读者 pending 行被取消），焚毁永远不会
    ///   发生；事件本身仍在房间里，文件引用由事件图承担。
    /// * `cancelled` 是房间失格后的纯 bookkeeping，撤回已放弃。
    /// * `media_purged` 的媒体行本来就在清理成功后删除，守卫恒为真。
    /// * `media_purge_failed` 是 B33 的媒体清理死信（退避表容量耗尽），保留到
    ///   保留期结束供人工补偿，之后与登记行一起清理。
    ///
    /// 这些行过保留期后若不清理，其媒体登记会一直挡住 `NOT EXISTS` 条件，导致
    /// 登记表随历史消息无限增长。仍在倒计时的消息 `created_at` 必然晚于保留期，
    /// 不受影响。媒体行与登记行在同一语句内删除，崩溃不会留下孤儿登记。
    pub async fn purge_burn_events(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let purged = sqlx::query_scalar!(
            r#"
            WITH doomed AS MATERIALIZED (
                SELECT e.event_id
                FROM burn_events e
                WHERE e.created_at < $1
                  AND e.state IN ('sent', 'redacted', 'media_purged', 'media_purge_failed', 'cancelled')
                  AND (
                      e.state <> 'redacted'
                      OR NOT EXISTS (
                          SELECT 1 FROM burn_event_media m WHERE m.event_id = e.event_id
                      )
                  )
                ORDER BY e.created_at ASC
                LIMIT $2
            ), purged_media AS (
                DELETE FROM burn_event_media
                WHERE event_id IN (SELECT event_id FROM doomed)
            ), purged_events AS (
                DELETE FROM burn_events
                WHERE event_id IN (SELECT event_id FROM doomed)
                RETURNING 1
            )
            SELECT COUNT(*) AS "purged!" FROM doomed
            "#,
            cutoff_ts,
            limit,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(purged as u64)
    }

    /// See [`purge_redaction_jobs`].
    ///
    /// `dry_run` 的 job 必须保留（关闭 dry-run 后还要补焚），因此只清理
    /// `done` / `failed`；仍在 `redacted` 的事件也保留，供媒体清理继续定位。
    pub async fn purge_redaction_jobs(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(
            r"
            DELETE FROM burn_redaction_jobs
            WHERE id IN (
                SELECT j.id
                FROM burn_redaction_jobs j
                WHERE j.state IN ('done', 'failed')
                  AND j.created_at < $1
                  AND NOT EXISTS (
                      SELECT 1 FROM burn_events e
                      WHERE e.event_id = j.event_id AND e.state = 'redacted'
                  )
                ORDER BY j.created_at ASC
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

    /// See [`redaction_job_stats`].
    pub async fn redaction_job_stats(&self) -> Result<BurnRedactionJobStats, sqlx::Error> {
        sqlx::query_as!(
            BurnRedactionJobStats,
            r#"
            SELECT
                COUNT(*) FILTER (WHERE state = 'queued') AS "queued!",
                COUNT(*) FILTER (WHERE state = 'redacting') AS "redacting!",
                COUNT(*) FILTER (WHERE state = 'dry_run') AS "dry_run!",
                COUNT(*) FILTER (WHERE state = 'done') AS "done!",
                COUNT(*) FILTER (WHERE state = 'failed') AS "failed!"
            FROM burn_redaction_jobs
            "#,
        )
        .fetch_one(&*self.pool)
        .await
    }
}

/// 转义 `LIKE` 模式中的特殊字符，使 `%value%` 严格按字面子串匹配。
fn escape_like_pattern(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}
