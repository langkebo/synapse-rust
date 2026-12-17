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

    /// Current `m.space.child` state events of `room_id`, read from the real
    /// event log (K-44). Only state events whose content still carries a
    /// non-empty `via` list are children; an empty-content `m.space.child`
    /// event is the canonical "removed" marker and is filtered out.
    ///
    /// Legacy fallback: spaces that predate the dual-write have no
    /// `m.space.child` events at all, so their `space_children` index rows are
    /// projected instead.
    pub(super) async fn get_children_state_events(&self, room_id: &str) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT DISTINCT ON (state_key)
                state_key AS "state_key!",
                sender,
                content,
                origin_server_ts
            FROM events
            WHERE room_id = $1
              AND event_type = 'm.space.child'
              AND state_key IS NOT NULL
              AND COALESCE(is_redacted, FALSE) = FALSE
            ORDER BY state_key, origin_server_ts DESC, stream_ordering DESC NULLS LAST, event_id DESC
            "#,
            room_id,
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut events: Vec<serde_json::Value> =
            rows.into_iter()
                .filter(|row| {
                    row.content.get("via").and_then(|via| via.as_array()).is_some_and(|via| {
                        via.iter().any(|server| server.as_str().is_some_and(|s| !s.trim().is_empty()))
                    })
                })
                .map(|row| {
                    serde_json::json!({
                        "type": "m.space.child",
                        "state_key": row.state_key,
                        "content": row.content,
                        "sender": row.sender,
                        "origin_server_ts": row.origin_server_ts,
                    })
                })
                .collect();

        if events.is_empty() {
            let children = if let Some(space) = self.get_space_by_room(room_id).await? {
                self.get_space_children(&space.space_id).await?
            } else {
                Vec::new()
            };
            events = children
                .into_iter()
                .map(|child| {
                    serde_json::json!({
                        "type": "m.space.child",
                        "state_key": child.room_id,
                        "content": {
                            "via": child.via_servers,
                            "suggested": child.is_suggested,
                        },
                        "sender": child.sender,
                        "origin_server_ts": child.added_ts,
                    })
                })
                .collect();
        }

        Ok(events)
    }
}
