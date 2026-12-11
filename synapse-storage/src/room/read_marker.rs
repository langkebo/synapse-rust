//! 已读标记（read markers）的读写路径。
//!
//! 2026-12-11（CQ-04）：从 `room/mod.rs` 拆出，行为不变。

use super::*;
use synapse_common::current_timestamp_millis;

impl RoomStorage {
    /// Look up the `origin_server_ts` of an event by id. Returns `None` if the
    /// event does not exist (e.g. already purged). Used to populate the
    /// redundant `read_markers.origin_server_ts` column so that
    /// `get_unread_counts` can recover `last_read_ts` after `purge_history`
    /// deletes the referenced event (P1-7).
    async fn lookup_event_origin_server_ts(&self, event_id: &str) -> Result<Option<i64>, sqlx::Error> {
        let ts = sqlx::query_scalar!("SELECT origin_server_ts FROM events WHERE event_id = $1", event_id)
            .fetch_optional(&*self.pool)
            .await?;
        Ok(ts)
    }

    /// See [`update_read_marker`].
    pub async fn update_read_marker(&self, room_id: &str, user_id: &str, event_id: &str) -> Result<(), sqlx::Error> {
        let now: i64 = current_timestamp_millis();
        // P1-7: cache origin_server_ts so get_unread_counts survives purge_history
        let event_ts = self.lookup_event_origin_server_ts(event_id).await?;
        sqlx::query!(
            r"
            INSERT INTO read_markers (room_id, user_id, event_id, marker_type, created_ts, updated_ts, origin_server_ts)
            VALUES ($1, $2, $3, 'm.fully_read', $4, $4, $5)
            ON CONFLICT (room_id, user_id, marker_type) DO UPDATE SET
                event_id = EXCLUDED.event_id,
                updated_ts = EXCLUDED.updated_ts,
                origin_server_ts = EXCLUDED.origin_server_ts
            ",
            room_id,
            user_id,
            event_id,
            now,
            event_ts
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// Update read marker with specific marker type
    /// Supports: m.fully_read, m.read, m.read.private, m.marked_unread
    pub async fn update_read_marker_with_type(
        &self,
        room_id: &str,
        user_id: &str,
        event_id: &str,
        marker_type: &str,
    ) -> Result<(), sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        Self::upsert_read_marker(&mut conn, room_id, user_id, event_id, marker_type).await
    }

    /// Upsert a read marker on a caller-provided connection/transaction.
    ///
    /// Factored out of [`update_read_marker_with_type`] so that
    /// [`update_read_marker_monotonic`] can perform its read-check-write
    /// sequence atomically inside a single transaction + row lock (CONC-01).
    async fn upsert_read_marker(
        conn: &mut sqlx::PgConnection,
        room_id: &str,
        user_id: &str,
        event_id: &str,
        marker_type: &str,
    ) -> Result<(), sqlx::Error> {
        let now: i64 = current_timestamp_millis();
        // P1-7: cache origin_server_ts so get_unread_counts survives purge_history
        let event_ts = sqlx::query_scalar!("SELECT origin_server_ts FROM events WHERE event_id = $1", event_id)
            .fetch_optional(&mut *conn)
            .await?;
        sqlx::query!(
            r"
            INSERT INTO read_markers (room_id, user_id, event_id, marker_type, created_ts, updated_ts, origin_server_ts)
            VALUES ($1, $2, $3, $4, $5, $5, $6)
            ON CONFLICT (room_id, user_id, marker_type) DO UPDATE SET
                event_id = EXCLUDED.event_id,
                updated_ts = EXCLUDED.updated_ts,
                origin_server_ts = EXCLUDED.origin_server_ts
            ",
            room_id,
            user_id,
            event_id,
            marker_type,
            now,
            event_ts
        )
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Get read marker for a specific type
    pub async fn get_read_marker(
        &self,
        room_id: &str,
        user_id: &str,
        marker_type: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        let result = sqlx::query_scalar!(
            r"
            SELECT event_id FROM read_markers
            WHERE room_id = $1 AND user_id = $2 AND marker_type = $3
            ",
            room_id,
            user_id,
            marker_type
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(result)
    }

    /// MSC4446: Update read marker with monotonicity check.
    ///
    /// When `allow_backward` is `false` (the default per MSC4446), the marker
    /// is only updated if the new event is at the same position or more
    /// recent than the current marker's event. Backward moves are silently
    /// dropped (return `false`, no update, HTTP 200).
    ///
    /// When `allow_backward` is `true`, backward moves are accepted **only**
    /// for `m.fully_read` markers. Other marker types (e.g. `m.read`) always
    /// enforce monotonicity regardless of the flag.
    ///
    /// Event ordering uses `stream_ordering` when both events have it;
    /// otherwise falls back to `origin_server_ts`.
    ///
    /// Returns `true` if the marker was updated, `false` if silently dropped.
    ///
    /// CONC-01: the read-check-write sequence runs inside a single transaction
    /// with a `SELECT ... FOR UPDATE` row lock on the marker, so concurrent
    /// calls for the same `(room_id, user_id, marker_type)` cannot
    /// interleave and lose a forward update (or wrongly accept a backward one).
    pub async fn update_read_marker_monotonic(
        &self,
        room_id: &str,
        user_id: &str,
        event_id: &str,
        marker_type: &str,
        allow_backward: bool,
    ) -> Result<bool, sqlx::Error> {
        let mut tx = self.pool.begin().await?;

        // Lock the marker row (if any) for the duration of the transaction.
        // A missing row is not locked; the subsequent upsert's ON CONFLICT
        // resolves the insertion race between concurrent writers.
        let current_event_id = sqlx::query_scalar!(
            r"
            SELECT event_id FROM read_markers
            WHERE room_id = $1 AND user_id = $2 AND marker_type = $3
            FOR UPDATE
            ",
            room_id,
            user_id,
            marker_type
        )
        .fetch_optional(&mut *tx)
        .await?;

        match current_event_id {
            None => {
                // No existing marker → allow update
                Self::upsert_read_marker(&mut tx, room_id, user_id, event_id, marker_type).await?;
                tx.commit().await?;
                Ok(true)
            }
            Some(current_id) => {
                if current_id == event_id {
                    // Same event → idempotent, no update needed
                    return Ok(true);
                }

                // Fetch event positions for comparison
                let new_pos =
                    sqlx::query!(r"SELECT stream_ordering, origin_server_ts FROM events WHERE event_id = $1", event_id)
                        .fetch_optional(&mut *tx)
                        .await?
                        .map(|r| (r.stream_ordering, r.origin_server_ts));

                let current_pos = sqlx::query!(
                    r"SELECT stream_ordering, origin_server_ts FROM events WHERE event_id = $1",
                    current_id.as_str()
                )
                .fetch_optional(&mut *tx)
                .await?
                .map(|r| (r.stream_ordering, r.origin_server_ts));

                // If either event is missing from the store, fail-open (allow update)
                let (new_pos, current_pos) = match (new_pos, current_pos) {
                    (Some(n), Some(c)) => (n, c),
                    _ => {
                        Self::upsert_read_marker(&mut tx, room_id, user_id, event_id, marker_type).await?;
                        tx.commit().await?;
                        return Ok(true);
                    }
                };

                // Determine if this is a backward move
                let is_backward = match (current_pos.0, new_pos.0) {
                    (Some(curr_so), Some(new_so)) => new_so < curr_so,
                    _ => new_pos.1 < current_pos.1, // fallback to origin_server_ts
                };

                if !is_backward || (allow_backward && marker_type == "m.fully_read") {
                    // Forward/equal move, or MSC4446 backward move for m.fully_read
                    Self::upsert_read_marker(&mut tx, room_id, user_id, event_id, marker_type).await?;
                    tx.commit().await?;
                    Ok(true)
                } else {
                    // Backward move not allowed → silently drop (release lock)
                    tx.rollback().await?;
                    Ok(false)
                }
            }
        }
    }

    /// Get all read markers for a user in a room
    pub async fn get_all_read_markers(
        &self,
        room_id: &str,
        user_id: &str,
    ) -> Result<std::collections::HashMap<String, String>, sqlx::Error> {
        let rows = sqlx::query!(
            r"
            SELECT marker_type, event_id FROM read_markers
            WHERE room_id = $1 AND user_id = $2
            ",
            room_id,
            user_id
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(|r| (r.marker_type, r.event_id)).collect())
    }
}
