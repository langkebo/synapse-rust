use async_trait::async_trait;
use sqlx::{FromRow, PgPool};
use std::sync::Arc;

mod dead_letter;
mod logging;
mod pending;
mod registry;
mod settings;
mod store_api_impl;

// B26：单次到期扫描 / 历史清理的批大小不再由存储层硬编码，而是由
// `BurnRolloutConfig::{sweep_batch, purge_batch}`（对应
// `experimental.burn_sweep_batch` / `burn_purge_batch`）经参数传入。
/// 重试退避基数：第一次重试延迟 5s。
pub(crate) const BURN_RETRY_BASE_MS: i64 = 5_000;
/// 重试退避上限：单次最多延后 10 分钟。
pub(crate) const BURN_RETRY_MAX_MS: i64 = 600_000;
/// 指数退避的最大指数：避免 retry_count 过大时 `power` 溢出 bigint。
pub(crate) const BURN_RETRY_MAX_EXPONENT: i32 = 10;
/// 全局到期扫描的 advisory lock key。同一时刻只允许一个实例写审计日志与入队，
/// 多实例重复 tick 时其余实例安全地空转。
pub(crate) const BURN_SWEEP_ADVISORY_KEY: i64 = 0x4255_524E; // ASCII "BURN"

#[cfg(test)]
mod tests;

#[cfg(test)]
mod db_tests;

/// The `BurnSettingsRow` struct.
#[derive(Debug, Clone, FromRow)]
pub struct BurnSettingsRow {
    /// The `user_id` field.
    pub user_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `is_enabled` field.
    pub is_enabled: bool,
    /// The `burn_after_ms` field.
    pub burn_after_ms: i64,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: Option<i64>,
}

/// The `BurnPendingRow` struct.
#[derive(Debug, Clone, FromRow)]
pub struct BurnPendingRow {
    /// The `id` field.
    pub id: i64,
    /// The `user_id` field.
    pub user_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `event_id` field.
    pub event_id: String,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `delete_ts` field.
    pub delete_ts: i64,
    /// The `is_processed` field.
    pub is_processed: bool,
    /// Number of times this row was attempted (including the current pass).
    /// Incremented by the processor when redact+create succeed but mark_processed fails.
    /// After exceeding the dead-letter threshold, the row is moved to dead-letter state.
    pub retry_count: i32,
    /// Human-readable description of the last error encountered during processing.
    pub last_error: Option<String>,
    /// When TRUE, the scanner skips this row entirely. Set when retry_count >= MAX_RETRY.
    pub is_dead_letter: bool,
}

/// The `BurnLogRow` struct.
#[derive(Debug, Clone, FromRow)]
pub struct BurnLogRow {
    /// The `id` field.
    pub id: i64,
    /// The `user_id` field.
    pub user_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `event_id` field.
    pub event_id: String,
    /// The `burned_ts` field.
    pub burned_ts: i64,
}

/// The `BurnUserDefaultsRow` struct.
#[derive(Debug, Clone, FromRow)]
pub struct BurnUserDefaultsRow {
    /// The `user_id` field.
    pub user_id: String,
    /// The `default_burn_ms` field.
    pub default_burn_ms: i64,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: Option<i64>,
}

/// The `BurnEventRegistryRow` struct.
#[derive(Debug, Clone, FromRow)]
pub struct BurnEventRegistryRow {
    /// The `event_id` field.
    pub event_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `sender` field.
    pub sender: String,
    /// The `ttl_ms` field.
    pub ttl_ms: i64,
    /// The `state` field.
    pub state: String,
    /// The `created_at` field.
    pub created_at: i64,
}

/// The `BurnMediaRow` struct.
#[derive(Debug, Clone, FromRow)]
pub struct BurnMediaRow {
    /// The `event_id` field.
    pub event_id: String,
    /// The `media_url` field.
    pub media_url: String,
    /// The `thumbnail_url` field.
    pub thumbnail_url: Option<String>,
    /// The `uploader` field.
    pub uploader: String,
    /// The `created_at` field.
    pub created_at: i64,
}

