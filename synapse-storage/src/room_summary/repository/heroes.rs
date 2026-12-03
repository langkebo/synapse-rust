use super::*;

impl RoomSummaryStorage {
    /// See [`get_members`].
    pub async fn get_members(&self, room_id: &str) -> Result<Vec<RoomSummaryMember>, sqlx::Error> {
        let rows = sqlx::query_as!(
            RoomSummaryMember,
            r"SELECT id, room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts FROM room_summary_members WHERE room_id = $1 ORDER BY is_hero DESC, user_id",
            room_id
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// 分页读取房间摘要成员（BE-02）。
    ///
    /// 与 [`get_members`] 使用同一排序（`is_hero DESC, user_id`），但强制
    /// `LIMIT/OFFSET`，避免 HTTP 端点把全量成员直接返回给客户端。
    pub async fn get_members_page(
        &self,
        room_id: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<RoomSummaryMember>, sqlx::Error> {
        let rows = sqlx::query_as!(
            RoomSummaryMember,
            r"SELECT id, room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts FROM room_summary_members WHERE room_id = $1 ORDER BY is_hero DESC, user_id LIMIT $2 OFFSET $3",
            room_id,
            limit,
            offset
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`get_heroes`].
    pub async fn get_heroes(&self, room_id: &str, limit: i64) -> Result<Vec<RoomSummaryMember>, sqlx::Error> {
        let rows = sqlx::query_as!(
            RoomSummaryMember,
            r"
            SELECT id, room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts FROM room_summary_members
            WHERE room_id = $1 AND membership = 'join'
            ORDER BY is_hero DESC, last_active_ts DESC NULLS LAST
            LIMIT $2
            ",
            room_id,
            limit
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// Batch variant of [`get_heroes`] that fetches heroes for multiple rooms
    /// in a single query, respecting the same per-room limit via a window
    /// function. Returns heroes keyed by `room_id`.
    pub async fn get_heroes_batch(
        &self,
        room_ids: &[String],
        limit: i64,
    ) -> Result<std::collections::HashMap<String, Vec<RoomSummaryMember>>, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        let rows = sqlx::query_as!(
            RoomSummaryMember,
            r"
            SELECT id, room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            FROM (
                SELECT id, room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts,
                       ROW_NUMBER() OVER (PARTITION BY room_id ORDER BY is_hero DESC, last_active_ts DESC NULLS LAST) AS rn
                FROM room_summary_members
                WHERE room_id = ANY($1) AND membership = 'join'
            ) t
            WHERE rn <= $2
            ",
            room_ids,
            limit
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut result: std::collections::HashMap<String, Vec<RoomSummaryMember>> =
            room_ids.iter().map(|id| (id.clone(), Vec::new())).collect();

        for member in rows {
            if let Some(heroes) = result.get_mut(&member.room_id) {
                heroes.push(member);
            }
        }

        Ok(result)
    }

    /// See [`get_hero_candidates`].
    pub async fn get_hero_candidates(&self, room_id: &str, limit: i64) -> Result<Vec<RoomSummaryMember>, sqlx::Error> {
        let rows = sqlx::query_as!(
            RoomSummaryMember,
            r"
            SELECT id, room_id, user_id, display_name, avatar_url, membership, is_hero, last_active_ts, updated_ts, created_ts
            FROM room_summary_members
            WHERE room_id = $1 AND membership = 'join'
            ORDER BY last_active_ts DESC NULLS LAST, updated_ts DESC, user_id ASC
            LIMIT $2
            ",
            room_id,
            limit
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`set_hero_members`].
    pub async fn set_hero_members(&self, room_id: &str, hero_user_ids: &[String]) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            UPDATE room_summary_members
            SET is_hero = user_id = ANY($2::text[])
            WHERE room_id = $1
            ",
            room_id,
            hero_user_ids
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }
}
