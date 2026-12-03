//! Space hierarchy queries (split from `repository.rs`).

use std::collections::HashMap;

use super::super::models::*;
use super::SpaceStorage;

impl SpaceStorage {
    /// See [`get_joined_member_counts_batch`].
    ///
    /// One query for the whole child list; the hierarchy builder previously
    /// issued a per-room `COUNT(*)`.
    pub async fn get_joined_member_counts_batch(
        &self,
        room_ids: &[String],
    ) -> Result<HashMap<String, i64>, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query!(
            r#"SELECT room_id, COUNT(*) AS "count!" FROM room_memberships WHERE room_id = ANY($1) AND membership = 'join' GROUP BY room_id"#,
            room_ids,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(|row| (row.room_id, row.count)).collect())
    }

    /// See [`get_space_hierarchy`].
    ///
    /// `limit` caps both the children and the members lists: the legacy
    /// `/hierarchy` response has no pagination token, so an unbounded query
    /// would let one large space materialise its whole child list in memory.
    pub async fn get_space_hierarchy(
        &self,
        space_id: &str,
        _max_depth: i32,
        limit: i64,
    ) -> Result<SpaceHierarchy, sqlx::Error> {
        let space = self.get_space(space_id).await?.ok_or_else(|| sqlx::Error::RowNotFound)?;

        let children = self.get_space_children_paginated(space_id, limit, None, None).await?;
        let mut members = self.get_space_members(space_id).await?;
        if members.len() > limit as usize {
            members.truncate(limit as usize);
        }

        Ok(SpaceHierarchy { space, children, members })
    }
}
