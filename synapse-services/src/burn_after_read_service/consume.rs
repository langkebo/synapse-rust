//! Per-reader pending/processed rows, cancellation, and burn scheduling.

use super::*;

impl BurnAfterReadService {
    /// See [`get_pending_burns`].
    ///
    /// Returns unprocessed rows *plus* rows processed within the last
    /// [`BURN_PENDING_RETENTION_MS`]. Without the latter, a client that was
    /// offline while the sweep ran would never learn that its copy burned.
    pub async fn get_pending_burns(&self, user_id: &str, room_id: &str) -> ApiResult<Vec<BurnEvent>> {
        let mut rows = self
            .storage
            .get_pending_burns(user_id, room_id)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to get pending burns", e))?;

        let processed_cutoff = current_timestamp_millis() - BURN_PENDING_RETENTION_MS;
        let processed = self
            .storage
            .get_processed_burns(user_id, room_id, processed_cutoff)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to get processed burns", e))?;
        rows.extend(processed);

        rows.sort_by_key(|r| (r.delete_ts, r.id));
        rows.dedup_by_key(|r| r.id);

        Ok(rows
            .into_iter()
            .map(|r| BurnEvent {
                id: r.id,
                event_id: r.event_id,
                room_id: r.room_id,
                user_id: r.user_id,
                created_ts: r.created_ts,
                delete_ts: r.delete_ts,
                is_processed: r.is_processed,
                is_dead_letter: r.is_dead_letter,
            })
            .collect())
    }

    /// See [`cancel_burn`].
    pub async fn cancel_burn(&self, user_id: &str, room_id: &str, event_id: &str) -> ApiResult<()> {
        self.storage
            .cancel_burn(user_id, room_id, event_id)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to cancel burn", e))?;

        Ok(())
    }

    /// See [`delete_burned_message`].
    ///
    /// Records that `user_id`'s copy of `event_id` has burned. The event itself
    /// is left untouched: see the struct docs for why the server must not
    /// redact it.
    pub async fn delete_burned_message(&self, user_id: &str, room_id: &str, event_id: &str) -> ApiResult<()> {
        // B0-3：记录焚毁同样受准入约束，避免绕过 enable 的 403 直接写 pending 行。
        self.ensure_burn_eligible(room_id, user_id).await?;

        let now = current_timestamp_millis();

        self.storage
            .log_burned_event(user_id, room_id, event_id, now)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to log burned event", e))?;

        Ok(())
    }

    /// See [`schedule_burn`].
    ///
    /// Returns the effective deletion deadline. Re-scheduling the same event
    /// never pushes an existing deadline back: the storage layer keeps the
    /// earlier of the two, so a client re-reading a message cannot extend its
    /// lifetime indefinitely.
    pub async fn schedule_burn(
        &self,
        user_id: &str,
        room_id: &str,
        event_id: &str,
        burn_after_ms: i64,
    ) -> ApiResult<i64> {
        // B2：mark/read 入口同样受 1:1 私密好友准入约束，房间在启用后
        // 变为不合格（例如第三人加入）时也必须 403。
        self.ensure_burn_eligible(room_id, user_id).await?;

        let now = current_timestamp_millis();
        let delete_at = now + burn_after_ms;

        let row = self
            .storage
            .schedule_burn(user_id, room_id, event_id, delete_at)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to schedule burn", e))?;

        Ok(row.delete_ts)
    }
}
