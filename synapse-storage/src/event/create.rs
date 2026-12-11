//! Event creation methods for [`EventStorage`].

use super::models::{CreateEventParams, PduGraphFields, RoomEvent};
use super::EventStorage;

impl EventStorage {
    /// See [`create_event`].
    pub async fn create_event(
        &self,
        params: CreateEventParams,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        // 事务路径与连接池路径共用**一个**连接来源：宏的绑定实参属于调用点，
        // 所以 SQL 必须写在调用处（此前用 `let query = r"…"` 把静态 SQL 藏进变量，
        // 既抬高棘轮又绕过 literal 门禁 —— §7 D-59 / R1）。
        let mut owned;
        let conn: &mut sqlx::PgConnection = match tx {
            Some(tx) => &mut *tx,
            None => {
                owned = self.pool.acquire().await?;
                &mut owned
            }
        };

        sqlx::query_as!(
            RoomEvent,
            r#"
            INSERT INTO events (event_id, room_id, sender, user_id, event_type, content, state_key, origin_server_ts, is_redacted, redacts)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, false, $9)
            RETURNING event_id, room_id, sender as user_id, event_type, content, state_key,
                      COALESCE(depth, 0) as "depth!", origin_server_ts as "processed_ts",
                      origin_server_ts, 0::BIGINT as "not_before!", 'pending' as "status?",
                      'self' as "origin!", stream_ordering, redacts, unsigned
            "#,
            &params.event_id,
            &params.room_id,
            &params.user_id,
            &params.user_id,
            &params.event_type,
            &params.content,
            params.state_key.as_deref(),
            params.origin_server_ts,
            params.redacts.as_deref(),
        )
        .fetch_one(&mut *conn)
        .await
    }

    /// Single write path for the **13-column graph INSERT**.
    ///
    /// STO-34a 之后 `prev_events` / `auth_events` JSONB 是 DAG 的唯一保真源
    /// （`event_edges` 已删除），因此本 INSERT 就是图写入的全部：事件行落库即
    /// 完成，不再有"事件行 + 边"的半写窗口，也不需要外层事务。
    ///
    /// ⚠️ The SQL literal stays **inside** the `sqlx::query_as!` call below —
    /// never hoisted into a `let sql = r"…"` variable (§7 D-59 / R1): the macro
    /// requires a literal, and the dynamic-literal guard forbids non-macro
    /// `sqlx::query(..)` in production.
    async fn insert_event_row_with_graph(
        conn: &mut sqlx::PgConnection,
        params: &CreateEventParams,
        depth: Option<i64>,
        prev_events_json: &serde_json::Value,
        auth_events_json: &serde_json::Value,
    ) -> Result<RoomEvent, sqlx::Error> {
        let inserted = sqlx::query_as!(
            RoomEvent,
            r#"
            INSERT INTO events (event_id, room_id, sender, user_id, event_type, content, state_key, origin_server_ts, is_redacted, redacts, depth, prev_events, auth_events)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, false, $9, $10, $11, $12)
            ON CONFLICT (event_id) DO NOTHING
            RETURNING event_id, room_id, sender as user_id, event_type, content, state_key,
                      COALESCE(depth, 0) as "depth!", origin_server_ts as "processed_ts",
                      origin_server_ts, 0::BIGINT as "not_before!", 'pending' as "status?",
                      'self' as "origin!", stream_ordering, redacts, unsigned
            "#,
            &params.event_id,
            &params.room_id,
            &params.user_id,
            &params.user_id,
            &params.event_type,
            &params.content,
            params.state_key.as_deref(),
            params.origin_server_ts,
            params.redacts.as_deref(),
            depth,
            prev_events_json,
            auth_events_json,
        )
        .fetch_optional(&mut *conn)
        .await?;

        if let Some(event) = inserted {
            return Ok(event);
        }

        // 重复投递：该 `event_id` 已存在（联邦事务 5xx 后远端重投时会走到这里）。
        // 回读既有行，让调用方拿到真实的 `stream_ordering` 等字段，而不是报唯一
        // 约束冲突 —— 后者会让重投陷入「永久 5xx」的重试循环。
        sqlx::query_as!(
            RoomEvent,
            r#"
            SELECT event_id, room_id, COALESCE(sender, user_id) as "user_id!", event_type, content, state_key,
                   COALESCE(depth, 0) as "depth!", origin_server_ts as "processed_ts",
                   origin_server_ts, 0::BIGINT as "not_before!", 'pending' as "status?",
                   'self' as "origin!", stream_ordering, redacts, unsigned
            FROM events WHERE event_id = $1
            "#,
            &params.event_id,
        )
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(sqlx::Error::RowNotFound)
    }

    /// Create an event with complete PDU graph fields: `depth` / `prev_events` /
    /// `auth_events` in `events`.
    ///
    /// STO-34a 删除了 `event_edges`：`events.prev_events`（JSONB）是 DAG 邻接
    /// 关系的唯一保真源，`get_forward_extremities_in_room` 与
    /// `/get_missing_events` 直接读它。因此本方法只需一条 INSERT；事件行与图
    /// 字段天然原子，不再需要"事件行 + 边"的本地事务外壳。
    ///
    /// Unlike [`create_event`] which writes SQL `NULL` for graph columns, this
    /// method persists whatever the caller supplied.  Callers must ensure the
    /// graph fields are compliant with the target room version (v12 requires
    /// ED25519-only auth rules, etc.).
    ///
    /// ⚠️ 本方法**不**计算 `depth`/`prev_events`/`auth_events` — it is the
    /// caller's responsibility to populate `PduGraphFields` before calling.
    ///
    pub async fn create_event_with_pdu(
        &self,
        params: CreateEventParams,
        pdu_graph: PduGraphFields,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        let prev_events_json = serde_json::to_value(&pdu_graph.prev_events).unwrap_or(serde_json::Value::Null);
        let auth_events_json = serde_json::to_value(&pdu_graph.auth_events).unwrap_or(serde_json::Value::Null);

        // 连接来源收敛成一个：宏的绑定实参属于调用点，SQL 必须写在调用处
        // （此前把静态 SQL 藏进 `let … = r"…"` 变量 —— §7 D-59 / R1）。
        let mut owned;
        let conn: &mut sqlx::PgConnection = match tx {
            Some(tx) => &mut *tx,
            None => {
                owned = self.pool.acquire().await?;
                &mut owned
            }
        };

        // STO-34a：图字段随事件行一次写入，单条 INSERT 自带原子性。
        Self::insert_event_row_with_graph(conn, &params, pdu_graph.depth, &prev_events_json, &auth_events_json).await
    }

    /// Concrete-slice adapter over [`Self::create_event_with_pdu`].
    ///
    /// Callers that already hold the PDU's graph fields (the inbound federation
    /// transaction handler, backfill, room creation) hand over plain slices;
    /// this wraps them losslessly (`Some(..)`, never `None`, so the persisted
    /// `[]` / `0` shape is unchanged) and delegates, keeping one implementation
    /// of the graph write.
    ///
    /// ⚠️ 本方法**不**是 `create_event` 的后端：`create_event` 有自己的 INSERT
    /// （见文件顶部），两者对图列的处理**不同** —— `create_event` 写 SQL `NULL`，
    /// 本方法写 `[]` / `0`。该差异可被下游观测到：`synapse-web/.../federation/pdu.rs`
    /// 的 `event_id_array` 把 `NULL` 判为"图元数据缺失"，而 `[]` 会被判为 Complete
    /// 并据此签名。**不要把 `create_event` 改成委托到 `create_event_with_pdu`
    /// 并传空数组** —— 那等于给本地事件伪造 DAG 根。
    pub async fn create_event_with_graph(
        &self,
        params: CreateEventParams,
        prev_events: &[String],
        auth_events: &[String],
        depth: i64,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        self.create_event_with_pdu(
            params,
            PduGraphFields {
                depth: Some(depth),
                prev_events: Some(prev_events.to_vec()),
                auth_events: Some(auth_events.to_vec()),
            },
            tx,
        )
        .await
    }

    /// Persist an inbound event whose `prev_events` point at parents this
    /// server does not hold — Synapse's "outlier" shape.
    ///
    /// The `events` row keeps the origin's graph columns verbatim
    /// (`depth` / `prev_events` / `auth_events`) so the PDU still projects as
    /// [`PduCompleteness::Complete`] and can be signed. STO-34a 之后图字段随事件行
    /// 一次写入，不再有"父事件外键"这道门槛；本方法保留为**语义**入口，供明确知道
    /// 父事件不在本机（联邦入站邀请、本机不托管该房间）的调用方表达意图，实现与
    /// [`Self::create_event_with_graph`] 完全相同。
    ///
    /// ⚠️ outlier 会被 [`Self::get_forward_extremities_in_room`] 当成 forward
    /// extremity —— 该函数从 `events.prev_events` 推导叶节点（取舍已在其文档注释中记录）。
    pub async fn create_outlier_event(
        &self,
        params: CreateEventParams,
        prev_events: &[String],
        auth_events: &[String],
        depth: i64,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        self.create_event_with_graph(params, prev_events, auth_events, depth, tx).await
    }

    /// See [`upsert_power_levels_event`].
    pub async fn upsert_power_levels_event(
        &self,
        event_id: &str,
        room_id: &str,
        user_id: &str,
        content: serde_json::Value,
        origin_server_ts: i64,
        sender: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"
            INSERT INTO events (event_id, room_id, user_id, event_type, content, state_key, origin_server_ts, sender, unsigned)
            VALUES ($1, $2, $3, 'm.room.power_levels', $4, '', $5, $6, '{}'::jsonb)
            ON CONFLICT (event_id) DO UPDATE SET content = $4
            "#,
            event_id,
            room_id,
            user_id,
            content,
            origin_server_ts,
            sender,
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// See [`get_room_create_event`].
    pub async fn get_room_create_event(&self, room_id: &str) -> Result<Option<RoomEvent>, sqlx::Error> {
        sqlx::query_as!(
            RoomEvent,
            r#"
            SELECT event_id, room_id, COALESCE(user_id, sender) as "user_id!", event_type, content, state_key,
                   COALESCE(depth, 0) as "depth!", COALESCE(origin_server_ts, 0) as "origin_server_ts!",
                   COALESCE(origin_server_ts, 0) as "processed_ts!",
                   COALESCE(not_before, 0) as "not_before!", status, COALESCE(origin, 'self') as "origin!",
                   stream_ordering, redacts, unsigned
            FROM events
            WHERE room_id = $1 AND event_type = 'm.room.create'
            ORDER BY origin_server_ts ASC
            LIMIT 1
            "#,
            room_id,
        )
        .fetch_optional(&*self.pool)
        .await
    }
}
