//! Configurable burn-after-read store double (`FakeBurnStore`) and its state.

use super::*;
use std::sync::Mutex;
use synapse_storage::BurnRedactionJobRow;

/// State of the configurable [`FakeBurnStore`]. Fields are `pub(super)` so the
/// sibling test modules can seed values and assert on the recorded calls.
pub(super) struct FakeBurnStoreState {
    pub(super) settings: Option<BurnSettingsRow>,
    pub(super) pending_burns: Vec<BurnPendingRow>,
    pub(super) processed_burns: Vec<BurnPendingRow>,
    pub(super) expired_burns: Vec<BurnPendingRow>,
    pub(super) user_stats: BurnStatsRow,
    pub(super) user_default: Option<BurnUserDefaultsRow>,
    // Call tracking
    pub(super) set_settings_calls: Vec<(String, String, bool, i64)>,
    pub(super) schedule_burn_calls: Vec<(String, String, String, i64)>,
    pub(super) cancel_burn_calls: Vec<(String, String, String)>,
    /// B35：`cancel_burn` 的返回值（是否真的更新到一行），默认 true。
    pub(super) cancel_burn_result: bool,
    pub(super) mark_processed_calls: Vec<i64>,
    pub(super) increment_retry_count_calls: Vec<(Vec<i64>, String)>,
    pub(super) mark_dead_letter_calls: Vec<Vec<i64>>,
    // B31 管理端重放：记录 (now_ms, limit) 与配置的返回条数。
    pub(super) requeue_dead_letter_calls: Vec<(i64, i64)>,
    pub(super) requeue_dead_letter_result: u64,
    // B36 媒体死信：配置的列表内容、重放调用记录与返回条数。
    pub(super) dead_letter_media: Vec<String>,
    pub(super) requeue_dead_letter_media_calls: Vec<i64>,
    pub(super) requeue_dead_letter_media_result: u64,
    pub(super) log_burned_calls: Vec<(String, String, String, i64)>,
    pub(super) set_user_default_calls: Vec<(String, i64)>,
    pub(super) purge_processed_calls: Vec<i64>,
    pub(super) purge_log_calls: Vec<i64>,
    // B26：记录调用方传入的批大小，断言存储层不再使用硬编码常量。
    pub(super) purge_processed_limits: Vec<i64>,
    pub(super) purge_log_limits: Vec<i64>,
    pub(super) register_burn_event_calls: Vec<(String, String, String, i64)>,
    pub(super) add_burn_media_calls: Vec<(String, String, Option<String>, String)>,
    // 登记状态写入记录（B15 断言 cancelled 用）。
    pub(super) burn_event_states: Vec<(String, String)>,
    // Return values for the purge calls.
    pub(super) purge_processed_result: u64,
    pub(super) purge_log_result: u64,
    pub(super) purge_events_result: u64,
    pub(super) purge_jobs_result: u64,
    // cutoff 断言（B14）。
    pub(super) purge_events_calls: Vec<i64>,
    pub(super) purge_jobs_calls: Vec<i64>,
    // 焚毁登记的作者表（event_id -> sender）。sweep 需要在入队前解析原作者，
    // 未登记的行会被判为死信，因此需要这两个用例显式登记作者。
    pub(super) burn_event_senders: std::collections::HashMap<String, String>,
    // 完整的焚毁登记行（event_id -> row）。消费路径需要 room_id/ttl/state，
    // 仅靠 sender 表不足以覆盖 consume 的分支断言。
    pub(super) burn_event_records: std::collections::HashMap<String, BurnEventRegistryRow>,
    // Redaction jobs seeded by tests and mutated by the redactor loop.
    pub(super) redaction_jobs: Vec<BurnRedactionJobRow>,
    // Failure injection for the sweep error path.
    pub(super) fail_log_burned: bool,
    pub(super) fail_mark_processed: bool,
    // B30：取消状态写入失败注入。
    pub(super) fail_set_burn_event_state: bool,
    // 媒体清理（B23 / 退避）用：待清理事件、媒体登记行、LIMIT 排除参数与调用记录。
    pub(super) due_media_events: Vec<String>,
    pub(super) burn_media_rows: Vec<BurnMediaRow>,
    pub(super) media_purge_due_excludes: Vec<Vec<String>>,
    pub(super) purged_media_events: Vec<String>,
}

