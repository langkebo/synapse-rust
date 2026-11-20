use super::*;
use synapse_common::current_timestamp_millis;

impl SlidingSyncStorage {
    /// See [`delete_room`].
    pub async fn delete_room(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        conn_id: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            DELETE FROM sliding_sync_rooms
            WHERE user_id = $1 AND device_id = $2 AND room_id = $3 AND (conn_id = $4 OR ($4 IS NULL AND conn_id IS NULL))
            ",
            user_id,
            device_id,
            room_id,
            conn_id
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// B-1.5: Batch variant of [`delete_room`] for sliding-sync unsubscribe.
    ///
    /// Replaces an N+1 `for room_id in rooms { delete_room(...) }` loop with a
    /// single round-trip.  Returns the number of rows actually deleted (0 is a
    /// valid no-op result — same as a single-row delete against a missing row).
    ///
    /// Empty `room_ids` short-circuits to `Ok(0)` without touching the DB so
    /// callers don't need to add a separate guard (mirrors the pattern used in
    /// `get_receipts_for_rooms` and `get_room_account_data` in this file).
    pub async fn delete_rooms_batch(
        &self,
        user_id: &str,
        device_id: &str,
        room_ids: &[String],
        conn_id: Option<&str>,
    ) -> Result<u64, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(0);
        }

        let result = sqlx::query!(
            r"
            DELETE FROM sliding_sync_rooms
            WHERE user_id = $1 AND device_id = $2
              AND room_id = ANY($3::text[])
              AND (conn_id = $4 OR ($4 IS NULL AND conn_id IS NULL))
            ",
            user_id,
            device_id,
            room_ids,
            conn_id
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// See [`update_notification_counts`].
    pub async fn update_notification_counts(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        conn_id: Option<&str>,
        highlight_count: i32,
        notification_count: i32,
    ) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query!(
            r"
            UPDATE sliding_sync_rooms
            SET highlight_count = $5, notification_count = $6, updated_ts = $7
            WHERE user_id = $1 AND device_id = $2 AND room_id = $3 AND (conn_id = $4 OR ($4 IS NULL AND conn_id IS NULL))
            ",
            user_id,
            device_id,
            room_id,
            conn_id,
            highlight_count,
            notification_count,
            now
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`bump_room`].
    pub async fn bump_room(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        conn_id: Option<&str>,
        bump_stamp: i64,
    ) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query!(
            r"
            UPDATE sliding_sync_rooms
            SET bump_stamp = GREATEST(bump_stamp, $5), updated_ts = $6
            WHERE user_id = $1 AND device_id = $2 AND room_id = $3 AND (conn_id = $4 OR ($4 IS NULL AND conn_id IS NULL))
            ",
            user_id,
            device_id,
            room_id,
            conn_id,
            bump_stamp,
            now
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }
}
