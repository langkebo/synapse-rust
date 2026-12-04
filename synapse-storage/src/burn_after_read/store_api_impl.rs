use super::*;

// ── Delegation impl for the Postgres BurnAfterReadStorage ────────────

#[async_trait]
impl BurnAfterReadStoreApi for BurnAfterReadStorage {
    async fn get_settings(&self, user_id: &str, room_id: &str) -> Result<Option<BurnSettingsRow>, sqlx::Error> {
        self.get_settings(user_id, room_id).await
    }

    async fn get_room_settings(&self, room_id: &str) -> Result<Option<BurnSettingsRow>, sqlx::Error> {
        self.get_room_settings(room_id).await
    }

    async fn set_settings(
        &self,
        user_id: &str,
        room_id: &str,
        is_enabled: bool,
        burn_after_ms: i64,
    ) -> Result<BurnSettingsRow, sqlx::Error> {
        self.set_settings(user_id, room_id, is_enabled, burn_after_ms).await
    }

    async fn schedule_burn(
        &self,
        user_id: &str,
        room_id: &str,
        event_id: &str,
        delete_ts: i64,
    ) -> Result<BurnPendingRow, sqlx::Error> {
        self.schedule_burn(user_id, room_id, event_id, delete_ts).await
    }

    async fn cancel_burn(&self, user_id: &str, room_id: &str, event_id: &str) -> Result<bool, sqlx::Error> {
        self.cancel_burn(user_id, room_id, event_id).await
    }

