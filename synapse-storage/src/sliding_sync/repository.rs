use super::models::*;
use sqlx::{Pool, Postgres, QueryBuilder};
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

/// Event types that bump a room's `bump_stamp` when the client does not supply
/// an explicit `bump_event_types`. Includes `m.beacon_info` and its two
/// unstable MSC names so live location-sharing updates move the room up in
/// `by_recency` order (task A3).
const DEFAULT_BUMP_EVENT_TYPES: &[&str] = &[
    "m.room.create",
    "m.room.message",
    "m.room.encrypted",
    "m.sticker",
    "m.call.invite",
    "m.poll.start",
    "m.beacon_info",
    "org.matrix.msc3672.beacon_info",
    "org.matrix.msc3489.beacon_info",
];

/// The `SlidingSyncStorage` struct.
#[derive(Clone)]
pub struct SlidingSyncStorage {
    pool: Arc<Pool<Postgres>>,
}

impl SlidingSyncStorage {
    /// B9: 每条连接保留多少个已签发位点供续传。
    ///
    /// 对齐上游 Synapse `SlidingSyncConnection` 的有界 token 列表语义：最近若干个
    /// 位点仍可复用（客户端重放/乱序重试），更早的位点淘汰后回 `M_UNKNOWN_POS`
    /// 让客户端 resetup。窗口越大越宽容，但每连接多留几行宽表成本可忽略。
    const RESUME_TOKEN_WINDOW: i64 = 20;

    /// See [`new`].
    pub fn new(pool: Arc<Pool<Postgres>>) -> Self {
        Self { pool }
    }

    /// See [`create_or_update_token`].
    ///
    /// B9: 每轮同步插入**新行**（唯一键在 `token` 上），并在同事务内把该连接的位点
    /// 裁剪到最近 [`Self::RESUME_TOKEN_WINDOW`] 个——对齐上游 Synapse
    /// `SlidingSyncConnectionStore` 的有界 token 列表：窗口内的旧 pos 仍可续传，
    /// 只有 truly unknown（或已过期）才回 `M_UNKNOWN_POS`。
    pub async fn create_or_update_token(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        event_stream_pos: i64,
    ) -> Result<SlidingSyncToken, sqlx::Error> {
        let now = current_timestamp_millis();
        let expires_at = now + 7 * 24 * 3600 * 1000;

        let token = uuid::Uuid::new_v4().simple().to_string();

        let mut tx = self.pool.begin().await?;

        // S14: event_stream_pos 记录本轮同步开始时的事件流水快照，
        // 下一轮增量同步据此过滤 timeline（只下发更新的）。
        let issued = sqlx::query_as!(
            SlidingSyncToken,
            r"
            INSERT INTO sliding_sync_tokens (user_id, device_id, token, conn_id, pos, created_ts, expires_at, event_stream_pos)
            VALUES ($1, $2, $3, $4, nextval('sliding_sync_pos_seq'), $5, $6, $7)
            RETURNING id, user_id, device_id, conn_id, token, pos, created_ts, expires_at, event_stream_pos
            ",
            user_id,
            device_id,
            &token,
            conn_id,
            now,
            expires_at,
            event_stream_pos
        )
        .fetch_one(&mut *tx)
        .await?;

        // B9: 只保留该连接最近的 N 个位点（`pos` 来自序列，天然唯一）。
        sqlx::query!(
            r"
            DELETE FROM sliding_sync_tokens
            WHERE user_id = $1 AND device_id = $2 AND conn_id IS NOT DISTINCT FROM $3
              AND pos NOT IN (
                  SELECT pos FROM sliding_sync_tokens
                  WHERE user_id = $1 AND device_id = $2 AND conn_id IS NOT DISTINCT FROM $3
                  ORDER BY pos DESC
                  LIMIT $4
              )
            ",
            user_id,
            device_id,
            conn_id,
            Self::RESUME_TOKEN_WINDOW
        )
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(issued)
    }

