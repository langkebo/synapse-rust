use super::models::*;
use super::ROOM_EVENT_COLS;
use sqlx::{Postgres, QueryBuilder};

impl EventStorage {
    /// See [`get_room_events_since`].
    pub async fn get_room_events_since(
        &self,
        room_id: &str,
        since: i64,
        limit: i64,
    ) -> Result<Vec<RoomEvent>, sqlx::Error> {
        let events = sqlx::query_as!(
            RoomEvent,
            r#"SELECT event_id, room_id, COALESCE(user_id, sender) AS "user_id!", event_type, content, state_key,
                COALESCE(depth, 0) AS "depth!", COALESCE(origin_server_ts, 0) AS "origin_server_ts!",
                COALESCE(origin_server_ts, 0) AS "processed_ts!", COALESCE(not_before, 0) AS "not_before!",
                status, COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self') AS "origin!",
                stream_ordering, redacts, unsigned
            FROM events WHERE room_id = $1 AND origin_server_ts > $2
            ORDER BY origin_server_ts ASC
            LIMIT $3"#,
            room_id,
            since,
            limit
        )
        .fetch_all(&*self.pool)
        .await?;
        Ok(events)
    }

    /// See [`get_events_since`].
    pub async fn get_events_since(&self, since: i64, limit: i64) -> Result<Vec<RoomEvent>, sqlx::Error> {
        let events = sqlx::query_as!(
            RoomEvent,
            r#"SELECT event_id, room_id, COALESCE(user_id, sender) AS "user_id!", event_type, content, state_key,
                COALESCE(depth, 0) AS "depth!", COALESCE(origin_server_ts, 0) AS "origin_server_ts!",
                COALESCE(origin_server_ts, 0) AS "processed_ts!", COALESCE(not_before, 0) AS "not_before!",
                status, COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self') AS "origin!",
                stream_ordering, redacts, unsigned
            FROM events WHERE origin_server_ts > $1
            ORDER BY origin_server_ts ASC
            LIMIT $2"#,
            since,
            limit
        )
        .fetch_all(&*self.pool)
        .await?;
        Ok(events)
    }

    /// See [`get_room_events_batch`].
    pub async fn get_room_events_batch(
        &self,
        room_ids: &[String],
        limit_per_room: i64,
    ) -> Result<std::collections::HashMap<String, Vec<RoomEvent>>, sqlx::Error> {
        self.get_room_events_batch_inner(room_ids, None, None, limit_per_room, None).await
    }

    /// See [`get_room_events_batch_filtered`].
    pub async fn get_room_events_batch_filtered(
        &self,
        room_ids: &[String],
        limit_per_room: i64,
        filter: &EventQueryFilter,
    ) -> Result<std::collections::HashMap<String, Vec<RoomEvent>>, sqlx::Error> {
        self.get_room_events_batch_inner(room_ids, None, None, limit_per_room, Some(filter)).await
    }

    /// See [`get_room_events_batch_since`].
    pub async fn get_room_events_batch_since(
        &self,
        room_ids: &[String],
        since: SinceFilter,
        limit_per_room: i64,
    ) -> Result<std::collections::HashMap<String, Vec<RoomEvent>>, sqlx::Error> {
        match since {
            SinceFilter::OriginServerTs(ts) => {
                self.get_room_events_batch_inner(room_ids, Some(ts), None, limit_per_room, None).await
            }
            SinceFilter::StreamOrdering(so) => {
                self.get_room_events_batch_inner(room_ids, None, Some(so), limit_per_room, None).await
            }
        }
    }

    /// See [`get_room_events_batch_since_filtered`].
    pub async fn get_room_events_batch_since_filtered(
        &self,
        room_ids: &[String],
        since: SinceFilter,
        limit_per_room: i64,
        filter: &EventQueryFilter,
    ) -> Result<std::collections::HashMap<String, Vec<RoomEvent>>, sqlx::Error> {
        match since {
            SinceFilter::OriginServerTs(ts) => {
                self.get_room_events_batch_inner(room_ids, Some(ts), None, limit_per_room, Some(filter)).await
            }
            SinceFilter::StreamOrdering(so) => {
                self.get_room_events_batch_inner(room_ids, None, Some(so), limit_per_room, Some(filter)).await
            }
        }
    }

