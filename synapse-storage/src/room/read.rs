//! 房间与房间列表的读取路径（含公开房间目录与用户可见房间）。
//!
//! 2026-12-11（CQ-04）：从 `room/mod.rs` 拆出，行为不变。

use super::*;
use sqlx::Postgres;
use synapse_common::room_versions::DEFAULT_ROOM_VERSION;

impl RoomStorage {
    /// See [`get_room`].
    pub async fn get_room(&self, room_id: &str) -> Result<Option<Room>, sqlx::Error> {
        tracing::debug!(room_id = %room_id, "Querying room");
        let row = sqlx::query_as!(
            RoomRecord,
            r#"
            SELECT r.room_id, r.name, r.topic, r.avatar_url, r.canonical_alias, r.join_rules AS join_rule, r.creator AS creator_user_id, r.room_version,
                  COALESCE(rs.member_count, joined.joined_members, 0) as member_count, rs.is_encrypted AS "is_encrypted?", r.is_public, r.history_visibility, r.created_ts
            FROM rooms r
            LEFT JOIN room_summaries rs ON rs.room_id = r.room_id
            LEFT JOIN (
                SELECT room_id, COUNT(*)::BIGINT AS joined_members
                FROM room_memberships
                WHERE membership = 'join'
                GROUP BY room_id
            ) joined ON joined.room_id = r.room_id
            WHERE r.room_id = $1
            "#,
            room_id
        )
        .fetch_optional(&*self.pool)
        .await?;
        if let Some(row) = row {
            Ok(Some(Room {
                room_id: row.room_id,
                name: row.name,
                topic: row.topic,
                avatar_url: row.avatar_url,
                canonical_alias: row.canonical_alias,
                join_rule: row.join_rule.unwrap_or_else(|| DEFAULT_JOIN_RULE.to_string()),
                creator_user_id: row.creator_user_id,
                room_version: row.room_version.unwrap_or_else(|| DEFAULT_ROOM_VERSION.to_string()),
                encryption: Self::encryption_from_is_encrypted(row.is_encrypted),
                is_public: row.is_public.unwrap_or(false),
                member_count: row.member_count.unwrap_or(0),
                history_visibility: row.history_visibility.unwrap_or_else(|| DEFAULT_HISTORY_VISIBILITY.to_string()),
                created_ts: row.created_ts,
            }))
        } else {
            tracing::warn!(room_id = %room_id, "Room not found");
            Ok(None)
        }
    }

