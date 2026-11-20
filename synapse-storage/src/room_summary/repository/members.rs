use super::*;
use synapse_common::current_timestamp_millis;

impl RoomSummaryStorage {
    /// See [`add_member`].
    pub async fn add_member(&self, request: CreateSummaryMemberRequest) -> Result<RoomSummaryMember, sqlx::Error> {
        tracing::info!(room_id = %request.room_id, user_id = %request.user_id, membership = %request.membership, "Adding member to room summary");
        // Ensure the aggregate root exists before the child row lands, otherwise
        // `refresh_member_counts` below updates zero rows and the member becomes an orphan.
        self.ensure_summary(&request.room_id).await?;
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            RoomSummaryMember,
            r"
            INSERT INTO room_summary_members (
                room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)
            ON CONFLICT (room_id, user_id) DO UPDATE SET
                display_name = COALESCE(EXCLUDED.display_name, room_summary_members.display_name),
                avatar_url = COALESCE(EXCLUDED.avatar_url, room_summary_members.avatar_url),
                membership = EXCLUDED.membership,
                is_hero = COALESCE(EXCLUDED.is_hero, room_summary_members.is_hero),
                last_active_ts = COALESCE(EXCLUDED.last_active_ts, room_summary_members.last_active_ts),
                updated_ts = EXCLUDED.updated_ts
            RETURNING id, room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            ",
            &request.room_id,
            &request.user_id,
            request.display_name.as_deref(),
            request.avatar_url.as_deref(),
            &request.membership,
            request.is_hero.unwrap_or(false),
            request.last_active_ts,
            now
        )
        .fetch_one(&*self.pool)
        .await?;

        self.refresh_member_counts(&request.room_id).await?;