/// A queued redaction job for a burn event. One row per event; the redactor
/// loop claims due rows and redacts the target event as its original author.
#[derive(Debug, Clone, FromRow)]
pub struct BurnRedactionJobRow {
    /// The `id` field.
    pub id: i64,
    /// The `event_id` field.
    pub event_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `sender` field. Authoritative redaction author, copied from the
    /// `burn_events` registry so pending rows cannot be trusted.
    pub sender: String,
    /// The `due_ts` field. Earliest timestamp at which the job may run.
    pub due_ts: i64,
    /// The `retry_count` field.
    pub retry_count: i32,
    /// The `last_error` field.
    pub last_error: Option<String>,
    /// The `state` field: `queued` / `redacting` / `dry_run` / `done` / `failed`.
    ///
    /// `dry_run` 表示 job 已被 dry-run 消费但因未实际撤回而保留：rollout 关闭
    /// dry-run 后由 [`requeue_dry_run_redaction_jobs`] 重新排队，保证到期消息
    /// 不会因为「曾经 dry-run 过一次」而永久漏焚（B12）。
    pub state: String,
    /// The `created_at` field.
    pub created_at: i64,
}

/// Current depth of the redaction queue, grouped by job state.
///
/// Exposed as a gauge so operators can alert on a growing backlog (`queued`),
/// stuck workers (`redacting`), dry-run deferral (`dry_run`) and permanently
/// failed jobs (`failed`).
#[derive(Debug, Clone, Default, FromRow)]
pub struct BurnRedactionJobStats {
    /// Jobs waiting to be claimed.
    pub queued: i64,
    /// Jobs currently being redacted (or stranded by a crashed worker).
    pub redacting: i64,
    /// Jobs deferred because redaction ran in dry-run mode.
    pub dry_run: i64,
    /// Successfully redacted jobs.
    pub done: i64,
    /// Jobs that exhausted their retry budget.
    pub failed: i64,
}

/// The `BurnStatsRow` struct.
#[derive(Debug, Clone, FromRow)]
pub struct BurnStatsRow {
    /// The `total_burned` field.
    pub total_burned: i64,
    /// The `total_pending` field.
    pub total_pending: i64,
    /// The `rooms_enabled` field.
    pub rooms_enabled: i64,
}

/// The `BurnAfterReadStorage` struct.
#[derive(Clone)]
pub struct BurnAfterReadStorage {
    pool: Arc<PgPool>,
}

/// A redaction job to enqueue while finalizing an expired sweep batch.
///
/// Carries everything the queue needs so the storage layer can insert it
/// without an extra read of the burn-event registry.
#[derive(Debug, Clone)]
pub struct BurnRedactionJobSpec {
    /// Event to redact.
    pub event_id: String,
    /// Room the event belongs to.
    pub room_id: String,
    /// Original author, used as the sender of the `m.room.redaction`.
    pub sender: String,
    /// When the job becomes claimable.
    pub due_ts: i64,
}

