use super::*;

impl RelationsStorage {
    /// See [`get_relation`].
    pub async fn get_relation(&self, room_id: &str, event_id: &str) -> Result<Option<EventRelation>, sqlx::Error> {
        sqlx::query_as!(
            EventRelation,
            r#"
            SELECT id, room_id, event_id, relates_to_event_id, relation_type,
                   sender, origin_server_ts, content, is_redacted, created_ts
            FROM event_relations
            WHERE room_id = $1 AND event_id = $2 AND is_redacted = FALSE
            "#,
            room_id,
            event_id,
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`count_relations`].
    pub async fn count_relations(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        relation_type: Option<&str>,
        event_type: Option<&str>,
    ) -> Result<i64, sqlx::Error> {
        // `event_type` 过滤的是**被关联事件**的类型，只有 `events` 知道，故 LEFT JOIN。
        // 关系行没有指向 `events` 的外键，孤儿行（只有测试夹具会造）的 `e.event_type`
        // 为 NULL：带 `event_type` 过滤时这类行被排除，与 `get_relations` 的
        // `COALESCE(e.event_type, '')` 口径一致。join 后 `room_id` 等列在两表同名，
        // 必须显式限定 `er.`。
        let count = sqlx::query_scalar!(
            r#"
            SELECT COUNT(*) AS "count!"
            FROM event_relations er
            LEFT JOIN events e ON e.event_id = er.event_id
            WHERE er.room_id = $1 AND er.relates_to_event_id = $2
              AND ($3::text IS NULL OR er.relation_type = $3)
              AND ($4::text IS NULL OR e.event_type = $4)
              AND er.is_redacted = FALSE
            "#,
            room_id,
            relates_to_event_id,
            relation_type,
            event_type,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(count)
    }

    /// See [`get_relations`].
    ///
    /// 键集（keyset）分页：游标为 `<ordering key>:<event_id>`，用行值比较
    /// `(stream_ordering, event_id) {<|>} (key, eid)`，与 ORDER BY 完全一致。
    /// 排序键是 `events.stream_ordering`（拓扑序，与同 `dir` 的 `/messages`
    /// 一致，MSC3981 要求二者始终一致），因此 `events` 在 CTE 内 join。
    /// `params.recurse = true` 时递归项生效：沿关系边继续下行，深度上限
    /// [`MSC3981_RECURSION_DEPTH`]；`false` 时递归项被 `$5` 短路，退化为原来的
    /// 单层查询（结果集与递归打开时相同：过滤施加在**返回集**上，与上游
    /// Synapse 的实现一致，而非 MSC 正文那句"过滤同时剪枝中间节点"）。
    pub async fn get_relations(&self, params: RelationQueryParams) -> Result<Vec<OrderedEventRelation>, sqlx::Error> {
        // S5: 下界同样必须夹住——`LIMIT -1` 在 PostgreSQL 里是硬错误
        // （"LIMIT must not be negative"），只 `.min(100)` 会让 `?limit=-1`
        // 变成 500。夹到 1 与 web 层的 `clamp(1, 100)` 保持一致。
        let limit = i64::from(params.limit.unwrap_or(50).clamp(1, 100));
        let backward = params.direction.as_deref() == Some("b");
        // 游标拆成两个**非空**实参：`stream_ordering`/`origin_server_ts` 恒 > 0，
        // 故 0 表示"无游标"；`relation_type` 恒非空串，故空串表示"不过滤"。
        // （`query_as!` 在本查询形状下不接受 `Option<_>` 形参。）
        let (from_key, from_event_id) = match params.from.as_deref().and_then(parse_keyset_cursor) {
            Some((key, event_id)) => (key, event_id),
            None => (0, String::new()),
        };
        let relation_type = params.relation_type.clone().unwrap_or_default();
        let event_type = params.event_type.clone().unwrap_or_default();

        sqlx::query_as!(
            OrderedEventRelation,
            r#"
            WITH RECURSIVE relation_tree AS (
                -- 直接关系：被请求事件的一层关系行。
                SELECT er.id, er.room_id, er.event_id, er.relates_to_event_id,
                       er.relation_type, er.sender, er.origin_server_ts, er.content,
                       er.is_redacted, er.created_ts,
                       -- `events.stream_ordering` 有 DEFAULT nextval(...)，本仓所有
                       -- 写入路径都不显式提供该列，因此恒非空；列本身只是没声明
                       -- NOT NULL，故此处断言。`events` 用 LEFT JOIN：关系行没有
                       -- 外键指向 `events`，孤儿行（只有测试夹具会造）按其自身
                       -- `origin_server_ts` 排序，而不是从结果里消失。
                       COALESCE(e.stream_ordering, er.origin_server_ts) AS stream_ordering,
                       0 AS depth,
                       -- 被关联事件的类型，供 `/relations/.../{eventType}` 在**返回集**
                       -- 上过滤。孤儿行没有 `events` 行，折成空串（下方 `$10 = ''` 时
                       -- 视为"不过滤"，但带过滤时这类行被排除）。
                       COALESCE(e.event_type, '') AS event_type
                FROM event_relations er
                LEFT JOIN events e ON e.event_id = er.event_id
                WHERE er.room_id = $1
                  AND er.relates_to_event_id = $2
                  AND er.is_redacted = FALSE
                UNION
                -- MSC3981：关系的关系。`$6 = TRUE` 不成立（缺省路径）时这一项不产出
                -- 任何行，整个 CTE 退化为上面的一层查询。深度上限同时兜住环：环上的
                -- 行因 depth 不同而不被 UNION 去重，只能靠上限终止。
                SELECT er.id, er.room_id, er.event_id, er.relates_to_event_id,
                       er.relation_type, er.sender, er.origin_server_ts, er.content,
                       er.is_redacted, er.created_ts,
                       COALESCE(e.stream_ordering, er.origin_server_ts) AS stream_ordering,
                       rt.depth + 1,
                       COALESCE(e.event_type, '') AS event_type
                FROM event_relations er
                INNER JOIN relation_tree rt ON rt.event_id = er.relates_to_event_id
                LEFT JOIN events e ON e.event_id = er.event_id
                WHERE er.room_id = $1
                  AND er.is_redacted = FALSE
                  AND $6 = TRUE
                  AND rt.depth <= $7
            )
            -- 每一列都要断言非空：PG 的 Describe 不给递归 CTE 的输出列透传
            -- NOT NULL（R4 的 UNION/CTE 型），而 `event_relations` 的这些列在
            -- schema 里全是 NOT NULL，`stream_ordering` 见上面的 COALESCE。
            SELECT id AS "id!", room_id AS "room_id!", event_id AS "event_id!",
                   relates_to_event_id AS "relates_to_event_id!",
                   relation_type AS "relation_type!", sender AS "sender!",
                   origin_server_ts AS "origin_server_ts!", content AS "content!",
                   is_redacted AS "is_redacted!", created_ts AS "created_ts!",
                   event_type AS "event_type!", stream_ordering AS "stream_ordering!"
            FROM relation_tree
            WHERE ($8 = '' OR relation_type = $8)
              AND ($10 = '' OR event_type = $10)
              AND ($3::bigint = 0
                   OR ($5 = TRUE
                       AND (stream_ordering < $3 OR (stream_ordering = $3 AND event_id < $4)))
                   OR ($5 = FALSE
                       AND (stream_ordering > $3 OR (stream_ordering = $3 AND event_id > $4))))
            ORDER BY
                CASE WHEN $5 = TRUE THEN stream_ordering END DESC,
                CASE WHEN $5 = TRUE THEN event_id END DESC,
                CASE WHEN $5 = FALSE THEN stream_ordering END ASC,
                CASE WHEN $5 = FALSE THEN event_id END ASC
            LIMIT $9
            "#,
            params.room_id,
            params.relates_to_event_id,
            from_key,
            from_event_id,
            backward,
            params.recurse,
            MSC3981_RECURSION_DEPTH,
            relation_type,
            limit,
            event_type,
        )
        .fetch_all(&*self.pool)
        .await
    }
    /// See [`get_annotations`].
    pub async fn get_annotations(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        limit: Option<i32>,
    ) -> Result<Vec<EventRelation>, sqlx::Error> {
        // S5: 同 `get_relations`，负值必须夹到 1，否则 `LIMIT -1` 让查询报错（500）。
        let limit = limit.unwrap_or(50).clamp(1, 100);

        sqlx::query_as!(
            EventRelation,
            r#"
            SELECT id, room_id, event_id, relates_to_event_id, relation_type,
                   sender, origin_server_ts, content, is_redacted, created_ts
            FROM event_relations
            WHERE room_id = $1 AND relates_to_event_id = $2
              AND relation_type = 'm.annotation'
              AND is_redacted = FALSE
            ORDER BY origin_server_ts DESC
            LIMIT $3
            "#,
            room_id,
            relates_to_event_id,
            i64::from(limit),
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`get_references`].
    pub async fn get_references(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        limit: Option<i32>,
    ) -> Result<Vec<EventRelation>, sqlx::Error> {
        // S5: 负值必须夹到 1，否则 `LIMIT -1` 让查询报错（500）。
        let limit = limit.unwrap_or(50).clamp(1, 100);

        sqlx::query_as!(
            EventRelation,
            r#"
            SELECT id, room_id, event_id, relates_to_event_id, relation_type,
                   sender, origin_server_ts, content, is_redacted, created_ts
            FROM event_relations
            WHERE room_id = $1 AND relates_to_event_id = $2
              AND relation_type = 'm.reference'
              AND is_redacted = FALSE
            ORDER BY origin_server_ts DESC
            LIMIT $3
            "#,
            room_id,
            relates_to_event_id,
            i64::from(limit),
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`get_replacement`].
    pub async fn get_replacement(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        sender: &str,
    ) -> Result<Option<EventRelation>, sqlx::Error> {
        sqlx::query_as!(
            EventRelation,
            r#"
            SELECT id, room_id, event_id, relates_to_event_id, relation_type,
                   sender, origin_server_ts, content, is_redacted, created_ts
            FROM event_relations
            WHERE room_id = $1 AND relates_to_event_id = $2
              AND relation_type = 'm.replace'
              AND sender = $3
              AND is_redacted = FALSE
            ORDER BY origin_server_ts DESC
            LIMIT 1
            "#,
            room_id,
            relates_to_event_id,
            sender,
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`aggregate_annotations`].
    ///
    /// `visible_from_ts` drops annotations older than the caller's history cut
    /// (`0` = unrestricted); `limit` bounds the number of distinct annotation
    /// keys returned. Both are pushed into SQL so a room with a pathological
    /// number of reactions cannot make the server materialise the whole set.
    pub async fn aggregate_annotations(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        visible_from_ts: i64,
        limit: i64,
    ) -> Result<Vec<AggregationResult>, sqlx::Error> {
        sqlx::query_as!(
            AggregationResult,
            r#"
            SELECT
                relation_type,
                content->>'body' as key,
                COUNT(*) AS "count!",
                NULL::text as sender
            FROM event_relations
            WHERE room_id = $1 AND relates_to_event_id = $2
              AND relation_type = 'm.annotation'
              AND is_redacted = FALSE
              AND ($3::BIGINT = 0 OR origin_server_ts >= $3::BIGINT)
            GROUP BY relation_type, content->>'body'
            ORDER BY COUNT(*) DESC
            LIMIT $4
            "#,
            room_id,
            relates_to_event_id,
            visible_from_ts,
            limit,
        )
        .fetch_all(&*self.pool)
        .await
    }
    /// See [`relation_exists`].
    pub async fn relation_exists(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        relation_type: &str,
        sender: &str,
    ) -> Result<bool, sqlx::Error> {
        let result = sqlx::query_scalar!(
            r#"
            SELECT 1 AS hit FROM event_relations
            WHERE room_id = $1 AND relates_to_event_id = $2
              AND relation_type = $3 AND sender = $4
              AND is_redacted = FALSE
            LIMIT 1
            "#,
            room_id,
            relates_to_event_id,
            relation_type,
            sender,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(result.is_some())
    }

    /// See [`annotation_exists`].
    ///
    /// BUS-24: key-aware existence probe. Uses a runtime query (not the `sqlx`
    /// macro) so the offline `.sqlx` cache needs no refresh; `content @> {...}`
    /// is the containment shape the existing jsonb GIN index can serve.
    pub async fn annotation_exists(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        sender: &str,
        key: &str,
    ) -> Result<bool, sqlx::Error> {
        let result = sqlx::query_scalar::<_, bool>(
            r#"
            SELECT EXISTS (
                SELECT 1 FROM event_relations
                WHERE room_id = $1 AND relates_to_event_id = $2
                  AND relation_type = 'm.annotation' AND sender = $3
                  AND is_redacted = FALSE
                  AND content @> jsonb_build_object(
                        'm.relates_to', jsonb_build_object('key', $4::text))
            )
            "#,
        )
        .bind(room_id)
        .bind(relates_to_event_id)
        .bind(sender)
        .bind(key)
        .fetch_one(&*self.pool)
        .await?;

        Ok(result)
    }
}
