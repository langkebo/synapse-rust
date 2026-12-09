//! Pagination and cursor-based traversal methods for [`EventStorage`].

use std::collections::HashMap;

use super::models::{EventQueryFilter, RoomEvent};
use super::EventStorage;
use super::ROOM_EVENT_COLS;

impl EventStorage {
    /// Shared executor for room-event page queries: assembles the
    /// `SELECT … FROM events WHERE … ORDER BY … LIMIT …` statement from the
    /// per-branch cursor predicate and ordering, then binds `room_id` followed
    /// by `params` positionally.
    ///
    /// `cursor_clause` is the optional key-set predicate (e.g.
    /// `AND origin_server_ts > $2`); `order_by` is the full ordering clause
    /// (starting with `ORDER BY`) and **must** keep the `events.` qualifier
    /// (see [`get_room_events_paginated_cursor`]). `params` holds every numeric
    /// bind after `room_id`, with `limit` last — the generated `LIMIT $n`
    /// placeholder always points at the final parameter.
    async fn fetch_room_events_page(
        &self,
        room_id: &str,
        cursor_clause: Option<&str>,
        order_by: &str,
        params: &[i64],
    ) -> Result<Vec<RoomEvent>, sqlx::Error> {
        let filter = match cursor_clause {
            Some(clause) => format!("room_id = $1 AND soft_failed = FALSE\n  {clause}"),
            None => "room_id = $1 AND soft_failed = FALSE".to_string(),
        };
        let sql =
            format!("SELECT {ROOM_EVENT_COLS}\nFROM events\nWHERE {filter}\n{order_by}\nLIMIT ${}", params.len() + 1);

        let mut query = sqlx::query_as::<_, RoomEvent>(sqlx::AssertSqlSafe(sql)).bind(room_id);
        for param in params {
            query = query.bind(*param);
        }
        query.fetch_all(&*self.pool).await
    }

    /// See [`get_room_events_paginated`].
    pub async fn get_room_events_paginated(
        &self,
        room_id: &str,
        from: Option<i64>,
        limit: i64,
        direction: &str,
    ) -> Result<Vec<RoomEvent>, sqlx::Error> {
        let forward = direction == "f";
        let (cursor_clause, order_by, params) = match (forward, from) {
            (true, Some(from_ts)) => {
                (Some("AND origin_server_ts > $2"), "ORDER BY events.origin_server_ts ASC", vec![from_ts, limit])
            }
            (true, None) => (None, "ORDER BY events.origin_server_ts ASC", vec![limit]),
            (false, Some(from_ts)) => {
                (Some("AND origin_server_ts < $2"), "ORDER BY events.origin_server_ts DESC", vec![from_ts, limit])
            }
            (false, None) => (None, "ORDER BY events.origin_server_ts DESC", vec![limit]),
        };
        self.fetch_room_events_page(room_id, cursor_clause, order_by, &params).await
    }

    /// S14: 增量同步水位线查询 —— 返回 `stream_ordering > after` 的最新
    /// `limit` 条事件，按 stream_ordering 升序排列。
    ///
    /// 语义说明：先按 stream_ordering 降序取最新 limit 条（保证客户端拿到
    /// 的是最新消息而非最旧消息），再翻转为升序输出。
    pub async fn get_room_events_after_stream_ordering(
        &self,
        room_id: &str,
        after: i64,
        limit: i64,
    ) -> Result<Vec<RoomEvent>, sqlx::Error> {
        let mut events = sqlx::query_as!(
            RoomEvent,
            r#"SELECT event_id, room_id, COALESCE(user_id, sender) AS "user_id!", event_type, content,
                state_key, COALESCE(depth, 0) AS "depth!", COALESCE(origin_server_ts, 0) AS "origin_server_ts!",
                COALESCE(origin_server_ts, 0) AS "processed_ts!", COALESCE(not_before, 0) AS "not_before!",
                status, COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self') AS "origin!",
                stream_ordering, redacts, unsigned
            FROM events
            WHERE room_id = $1 AND stream_ordering > $2 AND soft_failed = FALSE
            ORDER BY events.stream_ordering DESC
            LIMIT $3"#,
            room_id,
            after,
            limit
        )
        .fetch_all(&*self.pool)
        .await?;
        events.reverse();
        Ok(events)
    }

