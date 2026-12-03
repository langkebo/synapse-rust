use super::*;
use synapse_common::current_timestamp_millis;

impl SlidingSyncStorage {
    /// See [`upsert_room`].
    // reason: `upsert_room` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_room(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        conn_id: Option<&str>,
        list_key: Option<&str>,
        bump_stamp: i64,
        highlight_count: i32,
        notification_count: i32,
        is_dm: bool,
        is_encrypted: bool,
        is_tombstoned: bool,
        is_invited: bool,
        name: Option<&str>,
        avatar: Option<&str>,
        timestamp: i64,
    ) -> Result<SlidingSyncRoom, sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query_as!(
            SlidingSyncRoom,
            r#"
            INSERT INTO sliding_sync_rooms
                (user_id, device_id, room_id, conn_id, list_key, bump_stamp, highlight_count, notification_count,
                 is_dm, is_encrypted, is_tombstoned, is_invited, room_type, name, avatar, timestamp, created_ts, updated_ts)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
                -- B7: 从 `m.room.create` 直接投影 room_type。不 JOIN `room_summaries`
                -- ——那是派生表，新鲜度不可控，且联邦房间可能尚未回填。
                (SELECT e.content->>'type' FROM events e
                 WHERE e.room_id = $3 AND e.event_type = 'm.room.create' AND e.state_key = ''
                 ORDER BY e.stream_ordering DESC LIMIT 1),
                $13, $14, $15, $16, $16)
            ON CONFLICT (user_id, device_id, room_id, COALESCE(conn_id, '')) DO UPDATE SET
                list_key = COALESCE(EXCLUDED.list_key, sliding_sync_rooms.list_key),
                bump_stamp = GREATEST(sliding_sync_rooms.bump_stamp, EXCLUDED.bump_stamp),
                highlight_count = EXCLUDED.highlight_count,
                notification_count = EXCLUDED.notification_count,
                is_dm = EXCLUDED.is_dm,
                is_encrypted = EXCLUDED.is_encrypted,
                is_tombstoned = EXCLUDED.is_tombstoned,
                is_invited = EXCLUDED.is_invited,
                -- create 事件不可变，已有值优先；仅当此前投影为空时用新值补齐
                room_type = COALESCE(sliding_sync_rooms.room_type, EXCLUDED.room_type),
                name = COALESCE(EXCLUDED.name, sliding_sync_rooms.name),
                avatar = COALESCE(EXCLUDED.avatar, sliding_sync_rooms.avatar),
                timestamp = EXCLUDED.timestamp,
                updated_ts = EXCLUDED.updated_ts
            RETURNING id, user_id, device_id, room_id, conn_id, list_key, bump_stamp,
                highlight_count AS "highlight_count!", notification_count AS "notification_count!",
                is_dm AS "is_dm!", is_encrypted AS "is_encrypted!", is_tombstoned AS "is_tombstoned!",
                is_invited AS "is_invited!", room_type, name, avatar, timestamp, created_ts, updated_ts
            "#,
            user_id,
            device_id,
            room_id,
            conn_id,
            list_key,
            bump_stamp,
            highlight_count,
            notification_count,
            is_dm,
            is_encrypted,
            is_tombstoned,
            is_invited,
            name,
            avatar,
            timestamp,
            now
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`get_rooms_for_list`].
    pub async fn get_rooms_for_list(
        &self,
        query_params: SlidingSyncListQuery<'_>,
    ) -> Result<Vec<SlidingSyncRoom>, sqlx::Error> {
        let SlidingSyncListQuery { user_id, device_id, conn_id, list_key, start, end, filters } = query_params;
        let mut query = QueryBuilder::<Postgres>::new(
            r"
            SELECT id, user_id, device_id, room_id, conn_id, list_key, bump_stamp, highlight_count, notification_count, is_dm, is_encrypted, is_tombstoned, is_invited, room_type, name, avatar, timestamp, created_ts, updated_ts FROM sliding_sync_rooms
            WHERE user_id = ",
        );
        query.push_bind(user_id);
        query.push(" AND device_id = ");
        query.push_bind(device_id);
        Self::push_list_membership_filter(&mut query, conn_id, list_key);

        Self::push_room_filters(&mut query, filters);

        // PERF-08: `start..=end` is a positional window, so the ordering must be total.
        // `bump_stamp` alone is not unique; equal stamps left the order between two
        // pages undefined, which can repeat or drop a room at a page boundary.
        query.push(" ORDER BY bump_stamp DESC, room_id ASC");
        query.push(" LIMIT ");
        query.push_bind((end.saturating_sub(start) + 1) as i64);
        query.push(" OFFSET ");
        query.push_bind(start as i64);

        query.build_query_as::<SlidingSyncRoom>().fetch_all(&*self.pool).await
    }

    /// See [`count_rooms_for_list`].
    pub async fn count_rooms_for_list(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        list_key: &str,
        filters: Option<&SlidingSyncFilters>,
    ) -> Result<i64, sqlx::Error> {
        let mut query = QueryBuilder::<Postgres>::new(
            r"
            SELECT COUNT(*) FROM sliding_sync_rooms
            WHERE user_id = ",
        );
        query.push_bind(user_id);
        query.push(" AND device_id = ");
        query.push_bind(device_id);
        // P0-2: Reuse the same list-membership predicate as
        // `get_rooms_for_list` so `count` and the rooms returned in `ops`
        // always describe the same set. Previously the two queries used
        // different NULL-handling rules, which made `count` diverge from
        // the actual `ops` room count and broke the SDK's sliding window.
        Self::push_list_membership_filter(&mut query, conn_id, list_key);

        Self::push_room_filters(&mut query, filters);

        query.build_query_scalar().fetch_one(&*self.pool).await
    }

    /// See [`get_room`].
    pub async fn get_room(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        conn_id: Option<&str>,
    ) -> Result<Option<SlidingSyncRoom>, sqlx::Error> {
        sqlx::query_as!(
            SlidingSyncRoom,
            r#"
            SELECT id, user_id, device_id, room_id, conn_id, list_key, bump_stamp,
                highlight_count AS "highlight_count!", notification_count AS "notification_count!",
                is_dm AS "is_dm!", is_encrypted AS "is_encrypted!", is_tombstoned AS "is_tombstoned!",
                is_invited AS "is_invited!", room_type, name, avatar, timestamp, created_ts, updated_ts FROM sliding_sync_rooms
            WHERE user_id = $1 AND device_id = $2 AND room_id = $3 AND (conn_id = $4 OR ($4 IS NULL AND conn_id IS NULL))
            "#,
            user_id,
            device_id,
            room_id,
            conn_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`get_rooms_batch`].
    ///
    /// Batch variant of [`get_room`]: resolves every requested room in one
    /// query. Rooms that were never materialised are absent from the map, so
    /// callers can fall back to [`materialize_room_from_activity`] only for
    /// the misses.
    pub async fn get_rooms_batch(
        &self,
        user_id: &str,
        device_id: &str,
        room_ids: &[String],
        conn_id: Option<&str>,
    ) -> Result<std::collections::HashMap<String, SlidingSyncRoom>, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        let rows = sqlx::query_as!(
            SlidingSyncRoom,
            r#"
            SELECT id, user_id, device_id, room_id, conn_id, list_key, bump_stamp,
                highlight_count AS "highlight_count!", notification_count AS "notification_count!",
                is_dm AS "is_dm!", is_encrypted AS "is_encrypted!", is_tombstoned AS "is_tombstoned!",
                is_invited AS "is_invited!", room_type, name, avatar, timestamp, created_ts, updated_ts
            FROM sliding_sync_rooms
            WHERE user_id = $1 AND device_id = $2 AND room_id = ANY($3)
                AND (conn_id = $4 OR ($4 IS NULL AND conn_id IS NULL))
            "#,
            user_id,
            device_id,
            room_ids,
            conn_id
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(|room| (room.room_id.clone(), room)).collect())
    }
}
