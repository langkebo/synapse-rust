use super::*;
use synapse_common::current_timestamp_millis;

impl SlidingSyncStorage {
    /// See [`materialize_room_from_activity`].
    pub async fn materialize_room_from_activity(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        conn_id: Option<&str>,
        bump_event_types: Option<&[String]>,
    ) -> Result<Option<SlidingSyncRoom>, sqlx::Error> {
        // Query 1: membership check (short-circuits if the user is neither
        // joined nor invited). B6: invites must be materialised too — a pending
        // invite is a room the client has to show, and it never had a row
        // because the old predicate only accepted `join`.
        //
        // Runtime query (not the `query_scalar!` macro) so this needs no
        // `.sqlx` offline metadata refresh.
        let membership: Option<String> = sqlx::query_scalar::<_, String>(
            r"
            SELECT membership
            FROM room_memberships
            WHERE room_id = $1 AND user_id = $2
            ",
        )
        .bind(room_id)
        .bind(user_id)
        .fetch_optional(&*self.pool)
        .await?;

        let is_invited = match membership.as_deref() {
            Some("join") => false,
            Some("invite") => true,
            _ => return Ok(None),
        };

        let now = current_timestamp_millis();

        // Query 2: bump_stamp (latest event timestamp among bump_event_types).
        // Falls back to DEFAULT_BUMP_EVENT_TYPES (which includes m.beacon_info)
        // when the caller does not supply an explicit set.
        let bump_types: Vec<String> = bump_event_types
            .map(|types| types.to_vec())
            .unwrap_or_else(|| DEFAULT_BUMP_EVENT_TYPES.iter().map(|s| s.to_string()).collect());
        let bump_stamp = sqlx::query_scalar!(
            r"
            SELECT MAX(origin_server_ts)
            FROM events
            WHERE room_id = $1 AND event_type = ANY($2) AND soft_failed = FALSE
            ",
            room_id,
            bump_types.as_slice()
        )
        .fetch_one(&*self.pool)
        .await?
        .unwrap_or(now);

        // Query 3: existing room data (for preserving counts/flags)
        let existing_room = self.get_room(user_id, device_id, room_id, conn_id).await?;

        // S12: Query 4 — combined name + avatar (was 2 separate queries).
        // Both columns come from the same `rooms` table, so one round-trip suffices.
        let room_meta = sqlx::query!(
            r"
            SELECT name, avatar_url FROM rooms WHERE room_id = $1
            ",
            room_id
        )
        .fetch_optional(&*self.pool)
        .await?;
        let (room_info, avatar_info) = match room_meta {
            Some(row) => (row.name, row.avatar_url),
            None => (None, None),
        };

        // Query 5: upsert + return (was upsert + separate get_room).
        // `upsert_room` uses `RETURNING *`, so the result already contains
        // the full row — no need for a 6th query to read it back.
        let room = self
            .upsert_room(
                user_id,
                device_id,
                room_id,
                conn_id,
                None,
                bump_stamp,
                existing_room.as_ref().map_or(0, |room| room.highlight_count),
                existing_room.as_ref().map_or(0, |room| room.notification_count),
                existing_room.as_ref().is_some_and(|room| room.is_dm),
                existing_room.as_ref().is_some_and(|room| room.is_encrypted),
                existing_room.as_ref().is_some_and(|room| room.is_tombstoned),
                is_invited,
                room_info.as_deref().or(existing_room.as_ref().and_then(|room| room.name.as_deref())),
                avatar_info.as_deref().or(existing_room.as_ref().and_then(|room| room.avatar.as_deref())),
                now,
            )
            .await?;

        Ok(Some(room))
    }

    /// See [`get_membership_room_ids`].
    pub async fn get_membership_room_ids(&self, user_id: &str) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar::<_, String>(
            r"
            SELECT room_id
            FROM room_memberships
            WHERE user_id = $1 AND membership IN ('join', 'invite')
            ",
        )
        .bind(user_id)
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`get_materialized_room_ids`].
    pub async fn get_materialized_room_ids(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> Result<Vec<String>, sqlx::Error> {
        // Must mirror `push_list_membership_filter`: rows written without a
        // `conn_id` are visible to every connection, so counting them as
        // already materialised avoids inserting a duplicate per connection.
        sqlx::query_scalar::<_, String>(
            r"
            SELECT room_id
            FROM sliding_sync_rooms
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR conn_id IS NULL)
            ",
        )
        .bind(user_id)
        .bind(device_id)
        .bind(conn_id)
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`delete_departed_rooms`].
    ///
    /// Only rows backed by an explicit non-member membership row (`leave`,
    /// `ban`, `knock`, …) are removed. A materialised row without any
    /// membership row is left alone: that is the state produced by tests that
    /// seed `sliding_sync_rooms` directly, and deleting it would be a guess.
    pub async fn delete_departed_rooms(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> Result<u64, sqlx::Error> {
        let result = sqlx::query(
            r"
            DELETE FROM sliding_sync_rooms r
            WHERE r.user_id = $1
              AND r.device_id = $2
              AND (
                  ($3::text IS NULL AND r.conn_id IS NULL)
                  OR ($3::text IS NOT NULL AND (r.conn_id = $3 OR r.conn_id IS NULL))
              )
              AND EXISTS (
                  SELECT 1
                  FROM room_memberships m
                  WHERE m.room_id = r.room_id
                    AND m.user_id = r.user_id
                    AND m.membership NOT IN ('join', 'invite')
              )
            ",
        )
        .bind(user_id)
        .bind(device_id)
        .bind(conn_id)
        .execute(&*self.pool)
        .await?;
        Ok(result.rows_affected())
    }
}