    /// PERF-11: 逐房「最新 N 条」查询的批量版本，语义与逐房
    /// [`get_room_events_paginated`]`(room_id, None, limit, "b")` 完全一致：
    /// 过滤 `soft_failed`，按 `origin_server_ts DESC` 每房取 `limit` 条。
    ///
    /// `rooms` 为 `(room_id, limit)`，允许每房上限不同；返回按 room_id 分组，
    /// 组内保持 `origin_server_ts DESC`（同毫秒并列时以 `stream_ordering DESC` 决胜，
    /// 逐房查询在并列时顺序不定，这里额外保证确定性）。一次往返替代 N 次查询，
    /// 用于 sliding sync 列表里逐房取 timeline 的热路径。
    pub async fn get_room_events_latest_batch(
        &self,
        rooms: &[(String, i64)],
    ) -> Result<HashMap<String, Vec<RoomEvent>>, sqlx::Error> {
        let (ids, limits) = split_batch_rooms(rooms);
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query_as!(
            RoomEvent,
            r#"SELECT latest.*
             FROM unnest($1::text[], $2::bigint[]) AS q(room_id, lim)
             CROSS JOIN LATERAL (
                 SELECT event_id, room_id, COALESCE(user_id, sender) AS "user_id!", event_type, content,
                state_key, COALESCE(depth, 0) AS "depth!", COALESCE(origin_server_ts, 0) AS "origin_server_ts!",
                COALESCE(origin_server_ts, 0) AS "processed_ts!", COALESCE(not_before, 0) AS "not_before!",
                status, COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self') AS "origin!",
                stream_ordering, redacts, unsigned
                 FROM events
                 WHERE events.room_id = q.room_id AND events.soft_failed = FALSE
                 ORDER BY events.origin_server_ts DESC, events.stream_ordering DESC
                 LIMIT q.lim
             ) AS latest
             ORDER BY latest.room_id, latest."origin_server_ts!" DESC, latest.stream_ordering DESC"#,
            &ids,
            &limits
        )
        .fetch_all(&*self.pool)
        .await?;
        Ok(group_batch_rows(rows))
    }

    /// PERF-11: 逐房「水位线之后最新 N 条」查询的批量版本，语义与逐房
    /// [`get_room_events_after_stream_ordering`] 完全一致：取
    /// `stream_ordering > after` 的最新 `limit` 条，再翻转为升序输出。
    pub async fn get_room_events_after_stream_ordering_batch(
        &self,
        rooms: &[(String, i64)],
        after: i64,
    ) -> Result<HashMap<String, Vec<RoomEvent>>, sqlx::Error> {
        let (ids, limits) = split_batch_rooms(rooms);
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query_as!(
            RoomEvent,
            r#"SELECT latest.*
             FROM unnest($1::text[], $2::bigint[]) AS q(room_id, lim)
             CROSS JOIN LATERAL (
                 SELECT recent.*
                 FROM (
                     SELECT event_id, room_id, COALESCE(user_id, sender) AS "user_id!", event_type, content,
                state_key, COALESCE(depth, 0) AS "depth!", COALESCE(origin_server_ts, 0) AS "origin_server_ts!",
                COALESCE(origin_server_ts, 0) AS "processed_ts!", COALESCE(not_before, 0) AS "not_before!",
                status, COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self') AS "origin!",
                stream_ordering, redacts, unsigned
                     FROM events
                     WHERE events.room_id = q.room_id
                       AND events.stream_ordering > $3
                       AND events.soft_failed = FALSE
                     ORDER BY events.stream_ordering DESC
                     LIMIT q.lim
                 ) AS recent
             ) AS latest
             ORDER BY latest.room_id, latest.stream_ordering ASC"#,
            &ids,
            &limits,
            after
        )
        .fetch_all(&*self.pool)
        .await?;
        Ok(group_batch_rows(rows))
    }

