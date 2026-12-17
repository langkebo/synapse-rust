//! Space child index writes, transactions and event projection.
//!
//! `space_children` is a projection of `m.space.child` state events. The
//! `*_tx` variants let the service layer put the index update and the state
//! event in one transaction; `project_space_child_event*` is the single
//! projection entry point shared with the generic state-event write path.

use sqlx::{PgConnection, Postgres, Transaction};
use synapse_common::current_timestamp_millis;

use super::super::models::*;
use super::SpaceStorage;

impl SpaceStorage {
    /// Start a transaction for multi-step child mutations.
    pub async fn begin(&self) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
        self.pool.begin().await
    }

    /// See [`add_child`].
    pub async fn add_child(&self, request: AddChildRequest) -> Result<SpaceChild, sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        Self::add_child_on(&mut conn, request, current_timestamp_millis()).await
    }

    /// Transaction-scoped [`Self::add_child`].
    pub async fn add_child_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        request: AddChildRequest,
    ) -> Result<SpaceChild, sqlx::Error> {
        Self::add_child_on(&mut *tx, request, current_timestamp_millis()).await
    }

    async fn add_child_on(
        conn: &mut PgConnection,
        request: AddChildRequest,
        added_ts: i64,
    ) -> Result<SpaceChild, sqlx::Error> {
        let via_servers =
            serde_json::Value::Array(request.via_servers.iter().cloned().map(serde_json::Value::String).collect());

        sqlx::query_as!(
            SpaceChild,
            r#"
            INSERT INTO space_children (
                space_id, room_id, sender, is_suggested, via_servers, added_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (space_id, room_id) DO UPDATE SET
                via_servers = EXCLUDED.via_servers,
                is_suggested = EXCLUDED.is_suggested,
                sender = EXCLUDED.sender,
                added_ts = EXCLUDED.added_ts
            RETURNING
                id,
                space_id,
                room_id,
                sender,
                is_suggested AS "is_suggested!",
                ARRAY(SELECT jsonb_array_elements_text(via_servers)) as "via_servers!",
                added_ts,
                NULL::TEXT as "order",
                NULL::BOOLEAN as suggested,
                NULL::TEXT as added_by,
                NULL::BIGINT as removed_ts
            "#,
            &request.space_id,
            &request.room_id,
            &request.sender,
            request.is_suggested,
            &via_servers,
            added_ts,
        )
        .fetch_one(&mut *conn)
        .await
    }

    /// See [`remove_child`].
    pub async fn remove_child(&self, space_id: &str, room_id: &str) -> Result<(), sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        Self::remove_child_on(&mut conn, space_id, room_id).await
    }

    /// Transaction-scoped [`Self::remove_child`].
    pub async fn remove_child_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        space_id: &str,
        room_id: &str,
    ) -> Result<(), sqlx::Error> {
        Self::remove_child_on(&mut *tx, space_id, room_id).await
    }

    async fn remove_child_on(conn: &mut PgConnection, space_id: &str, room_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(r"DELETE FROM space_children WHERE space_id = $1 AND room_id = $2", space_id, room_id)
            .execute(&mut *conn)
            .await?;

        Ok(())
    }

    /// See [`update_space_summary`].
    pub async fn update_space_summary(&self, space_id: &str) -> Result<(), sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        Self::update_space_summary_on(&mut conn, space_id).await
    }

    /// Transaction-scoped [`Self::update_space_summary`].
    pub async fn update_space_summary_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        space_id: &str,
    ) -> Result<(), sqlx::Error> {
        Self::update_space_summary_on(&mut *tx, space_id).await
    }

    async fn update_space_summary_on(conn: &mut PgConnection, space_id: &str) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        let children_count: i64 =
            sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!" FROM space_children WHERE space_id = $1"#, space_id,)
                .fetch_one(&mut *conn)
                .await?;

        let member_count: i64 = sqlx::query_scalar!(
            r#"SELECT COUNT(*) AS "count!" FROM space_members WHERE space_id = $1 AND membership = 'join'"#,
            space_id,
        )
        .fetch_one(&mut *conn)
        .await?;

        let summary = serde_json::json!({
            "children_count": children_count,
            "member_count": member_count,
        });

        sqlx::query!(
            r"
            INSERT INTO space_summaries (space_id, summary, children_count, member_count, updated_ts)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (space_id) DO UPDATE SET
                summary = EXCLUDED.summary,
                children_count = EXCLUDED.children_count,
                member_count = EXCLUDED.member_count,
                updated_ts = EXCLUDED.updated_ts
            ",
            space_id,
            &summary,
            children_count,
            member_count,
            now,
        )
        .execute(&mut *conn)
        .await?;

        Ok(())
    }

    /// See [`add_space_event`].
    pub async fn add_space_event(
        &self,
        event_id: &str,
        space_id: &str,
        event_type: &str,
        sender: &str,
        content: serde_json::Value,
        state_key: Option<&str>,
    ) -> Result<SpaceEvent, sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        Self::add_space_event_on(&mut conn, event_id, space_id, event_type, sender, content, state_key).await
    }

    /// Transaction-scoped [`Self::add_space_event`].
    #[allow(clippy::too_many_arguments)] // 与 add_space_event 保持同签名，透传给 _on 实现
    pub async fn add_space_event_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        event_id: &str,
        space_id: &str,
        event_type: &str,
        sender: &str,
        content: serde_json::Value,
        state_key: Option<&str>,
    ) -> Result<SpaceEvent, sqlx::Error> {
        Self::add_space_event_on(&mut *tx, event_id, space_id, event_type, sender, content, state_key).await
    }

    #[allow(clippy::too_many_arguments)] // 一条 INSERT 的绑定参数平铺，拆结构体反而要再映射一遍
    async fn add_space_event_on(
        conn: &mut PgConnection,
        event_id: &str,
        space_id: &str,
        event_type: &str,
        sender: &str,
        content: serde_json::Value,
        state_key: Option<&str>,
    ) -> Result<SpaceEvent, sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query_as!(
            SpaceEvent,
            r"
            INSERT INTO space_events (event_id, space_id, event_type, sender, content, state_key, origin_server_ts)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            RETURNING event_id, space_id, event_type, sender, content, state_key, origin_server_ts, processed_ts
            ",
            event_id,
            space_id,
            event_type,
            sender,
            &content,
            state_key,
            now,
        )
        .fetch_one(&mut *conn)
        .await
    }

    /// Project an `m.space.child` state event into the `space_children` index
    /// and refresh the space summary.
    ///
    /// Valid children carry a non-empty `via` array; an empty/missing `via` is
    /// the spec-defined removal marker, so the index row is deleted and the
    /// `/children` and `/hierarchy` views stay in agreement.
    pub async fn project_space_child_event(
        &self,
        parent_room_id: &str,
        child_room_id: &str,
        sender: &str,
        content: &serde_json::Value,
        origin_server_ts: i64,
    ) -> Result<(), sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        self.project_space_child_event_on(&mut conn, parent_room_id, child_room_id, sender, content, origin_server_ts)
            .await
    }

    /// Transaction-scoped [`Self::project_space_child_event`].
    pub async fn project_space_child_event_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        parent_room_id: &str,
        child_room_id: &str,
        sender: &str,
        content: &serde_json::Value,
        origin_server_ts: i64,
    ) -> Result<(), sqlx::Error> {
        self.project_space_child_event_on(&mut *tx, parent_room_id, child_room_id, sender, content, origin_server_ts)
            .await
    }

    pub(super) async fn get_space_by_room_on(
        conn: &mut PgConnection,
        room_id: &str,
    ) -> Result<Option<Space>, sqlx::Error> {
        sqlx::query_as!(
            Space,
            r#"SELECT space_id, room_id AS "room_id!", name, topic, avatar_url, creator, join_rule AS "join_rule!", visibility, created_ts, updated_ts, is_public AS "is_public!", parent_space_id, room_type FROM spaces WHERE room_id = $1"#,
            room_id,
        )
        .fetch_optional(&mut *conn)
        .await
    }

    async fn project_space_child_event_on(
        &self,
        conn: &mut PgConnection,
        parent_room_id: &str,
        child_room_id: &str,
        sender: &str,
        content: &serde_json::Value,
        origin_server_ts: i64,
    ) -> Result<(), sqlx::Error> {
        let Some(space) = Self::get_space_by_room_on(conn, parent_room_id).await? else {
            return Ok(());
        };
        let via: Vec<String> = match content.get("via").and_then(|value| value.as_array()) {
            Some(servers) => servers
                .iter()
                .filter_map(|server| server.as_str())
                .filter(|server| !server.trim().is_empty())
                .map(str::to_string)
                .collect(),
            None => Vec::new(),
        };

        if via.is_empty() {
            Self::remove_child_on(conn, &space.space_id, child_room_id).await?;
        } else {
            let is_suggested = content.get("suggested").and_then(|value| value.as_bool()).unwrap_or(false);
            let request = AddChildRequest {
                space_id: space.space_id.clone(),
                room_id: child_room_id.to_string(),
                sender: sender.to_string(),
                is_suggested,
                via_servers: via,
            };
            Self::add_child_on(conn, request, origin_server_ts).await?;
        }
        Self::update_space_summary_on(conn, &space.space_id).await?;
        Ok(())
    }
}