    /// See [`get_token`].
    pub async fn get_token(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> Result<Option<SlidingSyncToken>, sqlx::Error> {
        sqlx::query_as!(
            SlidingSyncToken,
            r"
            SELECT id, user_id, device_id, conn_id, token, pos, created_ts, expires_at, event_stream_pos FROM sliding_sync_tokens
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL))
            ORDER BY pos DESC
            LIMIT 1
            ",
            user_id,
            device_id,
            conn_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`resolve_pos`].
    ///
    /// B9: 接受**已消费**的位点——只要它落在这条连接最近
    /// [`Self::RESUME_TOKEN_WINDOW`] 个已签发位点内。返回命中的 token 行（含 `pos`
    /// 与 `event_stream_pos`）：调用方必须用**该行**的 `event_stream_pos` 截 timeline，
    /// 而不是最新 token 的水位线，否则两者之间的 timeline 事件会被永久跳过。
    /// `None` 表示未知、已淘汰或已过期，调用方回 `M_UNKNOWN_POS`。
    pub async fn resolve_pos(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        pos: &str,
    ) -> Result<Option<SlidingSyncToken>, sqlx::Error> {
        let Ok(pos) = pos.parse::<i64>() else {
            return Ok(None);
        };
        let now = current_timestamp_millis();

        sqlx::query_as!(
            SlidingSyncToken,
            r"
            SELECT id, user_id, device_id, conn_id, token, pos, created_ts, expires_at, event_stream_pos
            FROM sliding_sync_tokens
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL))
              AND pos = $4
              AND (expires_at IS NULL OR expires_at > $5)
            ORDER BY pos DESC
            LIMIT 1
            ",
            user_id,
            device_id,
            conn_id,
            pos,
            now
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`save_list`].
    // reason: `save_list` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
    pub async fn save_list(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        list_key: &str,
        sort: &[String],
        filters: Option<&SlidingSyncFilters>,
        room_subscription: Option<&serde_json::Value>,
        ranges: &[(u32, u32)],
    ) -> Result<SlidingSyncList, sqlx::Error> {
        let now = current_timestamp_millis();
        let sort_json = serde_json::to_value(sort).unwrap_or(serde_json::json!([]));
        let filters_json =
            filters.map(|f| serde_json::to_value(f).unwrap_or(serde_json::json!({}))).unwrap_or(serde_json::json!({}));
        let ranges_json = serde_json::to_value(ranges).unwrap_or(serde_json::json!([]));

        sqlx::query_as!(
            SlidingSyncList,
            r#"
            INSERT INTO sliding_sync_lists
                (user_id, device_id, conn_id, list_key, sort, filters, room_subscription, ranges, created_ts, updated_ts)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)
            ON CONFLICT (user_id, device_id, COALESCE(conn_id, ''), list_key) DO UPDATE SET
                sort = EXCLUDED.sort,
                filters = EXCLUDED.filters,
                room_subscription = EXCLUDED.room_subscription,
                ranges = EXCLUDED.ranges,
                updated_ts = EXCLUDED.updated_ts
            RETURNING id, user_id, device_id, conn_id, list_key, sort AS "sort!", filters, room_subscription, ranges, created_ts, updated_ts
            "#,
            user_id,
            device_id,
            conn_id,
            list_key,
            &sort_json,
            &filters_json,
            room_subscription,
            &ranges_json,
            now
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`get_lists`].
    pub async fn get_lists(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> Result<Vec<SlidingSyncList>, sqlx::Error> {
        sqlx::query_as!(
            SlidingSyncList,
            r#"
            SELECT id, user_id, device_id, conn_id, list_key, sort AS "sort!", filters, room_subscription, ranges, created_ts, updated_ts FROM sliding_sync_lists
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL))
            ORDER BY created_ts ASC, id ASC
            "#,
            user_id,
            device_id,
            conn_id
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`delete_list`].
    pub async fn delete_list(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        list_key: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            DELETE FROM sliding_sync_lists
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL)) AND list_key = $4
            ",
            user_id,
            device_id,
            conn_id,
            list_key
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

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

    /// Append the list-membership predicate that selects rooms belonging to
    /// the given connection/list, *including* rooms materialised into the
    /// default pool (NULL `conn_id` / NULL `list_key`). Both
    /// `get_rooms_for_list` and `count_rooms_for_list` must use this helper
    /// so their result sets stay aligned — see P0-2.
    fn push_list_membership_filter<'a>(
        query: &mut QueryBuilder<'a, Postgres>,
        conn_id: Option<&'a str>,
        list_key: &'a str,
    ) {
        query.push(" AND (conn_id = ");
        query.push_bind(conn_id);
        query.push(" OR conn_id IS NULL) AND (list_key = ");
        query.push_bind(list_key);
        query.push(" OR list_key IS NULL)");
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

        let rows = sqlx::query_as::<_, SlidingSyncRoom>(
            r#"
            SELECT id, user_id, device_id, room_id, conn_id, list_key, bump_stamp,
                highlight_count, notification_count, is_dm, is_encrypted, is_tombstoned,
                is_invited, room_type, name, avatar, timestamp, created_ts, updated_ts FROM sliding_sync_rooms
            WHERE user_id = $1 AND device_id = $2 AND room_id = ANY($3)
                AND (conn_id = $4 OR ($4 IS NULL AND conn_id IS NULL))
            "#,
        )
        .bind(user_id)
        .bind(device_id)
        .bind(room_ids)
        .bind(conn_id)
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(|room| (room.room_id.clone(), room)).collect())
    }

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

    /// See [`push_room_filters`].
    pub(crate) fn push_room_filters(query: &mut QueryBuilder<Postgres>, filters: Option<&SlidingSyncFilters>) {
        let Some(filters) = filters else {
            return;
        };

        if let Some(is_dm) = filters.is_dm {
            query.push(" AND is_dm = ");
            query.push_bind(is_dm);
        }

        if let Some(is_encrypted) = filters.is_encrypted {
            query.push(" AND is_encrypted = ");
            query.push_bind(is_encrypted);
        }

        if let Some(is_invite) = filters.is_invite {
            query.push(" AND is_invited = ");
            query.push_bind(is_invite);
        }

        if let Some(is_tombstoned) = filters.is_tombstoned {
            query.push(" AND is_tombstoned = ");
            query.push_bind(is_tombstoned);
        }

        if let Some(room_name_like) = filters.room_name_like.as_deref() {
            query.push(" AND COALESCE(name, '') ILIKE ");
            query.push_bind(format!("%{room_name_like}%"));
        }

        // B7 / MSC3575: `room_types` / `not_room_types` match the room's
        // `m.room.create` `type` (`m.space`, custom app types, …), projected
        // into `sliding_sync_rooms.room_type` at materialisation time.
        // Ordinary conversations have no type, i.e. a NULL `room_type`:
        // - `room_types` 只匹配列出的类型，NULL 永不命中（`NULL = ANY` 为 NULL）；
        // - `not_room_types` 必须显式放行 NULL，否则普通房间会被 `NOT NULL` 隐式排除。
        if let Some(room_types) = filters.room_types.as_ref() {
            query.push(" AND room_type = ANY(");
            query.push_bind(room_types.clone());
            query.push(")");
        }

        if let Some(not_room_types) = filters.not_room_types.as_ref() {
            query.push(" AND (room_type IS NULL OR NOT room_type = ANY(");
            query.push_bind(not_room_types.clone());
            query.push("))");
        }
    }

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

    /// See [`cleanup_expired_tokens`].
    pub async fn cleanup_expired_tokens(&self) -> Result<u64, sqlx::Error> {
        let now = current_timestamp_millis();

        let result = sqlx::query!(
            r"
            DELETE FROM sliding_sync_tokens
            WHERE expires_at IS NOT NULL AND expires_at < $1
            ",
            now
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }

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

    /// See [`get_global_account_data`].
    pub async fn get_global_account_data(&self, user_id: &str) -> Result<serde_json::Value, sqlx::Error> {
        let rows = sqlx::query!(
            r"
            SELECT data_type, content
            FROM account_data
            WHERE user_id = $1
            ",
            user_id
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut map = serde_json::Map::new();
        for row in rows {
            map.insert(row.data_type, row.content);
        }
        Ok(serde_json::Value::Object(map))
    }

    /// See [`get_room_account_data`].
    pub async fn get_room_account_data(
        &self,
        user_id: &str,
        room_ids: &[String],
    ) -> Result<serde_json::Value, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(serde_json::json!({}));
        }

        let rows = sqlx::query!(
            r"
            SELECT room_id, data_type, data
            FROM room_account_data
            WHERE user_id = $1 AND room_id = ANY($2::text[])
            ",
            user_id,
            room_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut rooms_map: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
        for row in rows {
            let room_id: String = row.room_id;
            let data_type: String = row.data_type;
            let data: serde_json::Value = row.data;

            let entry = rooms_map.entry(room_id).or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
            if let Some(obj) = entry.as_object_mut() {
                obj.insert(data_type, data);
            }
        }

        Ok(serde_json::Value::Object(rooms_map))
    }

    /// See [`get_receipts_for_rooms`].
    #[allow(
        clippy::expect_used,
        reason = "or_insert_with always inserts a Value::Object, so as_object_mut cannot return None"
    )]
    pub async fn get_receipts_for_rooms(&self, room_ids: &[String]) -> Result<serde_json::Value, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(serde_json::json!({}));
        }

        // `event_receipts.data` is nullable in the catalog while the old `Row::get`
        // decode assumed non-NULL, so the explicit `!` keeps that assumption.
        let rows = sqlx::query!(
            r#"
            SELECT room_id, event_id, user_id, receipt_type, ts, data AS "data!"
            FROM event_receipts
            WHERE room_id = ANY($1::text[])
            "#,
            room_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut rooms_map: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
        for row in rows {
            let room_id: String = row.room_id;
            let event_id: String = row.event_id;
            let user_id: String = row.user_id;
            let receipt_type: String = row.receipt_type;
            let ts: i64 = row.ts;
            let data: serde_json::Value = row.data;

            let room_obj = rooms_map
                .entry(room_id)
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
                .as_object_mut()
                .expect("or_insert_with always inserts Value::Object");

            let receipt_type_obj = room_obj
                .entry(receipt_type)
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
                .as_object_mut()
                .expect("or_insert_with always inserts Value::Object");

            let event_obj = receipt_type_obj
                .entry(event_id)
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
                .as_object_mut()
                .expect("or_insert_with always inserts Value::Object");

            event_obj.insert(
                user_id,
                serde_json::json!({
                    "ts": ts,
                    "data": data
                }),
            );
        }

        Ok(serde_json::Value::Object(rooms_map))
    }

    /// See [`delete_connection_data`].
    pub async fn delete_connection_data(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        // C-1: 三条 DELETE 必须在同一事务中，否则部分失败会留下
        // "token 已删（被判 initial）但 lists 残留（陈旧 range）"的不一致状态
        let mut tx = self.pool.begin().await?;

        sqlx::query!(
            r#"
            DELETE FROM sliding_sync_tokens
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL))
            "#,
            user_id,
            device_id,
            conn_id
        )
        .execute(&mut *tx)
        .await?;

        sqlx::query!(
            r#"
            DELETE FROM sliding_sync_lists
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL))
            "#,
            user_id,
            device_id,
            conn_id
        )
        .execute(&mut *tx)
        .await?;

        sqlx::query!(
            r#"
            DELETE FROM sliding_sync_rooms
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL))
            "#,
            user_id,
            device_id,
            conn_id
        )
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    /// C-2: ensure_schema 空壳已删除（schema 校验归启动期 migration）。
    /// 源码扫描守卫：禁止重新引入逐方法空调用。模式用 concat! 拼接避免自匹配。
    #[test]
    fn c2_no_ensure_schema_noop_call() {
        let source = include_str!("repository.rs");
        let call_pattern = concat!("self.ensure", "_schema()");
        let fn_pattern = concat!("fn ensure", "_schema");
        assert_eq!(source.matches(call_pattern).count(), 0, "ensure_schema 空调用不得重新引入");
        assert_eq!(source.matches(fn_pattern).count(), 0, "ensure_schema 空壳函数不得重新引入");
    }
}