/// Storage-agnostic API for burn-after-read persistence.
///
/// Implemented by [`BurnAfterReadStorage`] (Postgres) and
/// [`crate::test_mocks::InMemoryBurnAfterReadStore`] (in-memory).
#[async_trait]
pub trait BurnAfterReadStoreApi: Send + Sync {
    /// See [`get_settings`].
    async fn get_settings(&self, user_id: &str, room_id: &str) -> Result<Option<BurnSettingsRow>, sqlx::Error>;
    /// See [`get_room_settings`].
    async fn get_room_settings(&self, room_id: &str) -> Result<Option<BurnSettingsRow>, sqlx::Error>;
    /// See [`set_settings`].
    async fn set_settings(
        &self,
        user_id: &str,
        room_id: &str,
        is_enabled: bool,
        burn_after_ms: i64,
    ) -> Result<BurnSettingsRow, sqlx::Error>;
    /// See [`schedule_burn`].
    async fn schedule_burn(
        &self,
        user_id: &str,
        room_id: &str,
        event_id: &str,
        delete_ts: i64,
    ) -> Result<BurnPendingRow, sqlx::Error>;
    /// See [`cancel_burn`]. Returns `true` only when an unprocessed row was
    /// actually cancelled (B35).
    async fn cancel_burn(&self, user_id: &str, room_id: &str, event_id: &str) -> Result<bool, sqlx::Error>;
    /// See [`get_pending_burns`].
    async fn get_pending_burns(&self, user_id: &str, room_id: &str) -> Result<Vec<BurnPendingRow>, sqlx::Error>;
    /// Rows already processed by the sweep whose `delete_ts` is at or after
    /// `min_delete_ts`. Includes rows with a burn-log entry plus rows whose
    /// registry state is `cancelled` (B30: the sweep abandoned the burn because
    /// the room lost eligibility, so there is no log row); rows cancelled via
    /// `cancel_burn` (also `is_processed = TRUE`, registry state still `sent`)
    /// are *not* reported as burned.
    async fn get_processed_burns(
        &self,
        user_id: &str,
        room_id: &str,
        min_delete_ts: i64,
    ) -> Result<Vec<BurnPendingRow>, sqlx::Error>;
    /// Distinct readers (`user_id`) that scheduled a burn for `event_id`.
    ///
    /// B25：redaction 复核以**读者**而不是作者为主体——作者退房不应让任务
    /// 永久取消。只有能拿到「谁读过这条消息」才能做这项判断。
    async fn list_burn_readers(&self, event_id: &str) -> Result<Vec<String>, sqlx::Error>;
    /// Delete processed/dead-letter rows whose `delete_ts` is before
    /// `cutoff_ts`. Deletes at most `limit` rows per call (B26/B27); the
    /// caller must keep calling until it returns 0.
    async fn purge_processed_burns(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error>;
    /// Delete burn log entries older than `cutoff_ts`. Deletes at most `limit`
    /// rows per call (B26/B27); the caller must keep calling until it returns 0.
    async fn purge_burn_log(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error>;
    /// See [`get_expired_burns`].
    /// Excludes dead-letter rows (`is_dead_letter = TRUE`); reads at most
    /// `limit` rows (B26).
    async fn get_expired_burns(&self, now_ms: i64, limit: i64) -> Result<Vec<BurnPendingRow>, sqlx::Error>;
    /// See [`mark_burn_processed`].
    async fn mark_burn_processed(&self, id: i64) -> Result<(), sqlx::Error>;
    /// Atomically mark multiple burn records as processed in a single query.
    /// Succeeds if at least one row was updated; fails only on DB errors.
    async fn mark_burn_processed_batch(&self, ids: &[i64]) -> Result<(), sqlx::Error>;
    /// Increment retry_count、记录 last_error，并按每行 `retry_count` 写入
    /// 指数退避的 `next_retry_ts`。
    /// Called when redact+create succeed but mark_processed fails (partial failure).
    async fn increment_retry_count(&self, ids: &[i64], now_ms: i64, last_error: &str) -> Result<(), sqlx::Error>;
    /// Mark a list of burn IDs as dead letters (is_dead_letter = TRUE).
    /// Called when retry_count >= MAX_RETRY.
    async fn mark_dead_letter(&self, ids: &[i64]) -> Result<(), sqlx::Error>;
    /// Replay dead-letter rows (B31 manual recovery).
    ///
    /// Clears `is_dead_letter`, resets the retry budget and makes the rows due
    /// immediately (`next_retry_ts = now_ms`) so the next sweep re-resolves the
    /// author. Only unprocessed rows are eligible. Returns the number of rows
    /// requeued.
    async fn requeue_dead_letter_burns(&self, now_ms: i64, limit: i64) -> Result<u64, sqlx::Error>;
    /// List burn rows parked as dead letters (B36 admin visibility).
    ///
    /// Only unprocessed rows are returned; finalized rows cannot be replayed.
    /// B40 filters: `room_id` and `user_id` are exact matches, `error_contains`
    /// is a literal substring of `last_error`, and `after_id` is the ascending
    /// `id` cursor (the last row of the previous page).
    async fn list_dead_letter_burns(
        &self,
        limit: i64,
        room_id: Option<&str>,
        user_id: Option<&str>,
        error_contains: Option<&str>,
        after_id: Option<i64>,
    ) -> Result<Vec<BurnPendingRow>, sqlx::Error>;
    /// List events parked in the media-cleanup dead-letter state (B36).
    ///
    /// B40 filters: `room_id` and `user_id` (the event sender) are exact
    /// matches, and `(after_created_at, after_event_id)` is the ascending
    /// `(created_at, event_id)` keyset cursor.
    async fn list_dead_letter_media_events(
        &self,
        limit: i64,
        room_id: Option<&str>,
        user_id: Option<&str>,
        after_created_at: Option<i64>,
        after_event_id: Option<&str>,
    ) -> Result<Vec<String>, sqlx::Error>;
    /// Requeue media-cleanup dead letters by moving them back to `redacted`
    /// (B36). Returns the number of rows requeued.
    async fn requeue_dead_letter_media_events(&self, limit: i64) -> Result<u64, sqlx::Error>;
    /// See [`log_burned_event`].
    async fn log_burned_event(
        &self,
        user_id: &str,
        room_id: &str,
        event_id: &str,
        burned_ts: i64,
    ) -> Result<(), sqlx::Error>;
    /// Batch-insert burned event log entries. Uses ON CONFLICT DO NOTHING so
    /// retries are safe even when some rows were already inserted.
    async fn log_burned_event_batch(&self, entries: &[(String, String, String, i64)]) -> Result<(), sqlx::Error>;
    /// Atomically finalize one expired sweep batch.
    ///
    /// Writes the audit log, enqueues the redaction jobs, marks the resolved
    /// rows processed, and parks author-less rows as dead letters. Keeping all
    /// four writes in one unit (a single data-modifying CTE on Postgres) closes
    /// the window where a row was marked processed but its redaction job never
    /// reached `burn_redaction_jobs` — which would silently skip the event
    /// forever.
    ///
    /// `log_entries` are `(user_id, room_id, event_id, burned_ts)` tuples.
    ///
    /// The default implementation is a best-effort, idempotent sequence for
    /// test doubles; the Postgres store overrides it with a single atomic
    /// statement.
    async fn finalize_expired_batch(
        &self,
        log_entries: &[(String, String, String, i64)],
        processed_ids: &[i64],
        jobs: &[BurnRedactionJobSpec],
        dead_letter_ids: &[i64],
    ) -> Result<bool, sqlx::Error> {
        self.log_burned_event_batch(log_entries).await?;
        for job in jobs {
            self.enqueue_redaction_job(&job.event_id, &job.room_id, &job.sender, job.due_ts).await?;
        }
        self.mark_burn_processed_batch(processed_ids).await?;
        self.mark_dead_letter(dead_letter_ids).await?;
        // 测试替身没有跨实例竞争，始终视为已提交。
        Ok(true)
    }
    /// See [`get_user_stats`].
    async fn get_user_stats(&self, user_id: &str) -> Result<BurnStatsRow, sqlx::Error>;
    /// See [`get_user_default`].
    async fn get_user_default(&self, user_id: &str) -> Result<Option<BurnUserDefaultsRow>, sqlx::Error>;
    /// See [`set_user_default`].
    async fn set_user_default(&self, user_id: &str, default_burn_ms: i64) -> Result<(), sqlx::Error>;
    /// See [`register_burn_event`].
    async fn register_burn_event(
        &self,
        event_id: &str,
        room_id: &str,
        sender: &str,
        ttl_ms: i64,
    ) -> Result<BurnEventRegistryRow, sqlx::Error>;
    /// See [`get_burn_event`].
    async fn get_burn_event(&self, event_id: &str) -> Result<Option<BurnEventRegistryRow>, sqlx::Error>;
    /// 批量读取焚毁登记行。默认实现逐条回退，Postgres 实现用一次 `= ANY($1)` 覆盖。
    async fn get_burn_events_batch(&self, event_ids: &[String]) -> Result<Vec<BurnEventRegistryRow>, sqlx::Error> {
        let mut rows = Vec::with_capacity(event_ids.len());
        for event_id in event_ids {
            if let Some(row) = self.get_burn_event(event_id).await? {
                rows.push(row);
            }
        }
        Ok(rows)
    }
    /// See [`set_burn_event_state`].
    async fn set_burn_event_state(&self, event_id: &str, state: &str) -> Result<(), sqlx::Error>;
    /// See [`add_burn_media`].
    async fn add_burn_media(
        &self,
        event_id: &str,
        url: &str,
        thumbnail_url: Option<&str>,
        uploader: &str,
    ) -> Result<(), sqlx::Error>;
    /// See [`list_burn_media`].
    async fn list_burn_media(&self, event_id: &str) -> Result<Vec<BurnMediaRow>, sqlx::Error>;
    /// See [`count_burn_media_refs`].
    async fn count_burn_media_refs(&self, url: &str, exclude_event_id: &str) -> Result<i64, sqlx::Error>;
    /// Remove every media reference registered for `event_id`. Called after the
    /// event's media was cleaned up so other events' reference counts drop.
    async fn delete_burn_media(&self, event_id: &str) -> Result<(), sqlx::Error>;
    /// Event ids whose redaction finished at least `grace_ms` ago and whose
    /// registry state is still `redacted`, oldest first. These are the events
    /// whose media may now be purged.
    ///
    /// `failed` 终态 job 同样算「撤回已完成」：redaction 已生效，job 只是审计
    /// 日志写入失败，不应把该事件的媒体永久钉死。
    ///
    /// `exclude_event_ids` 由服务层传入当前处于重试退避窗口内的事件：查询直接
    /// 跳过它们，避免失败事件霸占 `limit` 头部、让后续可清理的事件永远排不到。
    async fn list_media_purge_due(
        &self,
        grace_ms: i64,
        now_ms: i64,
        limit: i64,
        exclude_event_ids: &[String],
    ) -> Result<Vec<String>, sqlx::Error>;
    /// Enqueue a redaction job for `event_id`. Idempotent: duplicate enqueues
    /// for the same event are ignored.
    async fn enqueue_redaction_job(
        &self,
        event_id: &str,
        room_id: &str,
        sender: &str,
        due_ts: i64,
    ) -> Result<(), sqlx::Error>;
    /// Atomically claim up to `limit` due jobs (`state = 'queued'` and
    /// `due_ts <= now_ms`), flipping them to `redacting` so a second worker
    /// never double-redacts.
    async fn claim_due_redaction_jobs(&self, now_ms: i64, limit: i64) -> Result<Vec<BurnRedactionJobRow>, sqlx::Error>;
    /// Requeue jobs stuck in `redacting` longer than the stale window (B7), so a
    /// worker crash mid-redaction cannot strand them forever.
    async fn reclaim_stale_redaction_jobs(&self, stale_before_ms: i64) -> Result<u64, sqlx::Error>;
    /// Mark a claimed job as successfully finished.
    async fn finish_redaction_job(&self, id: i64) -> Result<(), sqlx::Error>;
    /// Record a failure: bump `retry_count`, store `last_error`, and requeue
    /// until the retry budget is exhausted.
    async fn fail_redaction_job(&self, id: i64, last_error: &str) -> Result<(), sqlx::Error>;
    /// 管理端手动重放（P1-4）：把 `state = 'failed'` 的 job 重置为 `queued`、
    /// 清零 `retry_count` 并立即到期（`due_ts = now_ms`），返回本次重放条数。
    /// 已完成/执行中的 job 不受影响。
    async fn requeue_failed_redaction_jobs(&self, now_ms: i64, limit: i64) -> Result<u64, sqlx::Error>;
    /// Park a claimed job as `dry_run` instead of finishing it (B12).
    ///
    /// Dry-run must not consume the job: if it did, disabling dry-run later
    /// would leave the registry in `sent` forever and the message would never
    /// burn.
    async fn mark_redaction_job_dry_run(&self, id: i64) -> Result<(), sqlx::Error>;
    /// Requeue every `dry_run` job so it is redacted for real once dry-run is
    /// turned off. Returns the number of deferred jobs moved back to `queued`.
    async fn requeue_dry_run_redaction_jobs(&self, now_ms: i64) -> Result<u64, sqlx::Error>;
    /// Delete terminal `burn_events` rows older than `cutoff_ts`.
    ///
    /// `redacted` rows stay while any `burn_event_media` row remains — the media
    /// purge pass needs them to locate the files. `sent` / `cancelled` /
    /// `media_purged` rows are deleted together with their media bookkeeping
    /// (B24); the files themselves stay referenced by the event graph. At most
    /// `limit` rows per call.
    async fn purge_burn_events(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error>;
    /// Delete finished/failed redaction jobs older than `cutoff_ts` (B14).
    ///
    /// Jobs whose event is still `redacted` are kept so the media purge pass can
    /// still find them. Returns the number of deleted rows.
    async fn purge_redaction_jobs(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error>;
    /// See [`BurnRedactionJobStats`].
    async fn redaction_job_stats(&self) -> Result<BurnRedactionJobStats, sqlx::Error>;
}

impl BurnAfterReadStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }
}
