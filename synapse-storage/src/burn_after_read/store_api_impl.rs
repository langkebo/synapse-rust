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

    async fn cancel_burn(&self, user_id: &str, room_id: &str, event_id: &str) -> Result<(), sqlx::Error> {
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

    async fn purge_processed_burns(&self, cutoff_ts: i64) -> Result<u64, sqlx::Error> {
        self.purge_processed_burns(cutoff_ts).await
    }

    async fn purge_burn_log(&self, cutoff_ts: i64) -> Result<u64, sqlx::Error> {
        self.purge_burn_log(cutoff_ts).await
    }

    async fn get_expired_burns(&self, now_ms: i64) -> Result<Vec<BurnPendingRow>, sqlx::Error> {
        self.get_expired_burns(now_ms).await
    }

    async fn mark_burn_processed(&self, id: i64) -> Result<(), sqlx::Error> {
        self.mark_burn_processed(id).await
    }

    async fn mark_burn_processed_batch(&self, ids: &[i64]) -> Result<(), sqlx::Error> {
        self.mark_burn_processed_batch(ids).await
    }

    async fn increment_retry_count(&self, ids: &[i64], last_error: &str) -> Result<(), sqlx::Error> {
        self.increment_retry_count(ids, last_error).await
    }

    async fn mark_dead_letter(&self, ids: &[i64]) -> Result<(), sqlx::Error> {
        self.mark_dead_letter(ids).await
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

    async fn get_user_stats(&self, user_id: &str) -> Result<BurnStatsRow, sqlx::Error> {
        self.get_user_stats(user_id).await
    }

    async fn get_user_default(&self, user_id: &str) -> Result<Option<BurnUserDefaultsRow>, sqlx::Error> {
        self.get_user_default(user_id).await
    }

    async fn set_user_default(&self, user_id: &str, default_burn_ms: i64) -> Result<(), sqlx::Error> {
        self.set_user_default(user_id, default_burn_ms).await
    }
}