    async fn get_room_events_batch_inner(
        &self,
        room_ids: &[String],
        since_ts: Option<i64>,
        since_stream: Option<i64>,
        limit_per_room: i64,
        filter: Option<&EventQueryFilter>,
    ) -> Result<std::collections::HashMap<String, Vec<RoomEvent>>, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        // 排名方向（ARCH-02 的等价断言抓到的缺陷）：
        //
        // * **初始同步**（无 `since` 下界）：`rn <= N` 必须保留**最新** N 条。旧实现一律
        //   `ORDER BY stream_ordering ASC`，于是初次同步拿到的是房间**最旧**的 N 条，而
        //   `limited=true` 只表示"还有更早的" —— 客户端回翻只会更早，**永远看不到最新消息**。
        // * **增量同步**（有 `since` 下界）：保持 ASC，只取水位线之后**最早**的 N 条，让客户端
        //   按批追赶（sync token 推进到本批末尾），这是既有语义，不要顺手改掉。
        let rank_direction = if since_ts.is_none() && since_stream.is_none() { "DESC" } else { "ASC" };

        let mut query = QueryBuilder::<Postgres>::new(
            r"
            SELECT event_id, room_id, user_id, event_type, content, state_key,
                   depth, origin_server_ts, processed_at, not_before, status, origin, stream_ordering, redacts,
                   unsigned
            FROM (
                SELECT
                    event_id,
                    room_id,
                    COALESCE(user_id, sender) as user_id,
                    event_type,
                    content,
                    state_key,
                    COALESCE(depth, 0) as depth,
                    COALESCE(origin_server_ts, 0) as origin_server_ts,
                    COALESCE(origin_server_ts, 0) as processed_at,
                    COALESCE(not_before, 0) as not_before,
                    status,
                    COALESCE(origin, 'self') as origin,
                    stream_ordering,
                    redacts,
                    unsigned,
                    ROW_NUMBER() OVER (
                        PARTITION BY room_id
                        ORDER BY stream_ordering
            ",
        );
        query.push(rank_direction);
        query.push(
            r"
                    ) AS rn
                FROM events
                WHERE room_id = ANY(
",
        );
        query.push_bind(room_ids);
        query.push(")");
        // v1.4 P0-3: the soft-failed loser of a txn-dedup race must never be
        // handed to `/sync`, so the predicate belongs in the base scan (before
        // the ROW_NUMBER window) rather than after ranking.
        query.push(" AND soft_failed = FALSE");

        if let Some(since_stream) = since_stream {
            query.push(" AND stream_ordering > ");
            query.push_bind(since_stream);
        } else if let Some(since_ts) = since_ts {
            query.push(" AND origin_server_ts > ");
            query.push_bind(since_ts);
        }

        if let Some(filter) = filter {
            if let Some(types) = Self::non_empty_filter_values(filter.types.as_deref()) {
                query.push(" AND event_type = ANY(");
                query.push_bind(types);
                query.push(")");
            }

            if let Some(not_types) = Self::non_empty_filter_values(filter.not_types.as_deref()) {
                query.push(" AND NOT (event_type = ANY(");
                query.push_bind(not_types);
                query.push("))");
            }

            if let Some(senders) = Self::non_empty_filter_values(filter.senders.as_deref()) {
                query.push(" AND COALESCE(user_id, sender) = ANY(");
                query.push_bind(senders);
                query.push(")");
            }

            if let Some(not_senders) = Self::non_empty_filter_values(filter.not_senders.as_deref()) {
                query.push(" AND NOT (COALESCE(user_id, sender) = ANY(");
                query.push_bind(not_senders);
                query.push("))");
            }
        }

        query.push(
            r"
            ) ranked
            WHERE rn <=
            ",
        );
        query.push_bind(limit_per_room);
        query.push(
            r"
            ORDER BY room_id, origin_server_ts DESC
            ",
        );

        let events: Vec<RoomEvent> = query.build_query_as().fetch_all(&*self.pool).await?;

        Ok(Self::group_room_events(room_ids, events, limit_per_room))
    }