    /// Find the event closest to a given timestamp
    /// Used by MSC3030 timestamp_to_event endpoint
    pub async fn find_event_by_timestamp(
        &self,
        room_id: &str,
        ts: i64,
    ) -> Result<Option<serde_json::Value>, sqlx::Error> {
        // First try to find an event exactly at or before the timestamp
        let event = sqlx::query!(
            r#"
            SELECT event_id, origin_server_ts AS "origin_server_ts!"
            FROM events
            WHERE room_id = $1
              AND soft_failed = FALSE
              AND origin_server_ts IS NOT NULL
              AND origin_server_ts <= $2
            ORDER BY events.origin_server_ts DESC
            LIMIT 1
            "#,
            room_id,
            ts
        )
        .fetch_optional(&*self.pool)
        .await?
        .map(|row| (row.event_id, row.origin_server_ts));

        if let Some((event_id, origin_server_ts)) = event {
            // Get the full event content
            let full_event = sqlx::query_scalar!(
                r"
                SELECT content
                FROM events
                WHERE event_id = $1
                ",
                &event_id
            )
            .fetch_optional(&*self.pool)
            .await?;

            if let Some(content) = full_event {
                let mut result = serde_json::Map::new();
                result.insert("event_id".to_string(), serde_json::Value::String(event_id));
                result.insert("origin_server_ts".to_string(), serde_json::Value::Number(origin_server_ts.into()));
                // Merge content into result
                if let serde_json::Value::Object(obj) = content {
                    for (k, v) in obj {
                        result.insert(k, v);
                    }
                }
                return Ok(Some(serde_json::Value::Object(result)));
            }
        }

        Ok(None)
    }

    /// See [`find_event_id_by_timestamp`].
    pub async fn find_event_id_by_timestamp(
        &self,
        room_id: &str,
        ts: i64,
        forward: bool,
    ) -> Result<Option<(String, i64)>, sqlx::Error> {
        let row = if forward {
            sqlx::query!(
                r#"
                SELECT event_id, origin_server_ts AS "origin_server_ts!"
                FROM events
                WHERE room_id = $1
                  AND soft_failed = FALSE
                  AND origin_server_ts IS NOT NULL
                  AND origin_server_ts >= $2
                ORDER BY events.origin_server_ts ASC
                LIMIT 1
                "#,
                room_id,
                ts
            )
            .fetch_optional(&*self.pool)
            .await?
            .map(|row| (row.event_id, row.origin_server_ts))
        } else {
            sqlx::query!(
                r#"
                SELECT event_id, origin_server_ts AS "origin_server_ts!"
                FROM events
                WHERE room_id = $1
                  AND soft_failed = FALSE
                  AND origin_server_ts IS NOT NULL
                  AND origin_server_ts <= $2
                ORDER BY events.origin_server_ts DESC
                LIMIT 1
                "#,
                room_id,
                ts
            )
            .fetch_optional(&*self.pool)
            .await?
            .map(|row| (row.event_id, row.origin_server_ts))
        };
        Ok(row)
    }