impl Default for FakeBurnStoreState {
    fn default() -> Self {
        Self {
            settings: None,
            pending_burns: Vec::new(),
            processed_burns: Vec::new(),
            expired_burns: Vec::new(),
            user_stats: BurnStatsRow { total_burned: 0, total_pending: 0, rooms_enabled: 0 },
            user_default: None,
            set_settings_calls: Vec::new(),
            schedule_burn_calls: Vec::new(),
            cancel_burn_calls: Vec::new(),
            cancel_burn_result: true,
            mark_processed_calls: Vec::new(),
            increment_retry_count_calls: Vec::new(),
            mark_dead_letter_calls: Vec::new(),
            requeue_dead_letter_calls: Vec::new(),
            requeue_dead_letter_result: 0,
            dead_letter_media: Vec::new(),
            requeue_dead_letter_media_calls: Vec::new(),
            requeue_dead_letter_media_result: 0,
            log_burned_calls: Vec::new(),
            set_user_default_calls: Vec::new(),
            purge_processed_calls: Vec::new(),
            purge_log_calls: Vec::new(),
            purge_processed_limits: Vec::new(),
            purge_log_limits: Vec::new(),
            register_burn_event_calls: Vec::new(),
            add_burn_media_calls: Vec::new(),
            burn_event_states: Vec::new(),
            purge_processed_result: 0,
            purge_log_result: 0,
            purge_events_result: 0,
            purge_jobs_result: 0,
            purge_events_calls: Vec::new(),
            purge_jobs_calls: Vec::new(),
            redaction_jobs: Vec::new(),
            burn_event_senders: std::collections::HashMap::new(),
            burn_event_records: std::collections::HashMap::new(),
            fail_log_burned: false,
            fail_mark_processed: false,
            fail_set_burn_event_state: false,
            due_media_events: Vec::new(),
            burn_media_rows: Vec::new(),
            media_purge_due_excludes: Vec::new(),
            purged_media_events: Vec::new(),
        }
    }
}

/// Configurable BurnAfterReadStoreApi double. State is wrapped in a Mutex
/// so the mock is Send + Sync (required by `Arc<dyn BurnAfterReadStoreApi>`).
/// Tests lock the mutex to seed return values and assert on call history.
#[derive(Default)]
pub(super) struct FakeBurnStore {
    pub(super) state: Mutex<FakeBurnStoreState>,
}

impl FakeBurnStore {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn with_expired_burns(burns: Vec<BurnPendingRow>) -> Self {
        let store = Self::new();
        store.state.lock().expect("fake mutex poisoned").expired_burns = burns;
        store
    }

    pub(super) fn with_settings(settings: BurnSettingsRow) -> Self {
        let store = Self::new();
        store.state.lock().expect("fake mutex poisoned").settings = Some(settings);
        store
    }

    pub(super) fn with_pending_burns(burns: Vec<BurnPendingRow>) -> Self {
        let store = Self::new();
        store.state.lock().expect("fake mutex poisoned").pending_burns = burns;
        store
    }

    pub(super) fn with_processed_burns(burns: Vec<BurnPendingRow>) -> Self {
        let store = Self::new();
        store.state.lock().expect("fake mutex poisoned").processed_burns = burns;
        store
    }

    pub(super) fn with_stats(stats: BurnStatsRow) -> Self {
        let store = Self::new();
        store.state.lock().expect("fake mutex poisoned").user_stats = stats;
        store
    }

    pub(super) fn with_user_default(default_burn_ms: i64) -> Self {
        let store = Self::new();
        store.state.lock().expect("fake mutex poisoned").user_default = Some(BurnUserDefaultsRow {
            user_id: "@alice:ex.com".into(),
            default_burn_ms,
            created_ts: 0,
            updated_ts: None,
        });
        store
    }
}