    /// See [`get_events_batch`].
    pub async fn get_events_batch(&self, event_ids: &[String]) -> Result<Vec<RoomEvent>, sqlx::Error> {
        if event_ids.is_empty() {
            return Ok(Vec::new());
        }

        // R4：`COALESCE(...)` 一律被推成可空而 `RoomEvent` 字段非 `Option` ⇒ 断言非空；
        // `COALESCE(user_id, sender)` 的非空保证来自 `sender` 是 NOT NULL 列。
        sqlx::query_as!(
            RoomEvent,
            r#"
            SELECT event_id, room_id, COALESCE(user_id, sender) AS "user_id!", event_type, content, state_key,
                   COALESCE(depth, 0) AS "depth!", COALESCE(origin_server_ts, 0) AS "origin_server_ts!",
                   COALESCE(origin_server_ts, 0) AS "processed_ts!",
                   COALESCE(not_before, 0) AS "not_before!", status, COALESCE(origin, 'self') AS "origin!",
                   stream_ordering, redacts, unsigned
            FROM events
            WHERE event_id = ANY($1)
            "#,
            event_ids,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`get_events_map`].
    pub async fn get_events_map(
        &self,
        event_ids: &[String],
    ) -> Result<std::collections::HashMap<String, RoomEvent>, sqlx::Error> {
        if event_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        let events = self.get_events_batch(event_ids).await?;

        Ok(events.into_iter().map(|e| (e.event_id.clone(), e)).collect())
    }

    /// See [`has_room_events_since`].
    pub async fn has_room_events_since(&self, room_ids: &[String], since: i64) -> Result<bool, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(false);
        }