    /// See [`get_events_before_context`].
    pub async fn get_events_before_context(
        &self,
        room_id: &str,
        before_ts: i64,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT event_id, event_type AS type, COALESCE(user_id, sender) AS "sender!",
                   content, origin_server_ts AS "origin_server_ts!"
            FROM events
            WHERE room_id = $1 AND origin_server_ts < $2 AND soft_failed = FALSE
            ORDER BY events.origin_server_ts DESC
            LIMIT $3
            "#,
            room_id,
            before_ts,
            limit
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| {
                serde_json::json!({
                    "event_id": r.event_id,
                    "type": r.r#type,
                    "sender": r.sender,
                    "content": r.content,
                    "origin_server_ts": r.origin_server_ts
                })
            })
            .collect())
    }

    /// See [`get_events_after_context`].
    pub async fn get_events_after_context(
        &self,
        room_id: &str,
        after_ts: i64,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT event_id, event_type AS type, COALESCE(user_id, sender) AS "sender!",
                   content, origin_server_ts AS "origin_server_ts!"
            FROM events
            WHERE room_id = $1 AND origin_server_ts > $2 AND soft_failed = FALSE
            ORDER BY events.origin_server_ts ASC
            LIMIT $3
            "#,
            room_id,
            after_ts,
            limit
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| {
                serde_json::json!({
                    "event_id": r.event_id,
                    "type": r.r#type,
                    "sender": r.sender,
                    "content": r.content,
                    "origin_server_ts": r.origin_server_ts
                })
            })
            .collect())
    }

    /// ISSUE-06: 复合游标分页 —— 以 `(origin_server_ts, stream_ordering)`
    /// 元组精确定位页边界，同毫秒事件不再被跳过或重复。
    ///
    /// `from` 为 `Some((ts, Some(stream)))` 时使用元组比较；
    /// `Some((ts, None))`（legacy `t{ts}` token）保持旧的严格时间戳语义；
    /// `None` 取最新/最旧一页。
    ///
    /// ORDER BY 的列**必须带 `events.` 限定**：`ROOM_EVENT_COLS` 把
    /// `origin_server_ts` 输出为 `COALESCE(origin_server_ts, 0)`，而 Postgres
    /// 的裸 `ORDER BY` 名字先匹配输出列，于是排序键会变成那个 COALESCE 表达式
    /// （`EXPLAIN` 打印 `Sort Key: (COALESCE(origin_server_ts, '0'::bigint))`），
    /// 复合索引 `idx_events_room_ts_stream` 无法提供顺序，计划退化为
    /// “对游标之上的每一行排序”——越浅的页越慢，无游标首页最慢（实测
    /// 18.2ms vs 深页 1.2ms）。限定后各深度都是纯 `Index Scan`
    /// （0.07–0.09ms）。详见 `benches/performance_pagination_benchmarks.rs`。
    pub async fn get_room_events_paginated_cursor(
        &self,
        room_id: &str,
        from: Option<(i64, Option<i64>)>,
        limit: i64,
        direction: &str,
    ) -> Result<Vec<RoomEvent>, sqlx::Error> {
        if matches!(from, Some((_, None))) {
            // legacy `t{ts}` token：保持旧的严格时间戳语义
            let from_ts = from.map(|(ts, _)| ts);
            return self.get_room_events_paginated(room_id, from_ts, limit, direction).await;
        }

        let forward = direction == "f";
        let cursor = match from {
            Some((ts, Some(stream))) => Some((ts, stream)),
            _ => None,
        };
        let (cursor_clause, order_by, params) = match (forward, cursor) {
            (true, Some((ts, stream))) => (
                Some("AND (origin_server_ts, stream_ordering) > ($2, $3)"),
                "ORDER BY events.origin_server_ts ASC, events.stream_ordering ASC",
                vec![ts, stream, limit],
            ),
            (true, None) => (None, "ORDER BY events.origin_server_ts ASC, events.stream_ordering ASC", vec![limit]),
            (false, Some((ts, stream))) => (
                Some("AND (origin_server_ts, stream_ordering) < ($2, $3)"),
                "ORDER BY events.origin_server_ts DESC, events.stream_ordering DESC",
                vec![ts, stream, limit],
            ),
            (false, None) => (None, "ORDER BY events.origin_server_ts DESC, events.stream_ordering DESC", vec![limit]),
        };
        self.fetch_room_events_page(room_id, cursor_clause, order_by, &params).await
    }

    /// See [`get_room_events_paginated_with_filter`].
    ///
    /// A12: `to` / `filter` are **not** implemented. Instead of logging a
    /// warning and silently ignoring them (which returns an unfiltered page
    /// the caller believes was filtered), this now fails fast with a
    /// [`sqlx::Error::Protocol`].
    pub async fn get_room_events_paginated_with_filter(
        &self,
        room_id: &str,
        from: Option<&str>,
        to: Option<&str>,
        limit: i64,
        filter: Option<&EventQueryFilter>,
    ) -> Result<Vec<RoomEvent>, sqlx::Error> {
        if to.is_some() {
            return Err(sqlx::Error::Protocol(
                "EventStorage::get_room_events_paginated_with_filter: 'to' parameter is not supported".to_string(),
            ));
        }
        if filter.is_some() {
            return Err(sqlx::Error::Protocol(
                "EventStorage::get_room_events_paginated_with_filter: 'filter' parameter is not supported".to_string(),
            ));
        }
        let from_ts = match from {
            Some(raw) => Some(raw.parse::<i64>().map_err(|_| {
                sqlx::Error::Protocol(format!(
                    "EventStorage::get_room_events_paginated_with_filter: invalid 'from' cursor: {raw}"
                ))
            })?),
            None => None,
        };
        self.get_room_events_paginated(room_id, from_ts, limit, "b").await
    }
}

/// 把 `(room_id, limit)` 拆成 `unnest` 需要的两个平行数组。
fn split_batch_rooms(rooms: &[(String, i64)]) -> (Vec<String>, Vec<i64>) {
    rooms.iter().cloned().unzip()
}

/// 把批量查询结果按 room_id 分组；`unnest ... CROSS JOIN LATERAL` 是逐行
/// 嵌套循环执行，同一房间的行相邻且保持 LATERAL 内定义的顺序。
fn group_batch_rows(rows: Vec<RoomEvent>) -> HashMap<String, Vec<RoomEvent>> {
    let mut grouped: HashMap<String, Vec<RoomEvent>> = HashMap::new();
    for event in rows {
        grouped.entry(event.room_id.clone()).or_default().push(event);
    }
    grouped
}
