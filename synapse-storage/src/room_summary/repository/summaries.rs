use super::*;
use synapse_common::current_timestamp_millis;

impl RoomSummaryStorage {
    /// See [`create_summary`].
    ///
    /// BUS-18: implemented as a single `INSERT ... ON CONFLICT (room_id) DO
    /// UPDATE` so concurrent create/ensure calls cannot lose each other's writes.
    /// On conflict the same `COALESCE(request, existing)` merge that
    /// [`Self::update_summary`] uses is applied, so a racing "create" behaves
    /// like an update instead of erroring or clobbering omitted fields.
    pub async fn create_summary(&self, request: CreateRoomSummaryRequest) -> Result<RoomSummary, sqlx::Error> {
        tracing::info!(room_id = %request.room_id, "Creating room summary");
        let now = current_timestamp_millis();

        // Runtime (non-macro) query: runtime SQL keeps working with the offline
        // sqlx cache while the statement is being changed.
        let row = sqlx::query_as::<_, RoomSummary>(
            r"
            INSERT INTO room_summaries (
                room_id, room_type, name, topic, avatar_url, canonical_alias,
                join_rules, history_visibility, guest_access, is_direct, is_space,
                is_encrypted, member_count, joined_member_count, invited_member_count, hero_users,
                unread_notifications, unread_highlight, updated_ts, created_ts
            )
            VALUES (
                $1, $2, $3, $4, $5, $6,
                COALESCE($7, 'invite'), COALESCE($8, 'shared'), COALESCE($9, 'forbidden'),
                COALESCE($10, FALSE), COALESCE($11, FALSE),
                FALSE, 0, 0, 0, '[]'::jsonb, 0, 0, $12, $12
            )
            ON CONFLICT (room_id) DO UPDATE SET
                room_type = COALESCE($2, room_summaries.room_type),
                name = COALESCE($3, room_summaries.name),
                topic = COALESCE($4, room_summaries.topic),
                avatar_url = COALESCE($5, room_summaries.avatar_url),
                canonical_alias = COALESCE($6, room_summaries.canonical_alias),
                join_rules = COALESCE($7, room_summaries.join_rules),
                history_visibility = COALESCE($8, room_summaries.history_visibility),
                guest_access = COALESCE($9, room_summaries.guest_access),
                is_direct = COALESCE($10, room_summaries.is_direct),
                is_space = COALESCE($11, room_summaries.is_space),
                updated_ts = $12
            RETURNING id, room_id, room_type, name, topic, avatar_url, canonical_alias, join_rules AS join_rule, history_visibility, guest_access, is_direct, is_space, is_encrypted, member_count, joined_member_count, invited_member_count, hero_users, last_event_id, last_event_ts, last_message_ts, unread_notifications, unread_highlight, updated_ts, created_ts
            ",
        )
        .bind(&request.room_id)
        .bind(request.room_type.as_deref())
        .bind(request.name.as_deref())
        .bind(request.topic.as_deref())
        .bind(request.avatar_url.as_deref())
        .bind(request.canonical_alias.as_deref())
        .bind(request.join_rule.as_deref())
        .bind(request.history_visibility.as_deref())
        .bind(request.guest_access.as_deref())
        .bind(request.is_direct)
        .bind(request.is_space)
        .bind(now)
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_summary`].
    pub async fn get_summary(&self, room_id: &str) -> Result<Option<RoomSummary>, sqlx::Error> {
        tracing::debug!(room_id = %room_id, "Querying room summary");
        let row = sqlx::query_as!(
            RoomSummary,
            r"SELECT id, room_id, room_type, name, topic, avatar_url, canonical_alias, join_rules AS join_rule, history_visibility, guest_access, is_direct, is_space, is_encrypted, member_count, joined_member_count, invited_member_count, hero_users, last_event_id, last_event_ts, last_message_ts, unread_notifications, unread_highlight, updated_ts, created_ts FROM room_summaries WHERE room_id = $1",
            room_id
        )
        .fetch_optional(&*self.pool)
        .await?;

        // A missing summary is an ordinary cache-miss on a read path, not a
        // degraded state: callers fall back to the authoritative tables. WARN
        // here would flood the log (and the deploy log gate) for every cold read.
        if row.is_none() {
            tracing::debug!(room_id = %room_id, "Room summary not found");
        }

        Ok(row)
    }

    /// See [`update_summary`].
    pub async fn update_summary(
        &self,
        room_id: &str,
        request: UpdateRoomSummaryRequest,
    ) -> Result<RoomSummary, sqlx::Error> {
        tracing::info!(room_id = %room_id, "Updating room summary");
        let now = current_timestamp_millis();

        // The aggregate root can be absent for federated rooms (see `ensure_summary`).
        // Retry once after materialising it, so the hot path costs no extra SELECT when
        // the row is already present.
        for _ in 0..2 {
            let row = sqlx::query_as!(
                RoomSummary,
                r"
            UPDATE room_summaries SET
                name = COALESCE($2, name),
                topic = COALESCE($3, topic),
                avatar_url = COALESCE($4, avatar_url),
                canonical_alias = COALESCE($5, canonical_alias),
                join_rules = COALESCE($6, join_rules),
                history_visibility = COALESCE($7, history_visibility),
                guest_access = COALESCE($8, guest_access),
                is_direct = COALESCE($9, is_direct),
                is_space = COALESCE($10, is_space),
                is_encrypted = COALESCE($11, is_encrypted),
                last_event_id = COALESCE($12, last_event_id),
                last_event_ts = COALESCE($13, last_event_ts),
                last_message_ts = COALESCE($14, last_message_ts),
                hero_users = COALESCE($15, hero_users),
                updated_ts = $16
            WHERE room_id = $1
            RETURNING id, room_id, room_type, name, topic, avatar_url, canonical_alias, join_rules AS join_rule, history_visibility, guest_access, is_direct, is_space, is_encrypted, member_count, joined_member_count, invited_member_count, hero_users, last_event_id, last_event_ts, last_message_ts, unread_notifications, unread_highlight, updated_ts, created_ts
            ",
                room_id,
                request.name.as_deref(),
                request.topic.as_deref(),
                request.avatar_url.as_deref(),
                request.canonical_alias.as_deref(),
                request.join_rule.as_deref(),
                request.history_visibility.as_deref(),
                request.guest_access.as_deref(),
                request.is_direct,
                request.is_space,
                request.is_encrypted,
                request.last_event_id.as_deref(),
                request.last_event_ts,
                request.last_message_ts,
                request.hero_users.as_ref(),
                now
            )
            .fetch_optional(&*self.pool)
            .await?;

            if let Some(row) = row {
                return Ok(row);
            }

            self.ensure_summary(room_id).await?;
        }

        Err(sqlx::Error::RowNotFound)
    }

    /// See [`set_room_type`].
    ///
    /// `room_type` mirrors the room's `m.room.create` `type` (`m.space`,
    /// custom app types, …) and is what the sliding sync `room_types` /
    /// `not_room_types` filters match against. Rooms that enter through
    /// federation never pass the `createRoom` path which seeds it, so it is
    /// projected from the create event. `is_space` is derived, never supplied.
    ///
    /// The row is materialised when missing: the create event can be projected
    /// before any other summary write has created the aggregate root.
    /// `room_type = NULL` means "no type" and therefore leaves an existing value
    /// untouched, exactly like the other projections in [`update_summary`].
    pub async fn set_room_type(&self, room_id: &str, room_type: Option<&str>) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query!(
            r"
            INSERT INTO room_summaries (room_id, room_type, is_space, updated_ts, created_ts)
            VALUES ($1, $2, COALESCE($2 = 'm.space', FALSE), $3, $3)
            ON CONFLICT (room_id) DO UPDATE SET
                room_type = COALESCE(EXCLUDED.room_type, room_summaries.room_type),
                is_space = CASE
                    WHEN EXCLUDED.room_type IS NULL THEN room_summaries.is_space
                    ELSE EXCLUDED.room_type = 'm.space'
                END,
                updated_ts = EXCLUDED.updated_ts
            ",
            room_id,
            room_type,
            now
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`set_canonical_alias`].
    pub async fn set_canonical_alias(
        &self,
        room_id: &str,
        canonical_alias: Option<&str>,
    ) -> Result<RoomSummary, sqlx::Error> {
        let now = current_timestamp_millis();
        for _ in 0..2 {
            let row = sqlx::query_as!(
                RoomSummary,
                r"
            UPDATE room_summaries
            SET canonical_alias = $2,
                updated_ts = $3
            WHERE room_id = $1
            RETURNING id, room_id, room_type, name, topic, avatar_url, canonical_alias, join_rules AS join_rule, history_visibility, guest_access, is_direct, is_space, is_encrypted, member_count, joined_member_count, invited_member_count, hero_users, last_event_id, last_event_ts, last_message_ts, unread_notifications, unread_highlight, updated_ts, created_ts
            ",
                room_id,
                canonical_alias,
                now
            )
            .fetch_optional(&*self.pool)
            .await?;

            if let Some(row) = row {
                return Ok(row);
            }

            self.ensure_summary(room_id).await?;
        }

        Err(sqlx::Error::RowNotFound)
    }

    /// See [`delete_summary`].
    pub async fn delete_summary(&self, room_id: &str) -> Result<(), sqlx::Error> {
        tracing::info!(room_id = %room_id, "Deleting room summary");
        sqlx::query!("DELETE FROM room_summaries WHERE room_id = $1", room_id).execute(&*self.pool).await?;

        Ok(())
    }

    /// See [`get_summaries_by_ids`].
    pub async fn get_summaries_by_ids(&self, room_ids: &[String]) -> Result<Vec<RoomSummary>, sqlx::Error> {
        let rows = sqlx::query_as!(
            RoomSummary,
            r"SELECT id, room_id, room_type, name, topic, avatar_url, canonical_alias, join_rules AS join_rule, history_visibility, guest_access, is_direct, is_space, is_encrypted, member_count, joined_member_count, invited_member_count, hero_users, last_event_id, last_event_ts, last_message_ts, unread_notifications, unread_highlight, updated_ts, created_ts FROM room_summaries WHERE room_id = ANY($1)",
            room_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`get_summaries_for_user`].
    pub async fn get_summaries_for_user(&self, user_id: &str) -> Result<Vec<RoomSummary>, sqlx::Error> {
        tracing::debug!(user_id = %user_id, "Querying room summaries for user");
        let rows = sqlx::query_as!(
            RoomSummary,
            r"
            SELECT rs.id, rs.room_id, rs.room_type, rs.name, rs.topic, rs.avatar_url, rs.canonical_alias, rs.join_rules AS join_rule, rs.history_visibility, rs.guest_access, rs.is_direct, rs.is_space, rs.is_encrypted, rs.member_count, rs.joined_member_count, rs.invited_member_count, rs.hero_users, rs.last_event_id, rs.last_event_ts, rs.last_message_ts, rs.unread_notifications, rs.unread_highlight, rs.updated_ts, rs.created_ts FROM room_summaries rs
            INNER JOIN room_summary_members rsm ON rs.room_id = rsm.room_id
            WHERE rsm.user_id = $1 AND rsm.membership IN ('join', 'invite')
            ORDER BY rs.last_event_ts DESC NULLS LAST
            ",
            user_id
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`increment_unread_notifications`].
    pub async fn increment_unread_notifications(&self, room_id: &str, highlight: bool) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        if highlight {
            sqlx::query!(
                "UPDATE room_summaries SET unread_notifications = unread_notifications + 1, unread_highlight = unread_highlight + 1, updated_ts = $2 WHERE room_id = $1",
                room_id,
                now
            )
            .execute(&*self.pool)
            .await?;
        } else {
            sqlx::query!(
                "UPDATE room_summaries SET unread_notifications = unread_notifications + 1, updated_ts = $2 WHERE room_id = $1",
                room_id,
                now
            )
            .execute(&*self.pool)
            .await?;
        }

        Ok(())
    }

    /// See [`clear_unread_notifications`].
    pub async fn clear_unread_notifications(&self, room_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(
            "UPDATE room_summaries SET unread_notifications = 0, unread_highlight = 0, updated_ts = $2 WHERE room_id = $1",
            room_id,
            current_timestamp_millis()
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }
}