        // R4：字面量 `1` 无关系来源 ⇒ 推可空；它按构造恒非 NULL ⇒ 断言。
        let row: Option<i32> = sqlx::query_scalar!(
            r#"
            SELECT 1 AS "exists!"
            FROM events
            WHERE room_id = ANY($1)
              AND stream_ordering > $2
              AND soft_failed = FALSE
            LIMIT 1
            "#,
            room_ids,
            since,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row.is_some())
    }

    /// See [`get_max_stream_ordering`].
    pub async fn get_max_stream_ordering(&self) -> Result<i64, sqlx::Error> {
        let result: Option<i64> =
            sqlx::query_scalar!(r#"SELECT COALESCE(MAX(stream_ordering), 0) AS "max!" FROM events"#)
                .fetch_optional(&*self.pool)
                .await?;
        Ok(result.unwrap_or(0))
    }

    /// See [`get_max_origin_server_ts_for_room`].
    pub async fn get_max_origin_server_ts_for_room(&self, room_id: &str) -> Result<i64, sqlx::Error> {
        let result: Option<i64> = sqlx::query_scalar!(
            r#"SELECT COALESCE(MAX(origin_server_ts), 0) AS "max!" FROM events WHERE room_id = $1"#,
            room_id
        )
        .fetch_optional(&*self.pool)
        .await?;
        Ok(result.unwrap_or(0))
    }

    // -----------------------------------------------------------------------
    // Room encryption check
    // -----------------------------------------------------------------------

    /// Check whether a room has an `m.room.encryption` state event.
    pub async fn check_room_has_encryption(&self, room_id: &str) -> Result<bool, sqlx::Error> {
        let row: Option<i32> = sqlx::query_scalar!(
            r#"SELECT 1 AS "exists!" FROM events WHERE room_id = $1 AND event_type = 'm.room.encryption' AND state_key IS NOT NULL LIMIT 1"#,
            room_id,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row.is_some())
    }

    // -----------------------------------------------------------------------
    // Event queue (pending / processing / failed)
    // -----------------------------------------------------------------------

    /// Get pending events for a room (used by the message queue endpoint).
    pub async fn get_pending_room_events(&self, room_id: &str, limit: i64) -> Result<Vec<RoomEvent>, sqlx::Error> {
        sqlx::query_as!(
            RoomEvent,
            r#"
            SELECT event_id, room_id, sender as user_id, event_type, content, state_key,
                   COALESCE(depth, 0) AS "depth!", origin_server_ts,
                   origin_server_ts AS "processed_ts",
                   COALESCE(not_before, 0) AS "not_before!", status,
                   COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self') AS "origin!",
                   stream_ordering, redacts, unsigned
            FROM events
            WHERE room_id = $1 AND status = 'pending'
            ORDER BY origin_server_ts ASC
            LIMIT $2
            "#,
            room_id,
            limit,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// Count events in a room by status (e.g. "processing", "failed").
    pub async fn count_room_events_by_status(&self, room_id: &str, status: &str) -> Result<i64, sqlx::Error> {
        let result: Option<i64> = sqlx::query_scalar!(
            r#"SELECT COUNT(*) AS "count!" FROM events WHERE room_id = $1 AND status = $2"#,
            room_id,
            status,
        )
        .fetch_optional(&*self.pool)
        .await?;
        Ok(result.unwrap_or(0))
    }

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn non_empty_filter_values(values: Option<&[String]>) -> Option<&[String]> {
        values.filter(|entries| !entries.is_empty())
    }

    fn group_room_events(
        room_ids: &[String],
        events: Vec<RoomEvent>,
        limit_per_room: i64,
    ) -> std::collections::HashMap<String, Vec<RoomEvent>> {
        let mut result: std::collections::HashMap<String, Vec<RoomEvent>> =
            std::collections::HashMap::with_capacity(room_ids.len());
        for id in room_ids {
            result.insert(id.clone(), Vec::new());
        }

        for event in events {
            if let Some(room_events) = result.get_mut(&event.room_id) {
                if room_events.len() < limit_per_room as usize {
                    room_events.push(event);
                }
            }
        }

        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_room_event(event_id: &str, room_id: &str) -> RoomEvent {
        RoomEvent {
            event_id: event_id.into(),
            room_id: room_id.into(),
            user_id: "@alice:ex.com".into(),
            event_type: "m.room.message".into(),
            content: json!({"body": "hello"}),
            state_key: None,
            depth: 1,
            origin_server_ts: 1000,
            processed_ts: 1000,
            not_before: 0,
            status: None,
            origin: "self".into(),
            stream_ordering: Some(1),
            redacts: None,
            unsigned: None,
        }
    }

    /// Test make_room_event with default values
    #[test]
    fn test_make_room_event_defaults() {
        let event = make_room_event("$test:ex.com", "!room:ex.com");
        assert_eq!(event.event_id, "$test:ex.com");
        assert_eq!(event.room_id, "!room:ex.com");
        assert_eq!(event.user_id, "@alice:ex.com");
        assert_eq!(event.event_type, "m.room.message");
    }

    #[test]
    fn filter_none_returns_none() {
        assert!(EventStorage::non_empty_filter_values(None).is_none());
    }

    #[test]
    fn filter_empty_vec_returns_none() {
        assert!(EventStorage::non_empty_filter_values(Some(&[])).is_none());
    }

    #[test]
    fn filter_non_empty_vec_returns_some() {
        let values = vec!["m.room.message".into()];
        let result = EventStorage::non_empty_filter_values(Some(&values));
        assert!(result.is_some());
        assert_eq!(result.unwrap(), &["m.room.message"]);
    }

    // ── group_room_events ─────────────────────────────────────────────

    #[test]
    fn group_room_events_basic() {
        let room_ids = vec!["!a:ex.com".into(), "!b:ex.com".into()];
        let events = vec![make_room_event("$1", "!a:ex.com"), make_room_event("$2", "!b:ex.com")];
        let result = EventStorage::group_room_events(&room_ids, events, 10);
        assert_eq!(result.get("!a:ex.com").unwrap().len(), 1);
        assert_eq!(result.get("!b:ex.com").unwrap().len(), 1);
    }

    #[test]
    fn group_room_events_empty_input() {
        let result = EventStorage::group_room_events(&[], vec![], 10);
        assert!(result.is_empty());
    }

    #[test]
    fn group_room_events_respects_limit() {
        let room_ids = vec!["!a:ex.com".into()];
        let events = vec![
            make_room_event("$1", "!a:ex.com"),
            make_room_event("$2", "!a:ex.com"),
            make_room_event("$3", "!a:ex.com"),
        ];
        let result = EventStorage::group_room_events(&room_ids, events, 2);
        assert_eq!(result.get("!a:ex.com").unwrap().len(), 2);
    }

    #[test]
    fn group_room_events_unknown_room_gets_empty_vec() {
        let room_ids = vec!["!a:ex.com".into()];
        let events = vec![make_room_event("$1", "!other:ex.com")];
        let result = EventStorage::group_room_events(&room_ids, events, 10);
        assert_eq!(result.get("!a:ex.com").unwrap().len(), 0);
    }
}