#[async_trait::async_trait]
impl BurnAfterReadStoreApi for FakeBurnStore {
    async fn get_settings(&self, _u: &str, _r: &str) -> Result<Option<BurnSettingsRow>, sqlx::Error> {
        Ok(self.state.lock().expect("fake mutex poisoned").settings.clone())
    }
    async fn get_room_settings(&self, _r: &str) -> Result<Option<BurnSettingsRow>, sqlx::Error> {
        Ok(self.state.lock().expect("fake mutex poisoned").settings.clone())
    }
    async fn set_settings(
        &self,
        user_id: &str,
        room_id: &str,
        is_enabled: bool,
        burn_after_ms: i64,
    ) -> Result<BurnSettingsRow, sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        s.set_settings_calls.push((user_id.into(), room_id.into(), is_enabled, burn_after_ms));
        Ok(BurnSettingsRow {
            user_id: user_id.into(),
            room_id: room_id.into(),
            is_enabled,
            burn_after_ms,
            created_ts: 0,
            updated_ts: None,
        })
    }
    async fn schedule_burn(
        &self,
        user_id: &str,
        room_id: &str,
        event_id: &str,
        delete_ts: i64,
    ) -> Result<BurnPendingRow, sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        s.schedule_burn_calls.push((user_id.into(), room_id.into(), event_id.into(), delete_ts));
        Ok(BurnPendingRow {
            id: 0,
            user_id: user_id.into(),
            room_id: room_id.into(),
            event_id: event_id.into(),
            created_ts: 0,
            delete_ts,
            is_processed: false,
            retry_count: 0,
            last_error: None,
            is_dead_letter: false,
        })
    }
    async fn cancel_burn(&self, user_id: &str, room_id: &str, event_id: &str) -> Result<bool, sqlx::Error> {
        let mut state = self.state.lock().expect("fake mutex poisoned");
        state.cancel_burn_calls.push((user_id.into(), room_id.into(), event_id.into()));
        Ok(state.cancel_burn_result)
    }
    async fn get_pending_burns(&self, _u: &str, _r: &str) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        Ok(self.state.lock().expect("fake mutex poisoned").pending_burns.clone())
    }
    async fn get_processed_burns(
        &self,
        user_id: &str,
        room_id: &str,
        min_delete_ts: i64,
    ) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        let s = self.state.lock().expect("fake mutex poisoned");
        Ok(s.processed_burns
            .iter()
            .filter(|r| r.user_id == user_id && r.room_id == room_id && r.is_processed && r.delete_ts >= min_delete_ts)
            .cloned()
            .collect())
    }
    async fn list_burn_readers(&self, event_id: &str) -> Result<Vec<String>, sqlx::Error> {
        let s = self.state.lock().expect("fake mutex poisoned");
        let mut readers: Vec<String> = s
            .expired_burns
            .iter()
            .chain(s.pending_burns.iter())
            .chain(s.processed_burns.iter())
            .filter(|row| row.event_id == event_id)
            .map(|row| row.user_id.clone())
            .collect();
        readers.sort();
        readers.dedup();
        Ok(readers)
    }
    async fn purge_processed_burns(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        s.purge_processed_calls.push(cutoff_ts);
        s.purge_processed_limits.push(limit);
        // 服务层以「返回 0」为终止条件循环取批（B27）；假实现只在首次调用
        // 返回配置值，之后视为已清空，避免测试陷入死循环。
        Ok(std::mem::take(&mut s.purge_processed_result))
    }
    async fn purge_burn_log(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        s.purge_log_calls.push(cutoff_ts);
        s.purge_log_limits.push(limit);
        Ok(std::mem::take(&mut s.purge_log_result))
    }
    async fn get_expired_burns(&self, _now_ms: i64, limit: i64) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        // B-07: emulate the storage layer's dead-letter filter. The
        // service-side state may contain dead-letter rows for unit tests
        // that want to verify they are NOT picked up by the scanner.
        let s = self.state.lock().expect("fake mutex poisoned");
        Ok(s.expired_burns.iter().filter(|r| !r.is_dead_letter).take(limit as usize).cloned().collect())
    }
    async fn mark_burn_processed(&self, id: i64) -> Result<(), sqlx::Error> {
        self.state.lock().expect("fake mutex poisoned").mark_processed_calls.push(id);
        Ok(())
    }
    async fn mark_burn_processed_batch(&self, ids: &[i64]) -> Result<(), sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        if s.fail_mark_processed {
            return Err(sqlx::Error::Protocol("injected mark_burn_processed_batch failure".into()));
        }
        s.mark_processed_calls.extend(ids.to_vec());
        Ok(())
    }
    async fn increment_retry_count(&self, ids: &[i64], _now_ms: i64, last_error: &str) -> Result<(), sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        s.increment_retry_count_calls.push((ids.to_vec(), last_error.to_string()));
        // 同步更新行状态，让后续调用看到新的 retry_count。
        for row in s.expired_burns.iter_mut().filter(|row| ids.contains(&row.id)) {
            row.retry_count += 1;
            row.last_error = Some(last_error.to_string());
        }
        Ok(())
    }
    async fn mark_dead_letter(&self, ids: &[i64]) -> Result<(), sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        s.mark_dead_letter_calls.push(ids.to_vec());
        for row in s.expired_burns.iter_mut() {
            if ids.contains(&row.id) {
                row.is_dead_letter = true;
            }
        }
        Ok(())
    }
    async fn requeue_dead_letter_burns(&self, now_ms: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        s.requeue_dead_letter_calls.push((now_ms, limit));
        Ok(s.requeue_dead_letter_result)
    }
    async fn list_dead_letter_burns(
        &self,
        limit: i64,
        room_id: Option<&str>,
        user_id: Option<&str>,
        error_contains: Option<&str>,
        after_id: Option<i64>,
    ) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        let s = self.state.lock().expect("fake mutex poisoned");
        let mut rows: Vec<_> = s
            .pending_burns
            .iter()
            .filter(|p| p.is_dead_letter && !p.is_processed)
            .filter(|p| room_id.is_none_or(|room| p.room_id == room))
            .filter(|p| user_id.is_none_or(|user| p.user_id == user))
            .filter(|p| {
                error_contains.is_none_or(|needle| p.last_error.as_deref().is_some_and(|error| error.contains(needle)))
            })
            .filter(|p| after_id.is_none_or(|cursor| p.id > cursor))
            .cloned()
            .collect();
        rows.sort_by_key(|row| row.id);
        rows.truncate(limit.max(0) as usize);
        Ok(rows)
    }
    async fn list_dead_letter_media_events(
        &self,
        limit: i64,
        room_id: Option<&str>,
        user_id: Option<&str>,
        after_created_at: Option<i64>,
        after_event_id: Option<&str>,
    ) -> Result<Vec<String>, sqlx::Error> {
        let s = self.state.lock().expect("fake mutex poisoned");
        // The fake stores only ids, so it cannot honour these filters (storage DB tests cover them).
        let _ = (room_id, user_id, after_created_at, after_event_id);
        Ok(s.dead_letter_media.iter().take(limit.max(0) as usize).cloned().collect())
    }
    async fn requeue_dead_letter_media_events(&self, limit: i64) -> Result<u64, sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        s.requeue_dead_letter_media_calls.push(limit);
        Ok(s.requeue_dead_letter_media_result)
    }
    async fn log_burned_event(&self, user_id: &str, room_id: &str, event_id: &str, ts: i64) -> Result<(), sqlx::Error> {
        self.state.lock().expect("fake mutex poisoned").log_burned_calls.push((
            user_id.into(),
            room_id.into(),
            event_id.into(),
            ts,
        ));
        Ok(())
    }
    async fn log_burned_event_batch(&self, entries: &[(String, String, String, i64)]) -> Result<(), sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        if s.fail_log_burned {
            return Err(sqlx::Error::Protocol("injected log_burned_event_batch failure".into()));
        }
        s.log_burned_calls.extend(entries.to_vec());
        Ok(())
    }
    async fn get_user_stats(&self, _user_id: &str) -> Result<BurnStatsRow, sqlx::Error> {
        Ok(self.state.lock().expect("fake mutex poisoned").user_stats.clone())
    }
    async fn get_user_default(&self, _user_id: &str) -> Result<Option<BurnUserDefaultsRow>, sqlx::Error> {
        Ok(self.state.lock().expect("fake mutex poisoned").user_default.clone())
    }
    async fn set_user_default(&self, user_id: &str, default_burn_ms: i64) -> Result<(), sqlx::Error> {
        self.state.lock().expect("fake mutex poisoned").set_user_default_calls.push((user_id.into(), default_burn_ms));
        Ok(())
    }
    async fn register_burn_event(
        &self,
        event_id: &str,
        room_id: &str,
        sender: &str,
        ttl_ms: i64,
    ) -> Result<BurnEventRegistryRow, sqlx::Error> {
        self.state.lock().expect("fake mutex poisoned").register_burn_event_calls.push((
            event_id.into(),
            room_id.into(),
            sender.into(),
            ttl_ms,
        ));
        Ok(BurnEventRegistryRow {
            event_id: event_id.into(),
            room_id: room_id.into(),
            sender: sender.into(),
            ttl_ms,
            state: "sent".into(),
            created_at: 0,
        })
    }
    async fn get_burn_event(&self, event_id: &str) -> Result<Option<BurnEventRegistryRow>, sqlx::Error> {
        let s = self.state.lock().expect("fake mutex poisoned");
        if let Some(row) = s.burn_event_records.get(event_id) {
            return Ok(Some(row.clone()));
        }
        Ok(s.burn_event_senders.get(event_id).map(|sender| BurnEventRegistryRow {
            event_id: event_id.into(),
            room_id: String::new(),
            sender: sender.clone(),
            ttl_ms: 0,
            state: "sent".into(),
            created_at: 0,
        }))
    }
    async fn set_burn_event_state(&self, event_id: &str, state: &str) -> Result<(), sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        if s.fail_set_burn_event_state {
            return Err(sqlx::Error::Protocol("injected set_burn_event_state failure".into()));
        }
        s.burn_event_states.push((event_id.into(), state.into()));
        Ok(())
    }
    async fn add_burn_media(
        &self,
        event_id: &str,
        url: &str,
        thumbnail_url: Option<&str>,
        uploader: &str,
    ) -> Result<(), sqlx::Error> {
        self.state.lock().expect("fake mutex poisoned").add_burn_media_calls.push((
            event_id.into(),
            url.into(),
            thumbnail_url.map(Into::into),
            uploader.into(),
        ));
        Ok(())
    }
    async fn list_burn_media(&self, event_id: &str) -> Result<Vec<BurnMediaRow>, sqlx::Error> {
        let s = self.state.lock().expect("fake mutex poisoned");
        Ok(s.burn_media_rows.iter().filter(|row| row.event_id == event_id).cloned().collect())
    }
    async fn count_burn_media_refs(&self, _url: &str, _exclude_event_id: &str) -> Result<i64, sqlx::Error> {
        Ok(0)
    }
    async fn delete_burn_media(&self, event_id: &str) -> Result<(), sqlx::Error> {
        self.state.lock().expect("fake mutex poisoned").purged_media_events.push(event_id.into());
        Ok(())
    }
    async fn list_media_purge_due(
        &self,
        _grace_ms: i64,
        _now_ms: i64,
        limit: i64,
        exclude_event_ids: &[String],
    ) -> Result<Vec<String>, sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        s.media_purge_due_excludes.push(exclude_event_ids.to_vec());
        Ok(s.due_media_events
            .iter()
            .filter(|id| !exclude_event_ids.contains(id))
            .take(limit.max(0) as usize)
            .cloned()
            .collect())
    }
    async fn enqueue_redaction_job(
        &self,
        event_id: &str,
        room_id: &str,
        sender: &str,
        due_ts: i64,
    ) -> Result<(), sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        if s.redaction_jobs.iter().any(|j| j.event_id == event_id) {
            return Ok(());
        }
        let id = (s.redaction_jobs.len() as i64) + 1;
        s.redaction_jobs.push(BurnRedactionJobRow {
            id,
            event_id: event_id.into(),
            room_id: room_id.into(),
            sender: sender.into(),
            due_ts,
            retry_count: 0,
            last_error: None,
            state: "queued".into(),
            created_at: 0,
        });
        Ok(())
    }
    async fn claim_due_redaction_jobs(&self, now_ms: i64, limit: i64) -> Result<Vec<BurnRedactionJobRow>, sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        let mut claimed = Vec::new();
        for job in s.redaction_jobs.iter_mut() {
            if claimed.len() as i64 >= limit {
                break;
            }
            if job.state == "queued" && job.due_ts <= now_ms {
                job.state = "redacting".into();
                job.due_ts = now_ms;
                claimed.push(job.clone());
            }
        }
        Ok(claimed)
    }
    async fn reclaim_stale_redaction_jobs(&self, stale_before_ms: i64) -> Result<u64, sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        let mut reclaimed = 0u64;
        for job in s.redaction_jobs.iter_mut() {
            if job.state == "redacting" && job.due_ts <= stale_before_ms {
                // B17: 回收同样消耗重试预算。
                job.retry_count += 1;
                job.state = if job.retry_count >= 5 { "failed" } else { "queued" }.into();
                job.last_error.get_or_insert_with(|| "reclaimed after stale redacting".into());
                reclaimed += 1;
            }
        }
        Ok(reclaimed)
    }
    async fn finish_redaction_job(&self, id: i64) -> Result<(), sqlx::Error> {
        if let Some(job) =
            self.state.lock().expect("fake mutex poisoned").redaction_jobs.iter_mut().find(|j| j.id == id)
        {
            job.state = "done".into();
        }
        Ok(())
    }
    async fn fail_redaction_job(&self, id: i64, last_error: &str) -> Result<(), sqlx::Error> {
        if let Some(job) =
            self.state.lock().expect("fake mutex poisoned").redaction_jobs.iter_mut().find(|j| j.id == id)
        {
            job.retry_count += 1;
            job.last_error = Some(last_error.into());
            job.state = if job.retry_count >= 5 { "failed" } else { "queued" }.into();
        }
        Ok(())
    }
    async fn requeue_failed_redaction_jobs(&self, now_ms: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        let mut replayed = 0u64;
        for job in s.redaction_jobs.iter_mut().filter(|j| j.state == "failed").take(limit as usize) {
            job.state = "queued".into();
            job.retry_count = 0;
            job.due_ts = now_ms;
            replayed += 1;
        }
        Ok(replayed)
    }
    async fn mark_redaction_job_dry_run(&self, id: i64) -> Result<(), sqlx::Error> {
        if let Some(job) =
            self.state.lock().expect("fake mutex poisoned").redaction_jobs.iter_mut().find(|j| j.id == id)
        {
            job.state = "dry_run".into();
        }
        Ok(())
    }
    async fn requeue_dry_run_redaction_jobs(&self, now_ms: i64) -> Result<u64, sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        let mut requeued = 0u64;
        for job in s.redaction_jobs.iter_mut().filter(|j| j.state == "dry_run") {
            job.state = "queued".into();
            job.due_ts = now_ms;
            requeued += 1;
        }
        Ok(requeued)
    }
    async fn purge_burn_events(&self, cutoff_ts: i64, _limit: i64) -> Result<u64, sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        s.purge_events_calls.push(cutoff_ts);
        Ok(s.purge_events_result)
    }
    async fn purge_redaction_jobs(&self, cutoff_ts: i64, _limit: i64) -> Result<u64, sqlx::Error> {
        let mut s = self.state.lock().expect("fake mutex poisoned");
        s.purge_jobs_calls.push(cutoff_ts);
        Ok(s.purge_jobs_result)
    }
    async fn redaction_job_stats(&self) -> Result<synapse_storage::BurnRedactionJobStats, sqlx::Error> {
        let s = self.state.lock().expect("fake mutex poisoned");
        let mut stats = synapse_storage::BurnRedactionJobStats::default();
        for job in s.redaction_jobs.iter() {
            match job.state.as_str() {
                "queued" => stats.queued += 1,
                "redacting" => stats.redacting += 1,
                "dry_run" => stats.dry_run += 1,
                "done" => stats.done += 1,
                "failed" => stats.failed += 1,
                _ => {}
            }
        }
        Ok(stats)
    }
}