        Ok(row)
    }

    /// DB-06 / P0-2: transactional variant of `add_member`. Writes the
    /// `room_summary_members` row inside the caller's transaction, then
    /// runs the member-count refresh in the same transaction so both
    /// tables stay consistent.
    pub async fn add_member_in_tx(
        &self,
        request: CreateSummaryMemberRequest,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<RoomSummaryMember, sqlx::Error> {
        tracing::info!(room_id = %request.room_id, user_id = %request.user_id, membership = %request.membership, "Adding member to room summary (in tx)");
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            RoomSummaryMember,
            r"
            INSERT INTO room_summary_members (
                room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)
            ON CONFLICT (room_id, user_id) DO UPDATE SET
                display_name = COALESCE(EXCLUDED.display_name, room_summary_members.display_name),
                avatar_url = COALESCE(EXCLUDED.avatar_url, room_summary_members.avatar_url),
                membership = EXCLUDED.membership,
                is_hero = COALESCE(EXCLUDED.is_hero, room_summary_members.is_hero),
                last_active_ts = COALESCE(EXCLUDED.last_active_ts, room_summary_members.last_active_ts),
                updated_ts = EXCLUDED.updated_ts
            RETURNING id, room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            ",
            &request.room_id,
            &request.user_id,
            request.display_name.as_deref(),
            request.avatar_url.as_deref(),
            &request.membership,
            request.is_hero.unwrap_or(false),
            request.last_active_ts,
            now
        )
        .fetch_one(&mut **tx)
        .await?;

        // refresh_member_counts has no tx variant; do it inline.
        sqlx::query!(
            r"
            UPDATE room_summaries
            SET
                member_count = counts.member_count,
                joined_member_count = counts.joined_member_count,
                invited_member_count = counts.invited_member_count,
                updated_ts = $2
            FROM (
                SELECT
                    COUNT(*)::BIGINT AS member_count,
                    COUNT(*) FILTER (WHERE membership = 'join')::BIGINT AS joined_member_count,
                    COUNT(*) FILTER (WHERE membership = 'invite')::BIGINT AS invited_member_count
                FROM room_summary_members
                WHERE room_id = $1
            ) AS counts
            WHERE room_summaries.room_id = $1
            ",
            &request.room_id,
            now
        )
        .execute(&mut **tx)
        .await?;

        Ok(row)
    }

    /// See [`add_members_batch`].
    pub async fn add_members_batch(
        &self,
        room_id: &str,
        members: Vec<CreateSummaryMemberRequest>,
    ) -> Result<usize, sqlx::Error> {
        if members.is_empty() {
            return Ok(0);
        }

        tracing::info!(room_id = %room_id, count = members.len(), "Batch adding members to room summary");

        // Ensure the aggregate root exists before the child rows land, otherwise
        // `refresh_member_counts` below updates zero rows and the members become orphans.
        self.ensure_summary(room_id).await?;

        let now = current_timestamp_millis();
        let mut user_ids: Vec<String> = Vec::with_capacity(members.len());
        let mut display_names: Vec<Option<String>> = Vec::with_capacity(members.len());
        let mut avatar_urls: Vec<Option<String>> = Vec::with_capacity(members.len());
        let mut memberships: Vec<String> = Vec::with_capacity(members.len());
        let mut is_heroes: Vec<bool> = Vec::with_capacity(members.len());
        let mut last_active_tss: Vec<Option<i64>> = Vec::with_capacity(members.len());
        let mut nows: Vec<i64> = Vec::with_capacity(members.len());

        for m in &members {
            user_ids.push(m.user_id.clone());
            display_names.push(m.display_name.clone());
            avatar_urls.push(m.avatar_url.clone());
            memberships.push(m.membership.clone());
            is_heroes.push(m.is_hero.unwrap_or(false));
            last_active_tss.push(m.last_active_ts);
            nows.push(now);
        }

        // NOTE(C9): intentionally dynamic. `query!` cannot type-check this call because the
        // per-element-nullable arrays below (`Vec<Option<String>>` / `Vec<Option<i64>>`) have no
        // mapping in sqlx-postgres' `param_type_for_id` (only non-null element arrays such as
        // `Vec<String> | &[String]` are registered), so the macro rejects `&[Option<String>]`
        // with E0308. Tightening direction: pass one `jsonb_to_recordset($2)` argument instead of
        // seven parallel arrays, or wait for sqlx to register `Vec<Option<T>>` params.
        let result = sqlx::query(
            r"
            INSERT INTO room_summary_members (
                room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            )
            SELECT $1, u, d, a, m, h, l, n, n
            FROM UNNEST($2::TEXT[], $3::TEXT[], $4::TEXT[], $5::TEXT[], $6::BOOLEAN[], $7::BIGINT[], $8::BIGINT[])
            AS t(u, d, a, m, h, l, n)
            ON CONFLICT (room_id, user_id) DO UPDATE SET
                display_name = COALESCE(EXCLUDED.display_name, room_summary_members.display_name),
                avatar_url = COALESCE(EXCLUDED.avatar_url, room_summary_members.avatar_url),
                membership = EXCLUDED.membership,
                is_hero = COALESCE(EXCLUDED.is_hero, room_summary_members.is_hero),
                last_active_ts = COALESCE(EXCLUDED.last_active_ts, room_summary_members.last_active_ts),
                updated_ts = EXCLUDED.updated_ts
            ",
        )
        .bind(room_id)
        .bind(&user_ids)
        .bind(&display_names)
        .bind(&avatar_urls)
        .bind(&memberships)
        .bind(&is_heroes)
        .bind(&last_active_tss)
        .bind(&nows)
        .execute(&*self.pool)
        .await?;

        self.refresh_member_counts(room_id).await?;

        Ok(result.rows_affected() as usize)
    }

    /// See [`update_member`].
    pub async fn update_member(
        &self,
        room_id: &str,
        user_id: &str,
        request: UpdateSummaryMemberRequest,
    ) -> Result<RoomSummaryMember, sqlx::Error> {
        tracing::info!(room_id = %room_id, user_id = %user_id, "Updating room summary member");
        let now = current_timestamp_millis();
        let row = sqlx::query_as!(
            RoomSummaryMember,
            r"
            UPDATE room_summary_members SET
                display_name = COALESCE($3, display_name),
                avatar_url = COALESCE($4, avatar_url),
                membership = COALESCE($5, membership),
                is_hero = COALESCE($6, is_hero),
                last_active_ts = COALESCE($7, last_active_ts),
                updated_ts = $8
            WHERE room_id = $1 AND user_id = $2
            RETURNING id, room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            ",
            room_id,
            user_id,
            request.display_name.as_deref(),
            request.avatar_url.as_deref(),
            request.membership.as_deref(),
            request.is_hero,
            request.last_active_ts,
            now
        )
        .fetch_one(&*self.pool)
        .await?;

        self.refresh_member_counts(room_id).await?;

        Ok(row)
    }

    /// See [`remove_member`].
    pub async fn remove_member(&self, room_id: &str, user_id: &str) -> Result<(), sqlx::Error> {
        tracing::info!(room_id = %room_id, user_id = %user_id, "Removing member from room summary");
        sqlx::query!("DELETE FROM room_summary_members WHERE room_id = $1 AND user_id = $2", room_id, user_id)
            .execute(&*self.pool)
            .await?;

        self.refresh_member_counts(room_id).await?;

        Ok(())
    }

    /// I-01: transactional variant of `remove_member`. Deletes the
    /// `room_summary_members` row inside the caller's transaction and
    /// refreshes the aggregate counts in the same transaction so a
    /// `room_memberships` leave/kick/ban cannot leave a stale projection
    /// row behind.
    pub async fn remove_member_in_tx(
        &self,
        room_id: &str,
        user_id: &str,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), sqlx::Error> {
        tracing::info!(room_id = %room_id, user_id = %user_id, "Removing member from room summary (in tx)");
        sqlx::query!("DELETE FROM room_summary_members WHERE room_id = $1 AND user_id = $2", room_id, user_id)
            .execute(&mut **tx)
            .await?;

        let now = current_timestamp_millis();
        // refresh_member_counts has no tx variant; do it inline.
        sqlx::query!(
            r"
            UPDATE room_summaries
            SET
                member_count = counts.member_count,
                joined_member_count = counts.joined_member_count,
                invited_member_count = counts.invited_member_count,
                updated_ts = $2
            FROM (
                SELECT
                    COUNT(*)::BIGINT AS member_count,
                    COUNT(*) FILTER (WHERE membership = 'join')::BIGINT AS joined_member_count,
                    COUNT(*) FILTER (WHERE membership = 'invite')::BIGINT AS invited_member_count
                FROM room_summary_members
                WHERE room_id = $1
            ) AS counts
            WHERE room_summaries.room_id = $1
            ",
            room_id,
            now
        )
        .execute(&mut **tx)
        .await?;

        Ok(())
    }
}