    async fn get_pending_burns(&self, user_id: &str, room_id: &str) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        self.get_pending_burns(user_id, room_id).await
    }

    async fn get_processed_burns(
        &self,
        user_id: &str,
        room_id: &str,
        min_delete_ts: i64,
    ) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        self.get_processed_burns(user_id, room_id, min_delete_ts).await
    }

    async fn list_burn_readers(&self, event_id: &str) -> Result<Vec<String>, sqlx::Error> {
        self.list_burn_readers(event_id).await
    }

    async fn purge_processed_burns(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error> {
        self.purge_processed_burns(cutoff_ts, limit).await
    }

    async fn purge_burn_log(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error> {
        self.purge_burn_log(cutoff_ts, limit).await
    }

    async fn get_expired_burns(&self, now_ms: i64, limit: i64) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        self.get_expired_burns(now_ms, limit).await
    }

    async fn mark_burn_processed(&self, id: i64) -> Result<(), sqlx::Error> {
        self.mark_burn_processed(id).await
    }

    async fn mark_burn_processed_batch(&self, ids: &[i64]) -> Result<(), sqlx::Error> {
        self.mark_burn_processed_batch(ids).await
    }

    async fn increment_retry_count(&self, ids: &[i64], now_ms: i64, last_error: &str) -> Result<(), sqlx::Error> {
        self.increment_retry_count(ids, now_ms, last_error).await
    }

    async fn mark_dead_letter(&self, ids: &[i64]) -> Result<(), sqlx::Error> {
        self.mark_dead_letter(ids).await
    }

    async fn requeue_dead_letter_burns(&self, now_ms: i64, limit: i64) -> Result<u64, sqlx::Error> {
        self.requeue_dead_letter_burns(now_ms, limit).await
    }

    async fn list_dead_letter_burns(
        &self,
        limit: i64,
        room_id: Option<&str>,
        user_id: Option<&str>,
        error_contains: Option<&str>,
        after_id: Option<i64>,
    ) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        self.list_dead_letter_burns(limit, room_id, user_id, error_contains, after_id).await
    }

    async fn list_dead_letter_media_events(
        &self,
        limit: i64,
        room_id: Option<&str>,
        user_id: Option<&str>,
        after_created_at: Option<i64>,
        after_event_id: Option<&str>,
    ) -> Result<Vec<String>, sqlx::Error> {
        self.list_dead_letter_media_events(limit, room_id, user_id, after_created_at, after_event_id).await
    }

    async fn requeue_dead_letter_media_events(&self, limit: i64) -> Result<u64, sqlx::Error> {
        self.requeue_dead_letter_media_events(limit).await
    }

    async fn log_burned_event(
        &self,
        user_id: &str,
        room_id: &str,
        event_id: &str,
        burned_ts: i64,
    ) -> Result<(), sqlx::Error> {
        self.log_burned_event(user_id, room_id, event_id, burned_ts).await
    }

    async fn log_burned_event_batch(&self, entries: &[(String, String, String, i64)]) -> Result<(), sqlx::Error> {
        self.log_burned_event_batch(entries).await
    }

    async fn finalize_expired_batch(
        &self,
        log_entries: &[(String, String, String, i64)],
        processed_ids: &[i64],
        jobs: &[BurnRedactionJobSpec],
        dead_letter_ids: &[i64],
    ) -> Result<bool, sqlx::Error> {
        self.finalize_expired_batch(log_entries, processed_ids, jobs, dead_letter_ids).await
    }

    async fn get_user_stats(&self, user_id: &str) -> Result<BurnStatsRow, sqlx::Error> {
        self.get_user_stats(user_id).await
    }

    async fn get_user_default(&self, user_id: &str) -> Result<Option<BurnUserDefaultsRow>, sqlx::Error> {
        self.get_user_default(user_id).await
    }

    async fn set_user_default(&self, user_id: &str, default_burn_ms: i64) -> Result<(), sqlx::Error> {
        self.set_user_default(user_id, default_burn_ms).await
    }

    async fn register_burn_event(
        &self,
        event_id: &str,
        room_id: &str,
        sender: &str,
        ttl_ms: i64,
    ) -> Result<BurnEventRegistryRow, sqlx::Error> {
        self.register_burn_event(event_id, room_id, sender, ttl_ms).await
    }

    async fn get_burn_event(&self, event_id: &str) -> Result<Option<BurnEventRegistryRow>, sqlx::Error> {
        self.get_burn_event(event_id).await
    }

    async fn get_burn_events_batch(&self, event_ids: &[String]) -> Result<Vec<BurnEventRegistryRow>, sqlx::Error> {
        self.get_burn_events_batch(event_ids).await
    }

    async fn set_burn_event_state(&self, event_id: &str, state: &str) -> Result<(), sqlx::Error> {
        self.set_burn_event_state(event_id, state).await
    }

    async fn add_burn_media(
        &self,
        event_id: &str,
        url: &str,
        thumbnail_url: Option<&str>,
        uploader: &str,
    ) -> Result<(), sqlx::Error> {
        self.add_burn_media(event_id, url, thumbnail_url, uploader).await
    }

    async fn list_burn_media(&self, event_id: &str) -> Result<Vec<BurnMediaRow>, sqlx::Error> {
        self.list_burn_media(event_id).await
    }

    async fn count_burn_media_refs(&self, url: &str, exclude_event_id: &str) -> Result<i64, sqlx::Error> {
        self.count_burn_media_refs(url, exclude_event_id).await
    }

    async fn delete_burn_media(&self, event_id: &str) -> Result<(), sqlx::Error> {
        self.delete_burn_media(event_id).await
    }

    async fn list_media_purge_due(
        &self,
        grace_ms: i64,
        now_ms: i64,
        limit: i64,
        exclude_event_ids: &[String],
    ) -> Result<Vec<String>, sqlx::Error> {
        self.list_media_purge_due(grace_ms, now_ms, limit, exclude_event_ids).await
    }

    async fn enqueue_redaction_job(
        &self,
        event_id: &str,
        room_id: &str,
        sender: &str,
        due_ts: i64,
    ) -> Result<(), sqlx::Error> {
        self.enqueue_redaction_job(event_id, room_id, sender, due_ts).await
    }

    async fn claim_due_redaction_jobs(&self, now_ms: i64, limit: i64) -> Result<Vec<BurnRedactionJobRow>, sqlx::Error> {
        self.claim_due_redaction_jobs(now_ms, limit).await
    }

    async fn reclaim_stale_redaction_jobs(&self, stale_before_ms: i64) -> Result<u64, sqlx::Error> {
        self.reclaim_stale_redaction_jobs(stale_before_ms).await
    }

    async fn finish_redaction_job(&self, id: i64) -> Result<(), sqlx::Error> {
        self.finish_redaction_job(id).await
    }

    async fn fail_redaction_job(&self, id: i64, last_error: &str) -> Result<(), sqlx::Error> {
        self.fail_redaction_job(id, last_error).await
    }

    async fn requeue_failed_redaction_jobs(&self, now_ms: i64, limit: i64) -> Result<u64, sqlx::Error> {
        self.requeue_failed_redaction_jobs(now_ms, limit).await
    }

    async fn mark_redaction_job_dry_run(&self, id: i64) -> Result<(), sqlx::Error> {
        self.mark_redaction_job_dry_run(id).await
    }

    async fn requeue_dry_run_redaction_jobs(&self, now_ms: i64) -> Result<u64, sqlx::Error> {
        self.requeue_dry_run_redaction_jobs(now_ms).await
    }

    async fn purge_burn_events(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error> {
        self.purge_burn_events(cutoff_ts, limit).await
    }

    async fn purge_redaction_jobs(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error> {
        self.purge_redaction_jobs(cutoff_ts, limit).await
    }

    async fn redaction_job_stats(&self) -> Result<BurnRedactionJobStats, sqlx::Error> {
        self.redaction_job_stats().await
    }
}
