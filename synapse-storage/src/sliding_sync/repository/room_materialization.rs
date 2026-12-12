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
        // 宏化（2026-12-03，S2）：`sqlx_prepare.sh` 可在真实 PG 上 describe，
        // 旧「运行时查询以免刷缓存」的理由已失效。
        let membership: Option<String> = sqlx::query_scalar!(
            r"
            SELECT membership
            FROM room_memberships
            WHERE room_id = $1 AND user_id = $2
            ",
            room_id,
            user_id
        )
        .fetch_optional(&*self.pool)
        .await?;

        let is_invited = match membership.as_deref() {
            Some("join") => false,
            Some("invite") => true,
            _ => return Ok(None),
        };

        let now = current_timestamp_millis();

        // The event types that may bump this room. Falls back to
        // DEFAULT_BUMP_EVENT_TYPES (which includes m.beacon_info) when the
        // caller does not supply an explicit set.
        let bump_types: Vec<String> = bump_event_types
            .map_or_else(|| DEFAULT_BUMP_EVENT_TYPES.iter().map(|s| s.to_string()).collect(), |types| types.to_vec());
        // Query 2: bump_stamp + name/avatar + the room flags, all in one
        // round-trip. `is_dm` / `is_encrypted` / `is_tombstoned` used to be
        // copied from the previous row (or `false`), so every client read them
        // as `false` forever — and `push_room_filters` filtered on them, so
        // `is_encrypted: true` matched nothing. They are projected here from
        // their real sources instead:
        //   · `m.room.encryption` / `m.room.tombstone`: the latest state event
        //     of that type (`EXISTS` — neither is ever undone);
        //   · `m.direct`: the user's account data lists the room under some
        //     peer's DM list.
        //
        // The two counts stay untouched on purpose: they are a snapshot, and a
        // new message makes them wrong immediately. `/sliding_sync` therefore
        // computes them on read (see `build_rooms_response`), exactly like
        // `/sync` does — one batched query for the whole response, not one per
        // room here.
        let projection = sqlx::query!(
            r#"
            SELECT
                (SELECT MAX(origin_server_ts)
                 FROM events
                 WHERE room_id = $1 AND event_type = ANY($2) AND soft_failed = FALSE) AS "bump_stamp",
                (SELECT name FROM rooms WHERE room_id = $1) AS "name",
                (SELECT avatar_url FROM rooms WHERE room_id = $1) AS "avatar",
                EXISTS (
                    SELECT 1 FROM events
                    WHERE room_id = $1 AND event_type = 'm.room.encryption' AND state_key IS NOT NULL
                ) AS "is_encrypted!",
                EXISTS (
                    SELECT 1 FROM events
                    WHERE room_id = $1 AND event_type = 'm.room.tombstone' AND state_key IS NOT NULL
                ) AS "is_tombstoned!",
                -- `m.direct` 是 `{"@peer:hs": ["!room:hs", …], …}`；值必须是数组，
                -- 否则 `@>` 会退化成"对象里有没有同名键"，而非法（非对象）content
                -- 会让 `jsonb_each` 在运行时直接报错，所以先判类型再展开。
                EXISTS (
                    SELECT 1
                    FROM account_data ad
                    CROSS JOIN LATERAL jsonb_each(
                        CASE WHEN jsonb_typeof(ad.content) = 'object' THEN ad.content ELSE '{}'::jsonb END
                    ) AS dm_list(peer, rooms)
                    WHERE ad.user_id = $3
                      AND ad.data_type = 'm.direct'
                      AND dm_list.rooms @> jsonb_build_array($1::text)
                ) AS "is_dm!"
            "#,
            room_id,
            bump_types.as_slice(),
            user_id
        )
        .fetch_one(&*self.pool)
        .await?;
        let bump_stamp = projection.bump_stamp.unwrap_or(now);

        // Query 3: existing room data (for preserving the unread snapshot)
        let existing_room = self.get_room(user_id, device_id, room_id, conn_id).await?;

        // Query 4: upsert + return (was upsert + separate get_room).
        // `upsert_room` uses `RETURNING *`, so the result already contains
        // the full row — no need for a 5th query to read it back.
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
                // `is_dm` 跟随当前 `m.direct`；加密与墓碑都不会回退，故取并集。
                projection.is_dm,
                projection.is_encrypted || existing_room.as_ref().is_some_and(|room| room.is_encrypted),
                projection.is_tombstoned || existing_room.as_ref().is_some_and(|room| room.is_tombstoned),
                is_invited,
                projection.name.as_deref().or(existing_room.as_ref().and_then(|room| room.name.as_deref())),
                projection.avatar.as_deref().or(existing_room.as_ref().and_then(|room| room.avatar.as_deref())),
                now,
            )
            .await?;

        Ok(Some(room))
    }

    /// See [`get_membership_room_ids`].
    pub async fn get_membership_room_ids(&self, user_id: &str) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar!(
            r"
            SELECT room_id
            FROM room_memberships
            WHERE user_id = $1 AND membership IN ('join', 'invite')
            ",
            user_id
        )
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
        sqlx::query_scalar!(
            r"
            SELECT room_id
            FROM sliding_sync_rooms
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR conn_id IS NULL)
            ",
            user_id,
            device_id,
            conn_id
        )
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
        let result = sqlx::query!(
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
            user_id,
            device_id,
            conn_id
        )
        .execute(&*self.pool)
        .await?;
        Ok(result.rows_affected())
    }
}
