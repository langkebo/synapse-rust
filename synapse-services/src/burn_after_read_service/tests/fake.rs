//! Shared test doubles for the burn-after-read service tests.

use super::*;
use synapse_storage::BurnRedactionJobRow;

/// Minimal no-op fake so `process_expired_burns` does nothing (no expired
/// rows), letting us exercise the processor loop's shutdown behavior.
pub(super) struct NoopBurnStore;

#[async_trait::async_trait]
impl BurnAfterReadStoreApi for NoopBurnStore {
    async fn get_settings(&self, _u: &str, _r: &str) -> Result<Option<BurnSettingsRow>, sqlx::Error> {
        Ok(None)
    }
    async fn get_room_settings(&self, _r: &str) -> Result<Option<BurnSettingsRow>, sqlx::Error> {
        Ok(None)
    }
    async fn set_settings(
        &self,
        user_id: &str,
        room_id: &str,
        is_enabled: bool,
        burn_after_ms: i64,
    ) -> Result<BurnSettingsRow, sqlx::Error> {
        Ok(BurnSettingsRow {
            user_id: user_id.to_string(),
            room_id: room_id.to_string(),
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
        Ok(BurnPendingRow {
            id: 0,
            user_id: user_id.to_string(),
            room_id: room_id.to_string(),
            event_id: event_id.to_string(),
            created_ts: 0,
            delete_ts,
            is_processed: false,
            retry_count: 0,
            last_error: None,
            is_dead_letter: false,
        })
    }
    async fn cancel_burn(&self, _u: &str, _r: &str, _e: &str) -> Result<bool, sqlx::Error> {
        Ok(true)
    }
    async fn get_pending_burns(&self, _u: &str, _r: &str) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        Ok(Vec::new())
    }
    async fn get_processed_burns(
        &self,
        _u: &str,
        _r: &str,
        _min_delete_ts: i64,
    ) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        Ok(Vec::new())
    }
    async fn list_burn_readers(&self, _event_id: &str) -> Result<Vec<String>, sqlx::Error> {
        Ok(Vec::new())
    }
    async fn purge_processed_burns(&self, _cutoff_ts: i64, _limit: i64) -> Result<u64, sqlx::Error> {
        Ok(0)
    }
    async fn purge_burn_log(&self, _cutoff_ts: i64, _limit: i64) -> Result<u64, sqlx::Error> {
        Ok(0)
    }
    async fn get_expired_burns(&self, _now_ms: i64, _limit: i64) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        Ok(Vec::new())
    }
    async fn mark_burn_processed(&self, _id: i64) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn mark_burn_processed_batch(&self, _ids: &[i64]) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn increment_retry_count(&self, _ids: &[i64], _now_ms: i64, _err: &str) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn mark_dead_letter(&self, _ids: &[i64]) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn requeue_dead_letter_burns(&self, _now_ms: i64, _limit: i64) -> Result<u64, sqlx::Error> {
        Ok(0)
    }
    async fn list_dead_letter_burns(
        &self,
        _limit: i64,
        _room_id: Option<&str>,
        _user_id: Option<&str>,
        _error_contains: Option<&str>,
        _after_id: Option<i64>,
    ) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        Ok(Vec::new())
    }
    async fn list_dead_letter_media_events(
        &self,
        _limit: i64,
        _room_id: Option<&str>,
        _user_id: Option<&str>,
        _after_created_at: Option<i64>,
        _after_event_id: Option<&str>,
    ) -> Result<Vec<String>, sqlx::Error> {
        Ok(Vec::new())
    }
    async fn requeue_dead_letter_media_events(&self, _limit: i64) -> Result<u64, sqlx::Error> {
        Ok(0)
    }
    async fn log_burned_event(&self, _u: &str, _r: &str, _e: &str, _ts: i64) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn log_burned_event_batch(&self, _entries: &[(String, String, String, i64)]) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn get_user_stats(&self, _user_id: &str) -> Result<BurnStatsRow, sqlx::Error> {
        Ok(BurnStatsRow { total_burned: 0, total_pending: 0, rooms_enabled: 0 })
    }
    async fn get_user_default(&self, _user_id: &str) -> Result<Option<BurnUserDefaultsRow>, sqlx::Error> {
        Ok(None)
    }
    async fn set_user_default(&self, _user_id: &str, _default_burn_ms: i64) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn register_burn_event(
        &self,
        event_id: &str,
        room_id: &str,
        sender: &str,
        ttl_ms: i64,
    ) -> Result<BurnEventRegistryRow, sqlx::Error> {
        Ok(BurnEventRegistryRow {
            event_id: event_id.to_string(),
            room_id: room_id.to_string(),
            sender: sender.to_string(),
            ttl_ms,
            state: "sent".to_string(),
            created_at: 0,
        })
    }
    async fn get_burn_event(&self, _event_id: &str) -> Result<Option<BurnEventRegistryRow>, sqlx::Error> {
        Ok(None)
    }
    async fn set_burn_event_state(&self, _event_id: &str, _state: &str) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn add_burn_media(
        &self,
        _event_id: &str,
        _url: &str,
        _thumbnail_url: Option<&str>,
        _uploader: &str,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn list_burn_media(&self, _event_id: &str) -> Result<Vec<BurnMediaRow>, sqlx::Error> {
        Ok(Vec::new())
    }
    async fn count_burn_media_refs(&self, _url: &str, _exclude_event_id: &str) -> Result<i64, sqlx::Error> {
        Ok(0)
    }
    async fn delete_burn_media(&self, _event_id: &str) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn list_media_purge_due(
        &self,
        _grace_ms: i64,
        _now_ms: i64,
        _limit: i64,
        _exclude_event_ids: &[String],
    ) -> Result<Vec<String>, sqlx::Error> {
        Ok(Vec::new())
    }
    async fn enqueue_redaction_job(
        &self,
        _event_id: &str,
        _room_id: &str,
        _sender: &str,
        _due_ts: i64,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn claim_due_redaction_jobs(
        &self,
        _now_ms: i64,
        _limit: i64,
    ) -> Result<Vec<BurnRedactionJobRow>, sqlx::Error> {
        Ok(Vec::new())
    }
    async fn reclaim_stale_redaction_jobs(&self, _stale_before_ms: i64) -> Result<u64, sqlx::Error> {
        Ok(0)
    }
    async fn finish_redaction_job(&self, _id: i64) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn fail_redaction_job(&self, _id: i64, _last_error: &str) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn requeue_failed_redaction_jobs(&self, _now_ms: i64, _limit: i64) -> Result<u64, sqlx::Error> {
        Ok(0)
    }
    async fn mark_redaction_job_dry_run(&self, _id: i64) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn requeue_dry_run_redaction_jobs(&self, _now_ms: i64) -> Result<u64, sqlx::Error> {
        Ok(0)
    }
    async fn purge_burn_events(&self, _cutoff_ts: i64, _limit: i64) -> Result<u64, sqlx::Error> {
        Ok(0)
    }
    async fn purge_redaction_jobs(&self, _cutoff_ts: i64, _limit: i64) -> Result<u64, sqlx::Error> {
        Ok(0)
    }
    async fn redaction_job_stats(&self) -> Result<synapse_storage::BurnRedactionJobStats, sqlx::Error> {
        Ok(synapse_storage::BurnRedactionJobStats::default())
    }
}