    /// See [`get_rooms_batch`].
    pub async fn get_rooms_batch(&self, room_ids: &[String]) -> Result<Vec<Room>, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(Vec::new());
        }

        let rows: Vec<RoomRecord> = sqlx::query_as!(
            RoomRecord,
            r#"
            SELECT r.room_id AS "room_id!", r.name, r.topic, r.avatar_url, r.canonical_alias, r.join_rules AS join_rule, r.creator AS creator_user_id, r.room_version,
                  r.is_public, rs.member_count as member_count, rs.is_encrypted AS "is_encrypted?", r.history_visibility, r.created_ts AS "created_ts!"
            FROM rooms r
            LEFT JOIN room_summaries rs ON rs.room_id = r.room_id
            WHERE r.room_id = ANY($1)
            "#,
            room_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows
            .iter()
            .map(|row| Room {
                room_id: row.room_id.clone(),
                name: row.name.clone(),
                topic: row.topic.clone(),
                avatar_url: row.avatar_url.clone(),
                canonical_alias: row.canonical_alias.clone(),
                join_rule: row.join_rule.clone().unwrap_or_else(|| DEFAULT_JOIN_RULE.to_string()),
                creator_user_id: row.creator_user_id.clone(),
                room_version: row.room_version.clone().unwrap_or_else(|| DEFAULT_ROOM_VERSION.to_string()),
                encryption: Self::encryption_from_is_encrypted(row.is_encrypted),
                is_public: row.is_public.unwrap_or(false),
                member_count: row.member_count.unwrap_or(0),
                history_visibility: row
                    .history_visibility
                    .clone()
                    .unwrap_or_else(|| DEFAULT_HISTORY_VISIBILITY.to_string()),
                created_ts: row.created_ts,
            })
            .collect())
    }

    /// See [`get_room_creator`].
    pub async fn get_room_creator(&self, room_id: &str) -> Result<Option<String>, sqlx::Error> {
        let creator: Option<String> =
            sqlx::query_scalar!(r#"SELECT creator AS "creator!" FROM rooms WHERE room_id = $1"#, room_id)
                .fetch_optional(&*self.pool)
                .await?;
        Ok(creator)
    }

    /// See [`room_exists`].
    pub async fn room_exists(&self, room_id: &str) -> Result<bool, sqlx::Error> {
        let result = sqlx::query_scalar!(r#"SELECT 1 AS "exists" FROM rooms WHERE room_id = $1 LIMIT 1"#, room_id)
            .fetch_optional(&*self.pool)
            .await?;
        Ok(result.is_some())
    }

    /// See [`get_public_rooms`].
    pub async fn get_public_rooms(&self, limit: i64) -> Result<Vec<Room>, sqlx::Error> {
        self.get_public_rooms_paginated(limit, None, None, &crate::room::RoomTypeFilter::default()).await
    }

    /// Paginated public rooms list. Uses Keyset pagination (created_ts, room_id).
    pub async fn get_public_rooms_paginated(
        &self,
        limit: i64,
        since_ts: Option<i64>,
        since_room_id: Option<&str>,
        types: &crate::room::RoomTypeFilter,
    ) -> Result<Vec<Room>, sqlx::Error> {
        // 摘要字段（名称/简介/头像/加入规则）由 room_summaries 随状态事件更新，
        // rooms 表的同名列只在建房间时写入；公开目录必须优先读取摘要，否则改名/改简介后仍返回旧值。
        let rows: Vec<RoomRecord> = if let (Some(ts), Some(room_id)) = (since_ts, since_room_id) {
            sqlx::query_as!(
                RoomRecord,
                r#"
                SELECT r.room_id AS "room_id!",
                       COALESCE(rs.name, r.name) AS name,
                       COALESCE(rs.topic, r.topic) AS topic,
                       COALESCE(rs.avatar_url, r.avatar_url) AS avatar_url,
                       r.canonical_alias,
                       COALESCE(rs.join_rules, r.join_rules) AS join_rule,
                       r.creator AS creator_user_id,
                       r.room_version,
                       r.is_public,
                       COALESCE(rs.member_count, 0) AS "member_count?",
                       rs.is_encrypted AS "is_encrypted?",
                       r.history_visibility,
                       r.created_ts AS "created_ts!"
                FROM rooms r
                LEFT JOIN room_summaries rs ON rs.room_id = r.room_id
                WHERE r.is_public = TRUE AND (r.created_ts < $2 OR (r.created_ts = $2 AND r.room_id < $3))
                  AND ($4::TEXT[] IS NULL
                       OR rs.room_type = ANY($4::TEXT[])
                       OR ($5::BOOLEAN AND rs.room_type IS NULL))
                ORDER BY r.created_ts DESC, r.room_id DESC
                LIMIT $1
                "#,
                limit,
                ts,
                room_id,
                types.types.as_deref(),
                types.include_normal,
            )
            .fetch_all(&*self.pool)
            .await?
        } else {
            sqlx::query_as!(
                RoomRecord,
                r#"
                SELECT r.room_id AS "room_id!",
                       COALESCE(rs.name, r.name) AS name,
                       COALESCE(rs.topic, r.topic) AS topic,
                       COALESCE(rs.avatar_url, r.avatar_url) AS avatar_url,
                       r.canonical_alias,
                       COALESCE(rs.join_rules, r.join_rules) AS join_rule,
                       r.creator AS creator_user_id,
                       r.room_version,
                       r.is_public,
                       COALESCE(rs.member_count, 0) AS "member_count?",
                       rs.is_encrypted AS "is_encrypted?",
                       r.history_visibility,
                       r.created_ts AS "created_ts!"
                FROM rooms r
                LEFT JOIN room_summaries rs ON rs.room_id = r.room_id
                WHERE r.is_public = TRUE
                  AND ($2::TEXT[] IS NULL
                       OR rs.room_type = ANY($2::TEXT[])
                       OR ($3::BOOLEAN AND rs.room_type IS NULL))
                ORDER BY r.created_ts DESC, r.room_id DESC
                LIMIT $1
                "#,
                limit,
                types.types.as_deref(),
                types.include_normal,
            )
            .fetch_all(&*self.pool)
            .await?
        };
        Ok(rows
            .iter()
            .map(|row| Room {
                room_id: row.room_id.clone(),
                name: row.name.clone(),
                topic: row.topic.clone(),
                avatar_url: row.avatar_url.clone(),
                canonical_alias: row.canonical_alias.clone(),
                join_rule: row.join_rule.clone().unwrap_or_else(|| DEFAULT_JOIN_RULE.to_string()),
                creator_user_id: row.creator_user_id.clone(),
                room_version: row.room_version.clone().unwrap_or_else(|| DEFAULT_ROOM_VERSION.to_string()),
                encryption: Self::encryption_from_is_encrypted(row.is_encrypted),
                is_public: row.is_public.unwrap_or(false),
                member_count: row.member_count.unwrap_or(0),
                history_visibility: row
                    .history_visibility
                    .clone()
                    .unwrap_or_else(|| DEFAULT_HISTORY_VISIBILITY.to_string()),
                created_ts: row.created_ts,
            })
            .collect())
    }

    /// Returns the total number of public rooms, for the `total_room_count_estimate` field.
    pub async fn count_public_rooms(&self, types: &crate::room::RoomTypeFilter) -> Result<i64, sqlx::Error> {
        let count = sqlx::query_scalar!(
            r#"
            SELECT COUNT(*) AS "count!"
            FROM rooms r
            LEFT JOIN room_summaries rs ON rs.room_id = r.room_id
            WHERE r.is_public = TRUE
              AND ($1::text[] IS NULL
                   OR rs.room_type = ANY($1)
                   OR ($2::boolean AND rs.room_type IS NULL))
            "#,
            types.types.as_deref(),
            types.include_normal,
        )
        .fetch_one(&*self.pool)
        .await?;
        Ok(count)
    }

    /// See [`get_all_rooms_with_members`].
    pub async fn get_all_rooms_with_members(
        &self,
        limit: i64,
        from: Option<RoomSearchCursor>,
        order_by: RoomSearchOrder,
    ) -> Result<(Vec<(Room, i64)>, Option<String>), sqlx::Error> {
        // STO-05: read the maintainable counter on `room_summaries` instead of
        // joining `room_memberships` and aggregating. The old shape forced
        // `GROUP BY` over every room x every joined member before `LIMIT`
        // could apply, so each page re-scanned the whole membership table.
        let mut query_builder: sqlx::QueryBuilder<Postgres> = sqlx::QueryBuilder::new(
            r"
            SELECT r.room_id, r.name, r.topic, r.avatar_url, r.canonical_alias, r.join_rules, r.creator,
                r.room_version, r.is_public, rs.member_count as member_count, rs.is_encrypted as is_encrypted, r.history_visibility,
                r.created_ts, COALESCE(rs.joined_member_count, 0) as joined_members
            FROM rooms r
            LEFT JOIN room_summaries rs ON rs.room_id = r.room_id
            ",
        );

        query_builder.push(" WHERE 1 = 1 ");

        match (order_by, from) {
            (RoomSearchOrder::Created, Some(RoomSearchCursor::Created { created_ts, room_id })) => {
                query_builder.push(" AND (r.created_ts, r.room_id) < (");
                query_builder.push_bind(created_ts);
                query_builder.push(", ");
                query_builder.push_bind(room_id);
                query_builder.push(")");
            }
            (RoomSearchOrder::Name, Some(RoomSearchCursor::Name { name, created_ts, room_id })) => {
                query_builder.push(" AND (r.name, r.created_ts, r.room_id) < (");
                query_builder.push_bind(name);
                query_builder.push(", ");
                query_builder.push_bind(created_ts);
                query_builder.push(", ");
                query_builder.push_bind(room_id);
                query_builder.push(")");
            }
            (RoomSearchOrder::Size, Some(RoomSearchCursor::Size { member_count, created_ts, room_id })) => {
                query_builder.push(" AND (rs.member_count, r.created_ts, r.room_id) < (");
                query_builder.push_bind(member_count);
                query_builder.push(", ");
                query_builder.push_bind(created_ts);
                query_builder.push(", ");
                query_builder.push_bind(room_id);
                query_builder.push(")");
            }
            (_, None) => { /* No cursor */ }
            _ => { /* Mismatched cursor and order_by, treat as no cursor */ }
        };

        match order_by {
            RoomSearchOrder::Created => {
                query_builder.push(" ORDER BY r.created_ts DESC, r.room_id DESC");
            }
            RoomSearchOrder::Name => {
                query_builder.push(" ORDER BY r.name DESC, r.created_ts DESC, r.room_id DESC");
            }
            RoomSearchOrder::Size => {
                query_builder.push(" ORDER BY rs.member_count DESC, r.created_ts DESC, r.room_id DESC");
            }
        }

        query_builder.push(" LIMIT ");
        query_builder.push_bind(limit + 1); // Fetch one extra to check for next_batch

        let rows: Vec<RoomWithMembersRecord> = query_builder.build_query_as().fetch_all(&*self.pool).await?;

        // P5-fix: anchor the cursor to the LAST RETURNED row, not `get(limit)`.
        // The query fetches `LIMIT limit + 1` to detect a further page, and the
        // continue predicate is the strict `... < cursor`. Using the (limit+1)-th
        // row — which was never returned — made the next page skip it entirely
        // (5 rows with limit=2 yielded pages of 2 + 2 + 0). See P5 report §3.5.
        let next_batch = if rows.len() > limit as usize {
            rows.get(limit.saturating_sub(1) as usize).map(|last_room| {
                let cursor = match order_by {
                    RoomSearchOrder::Created => RoomSearchCursor::Created {
                        created_ts: last_room.created_ts,
                        room_id: last_room.room_id.clone(),
                    },
                    RoomSearchOrder::Name => RoomSearchCursor::Name {
                        name: last_room.name.clone(),
                        created_ts: last_room.created_ts,
                        room_id: last_room.room_id.clone(),
                    },
                    RoomSearchOrder::Size => RoomSearchCursor::Size {
                        member_count: last_room.member_count.unwrap_or(0),
                        created_ts: last_room.created_ts,
                        room_id: last_room.room_id.clone(),
                    },
                };
                encode_room_search_cursor(&cursor)
            })
        } else {
            None
        };

        let rooms = rows
            .into_iter()
            .take(limit as usize)
            .map(|row| {
                (
                    Room {
                        room_id: row.room_id.clone(),
                        name: row.name.clone(),
                        topic: row.topic.clone(),
                        avatar_url: row.avatar_url.clone(),
                        canonical_alias: row.canonical_alias.clone(),
                        join_rule: row.join_rule.clone().unwrap_or_else(|| DEFAULT_JOIN_RULE.to_string()),
                        creator_user_id: row.creator_user_id.clone(),
                        room_version: row.room_version.clone().unwrap_or_else(|| DEFAULT_ROOM_VERSION.to_string()),
                        encryption: Self::encryption_from_is_encrypted(row.is_encrypted),
                        is_public: row.is_public.unwrap_or(false),
                        member_count: row.member_count.unwrap_or(0),
                        history_visibility: row
                            .history_visibility
                            .clone()
                            .unwrap_or_else(|| DEFAULT_HISTORY_VISIBILITY.to_string()),
                        created_ts: row.created_ts,
                    },
                    row.joined_members.unwrap_or(0),
                )
            })
            .collect();
        Ok((rooms, next_batch))
    }

    /// See [`get_user_rooms`].
    pub async fn get_user_rooms(&self, user_id: &str) -> Result<Vec<String>, sqlx::Error> {
        let rows: Vec<String> = sqlx::query_scalar!(
            r"
            SELECT room_id FROM room_memberships WHERE user_id = $1 AND membership = 'join' ORDER BY room_id
            LIMIT 1000
            ",
            user_id
        )
        .fetch_all(&*self.pool)
        .await?;
        Ok(rows)
    }

    /// See [`search_rooms_for_user`].
    pub async fn search_rooms_for_user(
        &self,
        user_id: &str,
        search_pattern: &str,
        limit: i64,
    ) -> Result<Vec<(String, Option<String>, Option<String>, Option<String>, bool)>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT room_id, name, topic, avatar_url, is_public AS "is_public!"
            FROM rooms
            WHERE
                (name ILIKE $1 OR topic ILIKE $1)
                AND (
                    is_public = true
                    OR EXISTS (
                        SELECT 1
                        FROM room_memberships
                        WHERE room_memberships.room_id = rooms.room_id
                          AND room_memberships.user_id = $2
                          AND room_memberships.membership = 'join'
                    )
                )
            ORDER BY name
            LIMIT $3
            "#,
            search_pattern,
            user_id,
            limit
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(|r| (r.room_id, r.name, r.topic, r.avatar_url, r.is_public)).collect())
    }

    /// See [`get_user_room_list_summary`].
    pub async fn get_user_room_list_summary(
        &self,
        user_id: &str,
    ) -> Result<Vec<(String, String, String, String)>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT rm.room_id, rm.membership,
                   COALESCE(r.name, '') AS "name!",
                   COALESCE(r.avatar_url, '') AS "avatar_url!"
            FROM room_memberships rm
            LEFT JOIN rooms r ON rm.room_id = r.room_id
            WHERE rm.user_id = $1
            ORDER BY rm.updated_ts DESC
            "#,
            user_id
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(|r| (r.room_id, r.membership, r.name, r.avatar_url)).collect())
    }

    /// See [`get_user_rooms_paginated`].
    pub async fn get_user_rooms_paginated(
        &self,
        user_id: &str,
        limit: i64,
        from_room_id: Option<&str>,
    ) -> Result<Vec<String>, sqlx::Error> {
        if let Some(room_id) = from_room_id {
            sqlx::query_scalar!(
                r"
                SELECT room_id FROM room_memberships
                WHERE user_id = $1 AND membership = 'join' AND room_id > $2
                ORDER BY room_id ASC
                LIMIT $3
                ",
                user_id,
                room_id,
                limit
            )
            .fetch_all(&*self.pool)
            .await
        } else {
            sqlx::query_scalar!(
                r"
                SELECT room_id FROM room_memberships
                WHERE user_id = $1 AND membership = 'join'
                ORDER BY room_id ASC
                LIMIT $2
                ",
                user_id,
                limit
            )
            .fetch_all(&*self.pool)
            .await
        }
    }

    /// See [`get_room_count`].
    pub async fn get_room_count(&self) -> Result<i64, sqlx::Error> {
        let count = sqlx::query_scalar!(r#"SELECT COALESCE(COUNT(*), 0) AS "count!" FROM rooms"#)
            .fetch_one(&*self.pool)
            .await?;
        Ok(count)
    }

    /// See [`get_rooms_map`].
    pub async fn get_rooms_map(
        &self,
        room_ids: &[String],
    ) -> Result<std::collections::HashMap<String, Room>, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        let rooms = self.get_rooms_batch(room_ids).await?;

        Ok(rooms.into_iter().map(|r| (r.room_id.clone(), r)).collect())
    }
}
