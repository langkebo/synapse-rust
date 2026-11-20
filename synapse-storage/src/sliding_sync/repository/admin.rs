use super::*;
use synapse_common::current_timestamp_millis;

impl SlidingSyncStorage {
    /// See [`list_room_token_sync`].
    pub async fn list_room_token_sync(
        &self,
        room_id: &str,
        limit: i64,
        from: Option<&RoomTokenSyncCursor>,
    ) -> Result<Vec<AdminRoomTokenSyncEntry>, sqlx::Error> {
        let now = current_timestamp_millis();
        // Fetch one extra row so callers can detect "more pages available",
        // but truncate back to `limit` before returning so the public contract
        // (length <= limit) holds.
        let fetch_limit = limit.saturating_add(1);

        let mut rows = if let Some(cursor) = from {
            sqlx::query_as!(
                AdminRoomTokenSyncEntry,
                r#"
                SELECT
                    rooms.user_id,
                    rooms.device_id,
                    rooms.conn_id,
                    rooms.list_key,
                    tokens.pos AS "pos?",
                    tokens.created_ts AS "token_created_ts?",
                    tokens.expires_at AS "token_expires_at?",
                    rooms.timestamp AS room_timestamp,
                    rooms.updated_ts AS room_updated_ts,
                    rooms.bump_stamp,
                    rooms.highlight_count AS "highlight_count!",
                    rooms.notification_count AS "notification_count!",
                    rooms.is_dm AS "is_dm!",
                    rooms.is_encrypted AS "is_encrypted!",
                    rooms.is_tombstoned AS "is_tombstoned!",
                    rooms.is_invited AS "is_invited!",
                    rooms.name,
                    rooms.avatar,
                    COALESCE(tokens.expires_at IS NOT NULL AND tokens.expires_at < $2, FALSE) AS "is_expired!"
                FROM sliding_sync_rooms rooms
                LEFT JOIN sliding_sync_tokens tokens
                    ON tokens.user_id = rooms.user_id
                   AND tokens.device_id = rooms.device_id
                   AND COALESCE(tokens.conn_id, '') = COALESCE(rooms.conn_id, '')
                WHERE rooms.room_id = $1
                  AND (
                    rooms.updated_ts < $3
                    OR (rooms.updated_ts = $3 AND rooms.user_id > $4)
                    OR (rooms.updated_ts = $3 AND rooms.user_id = $4 AND rooms.device_id > $5)
                    OR (
                        rooms.updated_ts = $3
                        AND rooms.user_id = $4
                        AND rooms.device_id = $5
                        AND COALESCE(rooms.conn_id, '') > $6
                    )
                  )
                ORDER BY rooms.updated_ts DESC, rooms.user_id ASC, rooms.device_id ASC, COALESCE(rooms.conn_id, '') ASC
                LIMIT $7
                "#,
                room_id,
                now,
                cursor.room_updated_ts,
                cursor.user_id.as_str(),
                cursor.device_id.as_str(),
                cursor.conn_id.as_deref().unwrap_or(""),
                fetch_limit
            )
            .fetch_all(&*self.pool)
            .await?
        } else {
            sqlx::query_as!(
                AdminRoomTokenSyncEntry,
                r#"
                SELECT
                    rooms.user_id,
                    rooms.device_id,
                    rooms.conn_id,
                    rooms.list_key,
                    tokens.pos AS "pos?",
                    tokens.created_ts AS "token_created_ts?",
                    tokens.expires_at AS "token_expires_at?",
                    rooms.timestamp AS room_timestamp,
                    rooms.updated_ts AS room_updated_ts,
                    rooms.bump_stamp,
                    rooms.highlight_count AS "highlight_count!",
                    rooms.notification_count AS "notification_count!",
                    rooms.is_dm AS "is_dm!",
                    rooms.is_encrypted AS "is_encrypted!",
                    rooms.is_tombstoned AS "is_tombstoned!",
                    rooms.is_invited AS "is_invited!",
                    rooms.name,
                    rooms.avatar,
                    COALESCE(tokens.expires_at IS NOT NULL AND tokens.expires_at < $2, FALSE) AS "is_expired!"
                FROM sliding_sync_rooms rooms
                LEFT JOIN sliding_sync_tokens tokens
                    ON tokens.user_id = rooms.user_id
                   AND tokens.device_id = rooms.device_id
                   AND COALESCE(tokens.conn_id, '') = COALESCE(rooms.conn_id, '')
                WHERE rooms.room_id = $1
                ORDER BY rooms.updated_ts DESC, rooms.user_id ASC, rooms.device_id ASC, COALESCE(rooms.conn_id, '') ASC
                LIMIT $3
                "#,
                room_id,
                now,
                fetch_limit
            )
            .fetch_all(&*self.pool)
            .await?
        };

        // Truncate to the requested limit; the extra row (if any) was only
        // fetched to signal "more pages available".
        if (rows.len() as i64) > limit {
            rows.truncate(limit as usize);
        }

        Ok(rows)
    }

    /// See [`count_room_token_sync`].
    pub async fn count_room_token_sync(&self, room_id: &str) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!" FROM sliding_sync_rooms WHERE room_id = $1"#, room_id)
            .fetch_one(&*self.pool)
            .await
    }
}
