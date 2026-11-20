use super::*;
use synapse_common::current_timestamp_millis;

impl RoomSummaryStorage {
    /// See [`get_stats`].
    pub async fn get_stats(&self, room_id: &str) -> Result<Option<RoomSummaryStats>, sqlx::Error> {
        let row = sqlx::query_as!(
            RoomSummaryStats,
            r"SELECT id::BIGINT AS id, room_id, total_events::BIGINT AS total_events, total_state_events::BIGINT AS total_state_events, total_messages::BIGINT AS total_messages, total_media::BIGINT AS total_media, storage_size::BIGINT AS storage_size, last_updated_ts::BIGINT AS last_updated_ts FROM room_summary_stats WHERE room_id = $1",
            room_id
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`update_stats`].
    pub async fn update_stats(
        &self,
        room_id: &str,
        total_events: i64,
        total_state_events: i64,
        total_messages: i64,
        total_media: i64,
        storage_size: i64,
    ) -> Result<RoomSummaryStats, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            RoomSummaryStats,
            r"
            INSERT INTO room_summary_stats (room_id, total_events, total_state_events, total_messages, total_media, storage_size, last_updated_ts)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ON CONFLICT (room_id) DO UPDATE SET
                total_events = EXCLUDED.total_events,
                total_state_events = EXCLUDED.total_state_events,
                total_messages = EXCLUDED.total_messages,
                total_media = EXCLUDED.total_media,
                storage_size = EXCLUDED.storage_size,
                last_updated_ts = EXCLUDED.last_updated_ts
            RETURNING id::BIGINT AS id, room_id, total_events::BIGINT AS total_events, total_state_events::BIGINT AS total_state_events, total_messages::BIGINT AS total_messages, total_media::BIGINT AS total_media, storage_size::BIGINT AS storage_size, last_updated_ts::BIGINT AS last_updated_ts
            ",
            room_id,
            total_events,
            total_state_events,
            total_messages,
            total_media,
            storage_size,
            now
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`queue_update`].
    pub async fn queue_update(
        &self,
        room_id: &str,
        event_id: &str,
        event_type: &str,
        state_key: Option<&str>,
        priority: i32,
    ) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query!(
            r"
            INSERT INTO room_summary_update_queue (room_id, event_id, event_type, state_key, priority, created_ts)
            VALUES ($1, $2, $3, $4, $5, $6)
            ",
            room_id,
            event_id,
            event_type,
            state_key,
            priority,
            now
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`get_pending_updates`].
    pub async fn get_pending_updates(&self, limit: i64) -> Result<Vec<RoomSummaryUpdateQueueItem>, sqlx::Error> {
        let rows = sqlx::query_as!(
            RoomSummaryUpdateQueueItem,
            r"
            SELECT id, room_id, event_id, event_type, state_key, priority, status, created_ts, processed_ts, error_message, retry_count
            FROM room_summary_update_queue
            WHERE status = 'pending'
            ORDER BY priority DESC, created_ts ASC, id ASC
            LIMIT $1
            FOR UPDATE SKIP LOCKED
            ",
            limit
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`mark_update_processed`].
    pub async fn mark_update_processed(&self, id: i64) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query!(
            "UPDATE room_summary_update_queue SET status = 'processed', processed_ts = $2 WHERE id = $1",
            id,
            now
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`mark_update_failed`].
    pub async fn mark_update_failed(&self, id: i64, error: &str) -> Result<(), sqlx::Error> {
        tracing::warn!(id = id, error = %error, "Marking room summary update as failed");
        sqlx::query!(
            r"
            UPDATE room_summary_update_queue SET
                status = 'failed',
                error_message = $2,
                retry_count = retry_count + 1
            WHERE id = $1
            ",
            id,
            error
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }
}
