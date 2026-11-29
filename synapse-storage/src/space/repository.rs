use super::models::*;
use crate::trigram_ranking::TrigramRanking;
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

fn escape_like_pattern(input: &str) -> String {
    input.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// The `SpaceStorage` struct.
#[derive(Clone)]
pub struct SpaceStorage {
    pool: Arc<PgPool>,
}

impl SpaceStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// See [`create_space`].
    pub async fn create_space(&self, request: CreateSpaceRequest) -> Result<Space, sqlx::Error> {
        let now = current_timestamp_millis();
        // Generate a synthetic space_id for this space.
        // For legacy room IDs (`!<id>:server`), extract the server portion.
        // For v12+ domainless room IDs (`!<id>`), use a synthetic server name.
        let space_server_part = if request.room_id.contains(':') {
            request.room_id.split(':').next_back().unwrap_or("localhost")
        } else {
            "localhost"
        };
        let space_id = format!("!space_{}:{}", uuid::Uuid::new_v4(), space_server_part);

        let space = sqlx::query_as!(
            Space,
            r#"
            INSERT INTO spaces (
                space_id, room_id, name, topic, avatar_url, creator,
                join_rule, visibility, is_public, created_ts, parent_space_id
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
            RETURNING space_id, room_id AS "room_id!", name, topic, avatar_url, creator, join_rule AS "join_rule!", visibility, created_ts, updated_ts, is_public AS "is_public!", parent_space_id, room_type
            "#,
            &space_id,
            &request.room_id,
            request.name.as_deref(),
            request.topic.as_deref(),
            request.avatar_url.as_deref(),
            &request.creator,
            request.join_rule.unwrap_or_else(|| "invite".to_string()),
            request.visibility.unwrap_or_else(|| "private".to_string()),
            request.is_public.unwrap_or(false),
            now,
            request.parent_space_id.as_deref(),
        )
        .fetch_one(&*self.pool)
        .await?;

        self.add_space_member(&space.space_id, &request.creator, "join", None).await?;

        Ok(space)
    }

    /// See [`get_space`].
    pub async fn get_space(&self, space_id: &str) -> Result<Option<Space>, sqlx::Error> {
        sqlx::query_as!(
            Space,
            r#"SELECT space_id, room_id AS "room_id!", name, topic, avatar_url, creator, join_rule AS "join_rule!", visibility, created_ts, updated_ts, is_public AS "is_public!", parent_space_id, room_type FROM spaces WHERE space_id = $1"#,
            space_id,
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`get_space_by_room`].
    pub async fn get_space_by_room(&self, room_id: &str) -> Result<Option<Space>, sqlx::Error> {
        sqlx::query_as!(
            Space,
            r#"SELECT space_id, room_id AS "room_id!", name, topic, avatar_url, creator, join_rule AS "join_rule!", visibility, created_ts, updated_ts, is_public AS "is_public!", parent_space_id, room_type FROM spaces WHERE room_id = $1"#,
            room_id,
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`get_spaces_by_rooms_batch`].
    pub async fn get_spaces_by_rooms_batch(&self, room_ids: &[String]) -> Result<HashMap<String, Space>, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let spaces = sqlx::query_as!(
            Space,
            r#"SELECT space_id, room_id AS "room_id!", name, topic, avatar_url, creator, join_rule AS "join_rule!", visibility, created_ts, updated_ts, is_public AS "is_public!", parent_space_id, room_type FROM spaces WHERE room_id = ANY($1)"#,
            room_ids,
        )
        .fetch_all(&*self.pool)
        .await?;
        let mut map = HashMap::with_capacity(spaces.len());
        for space in spaces {
            map.insert(space.room_id.clone(), space);
        }
        Ok(map)
    }

    /// See [`update_space`].
    pub async fn update_space(&self, space_id: &str, request: &UpdateSpaceRequest) -> Result<Space, sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query_as!(
            Space,
            r#"
            UPDATE spaces SET
                name = COALESCE($2, name),
                topic = COALESCE($3, topic),
                avatar_url = COALESCE($4, avatar_url),
                join_rule = COALESCE($5, join_rule),
                visibility = COALESCE($6, visibility),
                is_public = COALESCE($7, is_public),
                updated_ts = $8
            WHERE space_id = $1
            RETURNING space_id, room_id AS "room_id!", name, topic, avatar_url, creator, join_rule AS "join_rule!", visibility, created_ts, updated_ts, is_public AS "is_public!", parent_space_id, room_type
            "#,
            space_id,
            request.name.as_deref(),
            request.topic.as_deref(),
            request.avatar_url.as_deref(),
            request.join_rule.as_deref(),
            request.visibility.as_deref(),
            request.is_public,
            now,
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`delete_space`].
    pub async fn delete_space(&self, space_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(r"DELETE FROM spaces WHERE space_id = $1", space_id).execute(&*self.pool).await?;
        Ok(())
    }

    /// See [`add_child`].
    pub async fn add_child(&self, request: AddChildRequest) -> Result<SpaceChild, sqlx::Error> {
        let now = current_timestamp_millis();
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
            now,
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`remove_child`].
    pub async fn remove_child(&self, space_id: &str, room_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(r"DELETE FROM space_children WHERE space_id = $1 AND room_id = $2", space_id, room_id)
            .execute(&*self.pool)
            .await?;

        Ok(())
    }

    /// See [`get_space_children`].
    pub async fn get_space_children(&self, space_id: &str) -> Result<Vec<SpaceChild>, sqlx::Error> {
        sqlx::query_as!(
            SpaceChild,
            r#"
            SELECT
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
            FROM space_children
            WHERE space_id = $1
            ORDER BY added_ts
            "#,
            space_id,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`get_child_spaces`].
    pub async fn get_child_spaces(&self, room_id: &str) -> Result<Vec<SpaceChild>, sqlx::Error> {
        sqlx::query_as!(
            SpaceChild,
            r#"
            SELECT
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
            FROM space_children
            WHERE room_id = $1
            "#,
            room_id,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`add_space_member`].
    pub async fn add_space_member(
        &self,
        space_id: &str,
        user_id: &str,
        membership: &str,
        inviter: Option<&str>,
    ) -> Result<SpaceMember, sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query_as!(
            SpaceMember,
            r"
            INSERT INTO space_members (space_id, user_id, membership, joined_ts, inviter)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (space_id, user_id) DO UPDATE SET
                membership = EXCLUDED.membership,
                joined_ts = EXCLUDED.joined_ts,
                inviter = EXCLUDED.inviter,
                left_ts = NULL,
                updated_ts = $4
            RETURNING space_id, user_id, membership, joined_ts, updated_ts, left_ts, inviter
            ",
            space_id,
            user_id,
            membership,
            now,
            inviter,
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`remove_space_member`].
    pub async fn remove_space_member(&self, space_id: &str, user_id: &str) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query!(
            r"UPDATE space_members SET membership = 'leave', left_ts = $3, updated_ts = $3 WHERE space_id = $1 AND user_id = $2",
            space_id,
            user_id,
            now
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`get_space_members`].
    pub async fn get_space_members(&self, space_id: &str) -> Result<Vec<SpaceMember>, sqlx::Error> {
        sqlx::query_as!(
            SpaceMember,
            r"SELECT space_id, user_id, membership, joined_ts, updated_ts, left_ts, inviter FROM space_members WHERE space_id = $1 AND membership = 'join'",
            space_id,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`get_space_member`].
    pub async fn get_space_member(&self, space_id: &str, user_id: &str) -> Result<Option<SpaceMember>, sqlx::Error> {
        sqlx::query_as!(
            SpaceMember,
            r"SELECT space_id, user_id, membership, joined_ts, updated_ts, left_ts, inviter FROM space_members WHERE space_id = $1 AND user_id = $2",
            space_id,
            user_id,
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`get_user_spaces`].
    pub async fn get_user_spaces(&self, user_id: &str) -> Result<Vec<Space>, sqlx::Error> {
        sqlx::query_as!(
            Space,
            r#"
            SELECT s.space_id, s.room_id AS "room_id!", s.name, s.topic, s.avatar_url, s.creator, s.join_rule AS "join_rule!", s.visibility, s.created_ts, s.updated_ts, s.is_public AS "is_public!", s.parent_space_id, s.room_type FROM spaces s
            JOIN space_members sm ON s.space_id = sm.space_id
            WHERE sm.user_id = $1 AND sm.membership = 'join'
            ORDER BY s.created_ts DESC
            "#,
            user_id,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`get_public_spaces`].
    pub async fn get_public_spaces(
        &self,
        limit: i64,
        cursor_created_ts: Option<i64>,
        cursor_space_id: Option<&str>,
    ) -> Result<Vec<Space>, sqlx::Error> {
        sqlx::query_as!(
            Space,
            r#"SELECT space_id, room_id AS "room_id!", name, topic, avatar_url, creator, join_rule AS "join_rule!", visibility, created_ts, updated_ts, is_public AS "is_public!", parent_space_id, room_type
            FROM spaces
            WHERE is_public = TRUE
              AND (($2::BIGINT IS NULL AND $3::TEXT IS NULL)
                OR created_ts < $2
                OR (created_ts = $2 AND space_id < $3))
            ORDER BY created_ts DESC, space_id DESC
            LIMIT $1"#,
            limit,
            cursor_created_ts,
            cursor_space_id,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`get_space_hierarchy`].
    pub async fn get_space_hierarchy(&self, space_id: &str, _max_depth: i32) -> Result<SpaceHierarchy, sqlx::Error> {
        let space = self.get_space(space_id).await?.ok_or_else(|| sqlx::Error::RowNotFound)?;

        let children = self.get_space_children(space_id).await?;
        let members = self.get_space_members(space_id).await?;

        Ok(SpaceHierarchy { space, children, members })
    }

    /// See [`get_space_summary`].
    pub async fn get_space_summary(&self, space_id: &str) -> Result<Option<SpaceSummary>, sqlx::Error> {
        sqlx::query_as!(
            SpaceSummary,
            r#"SELECT id, space_id, summary AS "summary!", children_count, member_count, updated_ts FROM space_summaries WHERE space_id = $1"#,
            space_id,
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`update_space_summary`].
    pub async fn update_space_summary(&self, space_id: &str) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        let children_count: i64 =
            sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!" FROM space_children WHERE space_id = $1"#, space_id,)
                .fetch_one(&*self.pool)
                .await?;

        let member_count: i64 = sqlx::query_scalar!(
            r#"SELECT COUNT(*) AS "count!" FROM space_members WHERE space_id = $1 AND membership = 'join'"#,
            space_id,
        )
        .fetch_one(&*self.pool)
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
        .execute(&*self.pool)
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
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`get_space_events`].
    pub async fn get_space_events(
        &self,
        space_id: &str,
        event_type: Option<&str>,
        limit: i64,
    ) -> Result<Vec<SpaceEvent>, sqlx::Error> {
        match event_type {
            Some(et) => {
                sqlx::query_as!(
                    SpaceEvent,
                    r"SELECT event_id, space_id, event_type, sender, content, state_key, origin_server_ts, processed_ts FROM space_events WHERE space_id = $1 AND event_type = $2 ORDER BY origin_server_ts DESC LIMIT $3",
                    space_id,
                    et,
                    limit,
                )
                .fetch_all(&*self.pool)
                .await
            }
            None => {
                sqlx::query_as!(
                    SpaceEvent,
                    r"SELECT event_id, space_id, event_type, sender, content, state_key, origin_server_ts, processed_ts FROM space_events WHERE space_id = $1 ORDER BY origin_server_ts DESC LIMIT $2",
                    space_id,
                    limit,
                )
                .fetch_all(&*self.pool)
                .await
            }
        }
    }

    /// See [`search_spaces`].
    pub async fn search_spaces(
        &self,
        query: &str,
        limit: i64,
        user_id: Option<&str>,
    ) -> Result<Vec<Space>, sqlx::Error> {
        let normalized = query.trim();
        if normalized.is_empty() {
            return Ok(Vec::new());
        }

        let escaped = escape_like_pattern(normalized);
        let exact_pattern = escaped.clone();
        let prefix_pattern = format!("{escaped}%");
        let contains_pattern = format!("%{escaped}%");

        match user_id {
            Some(uid) => {
                let name_rank = TrigramRanking::new("s.name", "spaces s");
                let topic_rank = TrigramRanking::new("s.topic", "spaces s");

                let sql = format!(
                    r"
                    WITH visible_spaces AS (
                        SELECT DISTINCT s.space_id
                        FROM spaces s
                        LEFT JOIN space_members sm
                            ON sm.space_id = s.space_id AND sm.user_id = $5 AND sm.membership = 'join'
                        WHERE s.is_public = TRUE OR s.creator = $5 OR sm.user_id IS NOT NULL
                    ),
                    candidate_matches AS (
                        SELECT
                            space_id,
                            MIN(match_priority) AS match_priority,
                            MAX(match_similarity) AS match_similarity
                        FROM (
                            SELECT s.space_id,
                                {},
                                COALESCE({}, 0.0) AS match_similarity
                            FROM spaces s
                            JOIN visible_spaces vs ON vs.space_id = s.space_id
                            WHERE s.name IS NOT NULL
                              AND ({})

                            UNION ALL

                            SELECT s.space_id,
                                {},
                                COALESCE({}, 0.0) AS match_similarity
                            FROM spaces s
                            JOIN visible_spaces vs ON vs.space_id = s.space_id
                            WHERE s.topic IS NOT NULL
                              AND ({})
                        ) AS matches
                        GROUP BY space_id
                    )
                    SELECT
                        s.space_id,
                        s.room_id,
                        s.name,
                        s.topic,
                        s.avatar_url,
                        s.creator,
                        s.join_rule,
                        s.visibility,
                        s.created_ts,
                        s.updated_ts,
                        s.is_public,
                        s.parent_space_id,
                        s.room_type
                    FROM candidate_matches cm
                    JOIN spaces s ON s.space_id = cm.space_id
                    ORDER BY
                        cm.match_priority ASC,
                        cm.match_similarity DESC,
                        s.created_ts DESC
                    LIMIT $6
                    ",
                    name_rank.match_priority_case(),
                    name_rank.similarity_expr(),
                    name_rank.where_clause(),
                    topic_rank.match_priority_case(),
                    topic_rank.similarity_expr(),
                    topic_rank.where_clause(),
                );

                sqlx::query_as::<_, Space>(&sql)
                    .bind(&exact_pattern)
                    .bind(&prefix_pattern)
                    .bind(&contains_pattern)
                    .bind(normalized)
                    .bind(uid)
                    .bind(limit)
                    .fetch_all(&*self.pool)
                    .await
            }
            None => {
                let name_rank = TrigramRanking::new("name", "spaces");
                let topic_rank = TrigramRanking::new("topic", "spaces");

                let sql = format!(
                    r"
                    WITH candidate_matches AS (
                        SELECT
                            space_id,
                            MIN(match_priority) AS match_priority,
                            MAX(match_similarity) AS match_similarity
                        FROM (
                            {}
                            UNION ALL
                            {}
                        ) AS matches
                        GROUP BY space_id
                    )
                    SELECT
                        s.space_id,
                        s.room_id,
                        s.name,
                        s.topic,
                        s.avatar_url,
                        s.creator,
                        s.join_rule,
                        s.visibility,
                        s.created_ts,
                        s.updated_ts,
                        s.is_public,
                        s.parent_space_id,
                        s.room_type
                    FROM candidate_matches cm
                    JOIN spaces s ON s.space_id = cm.space_id
                    ORDER BY
                        cm.match_priority ASC,
                        cm.match_similarity DESC,
                        s.created_ts DESC
                    LIMIT $5
                    ",
                    name_rank.column_match_subquery("space_id", Some("is_public = TRUE"), true),
                    topic_rank.column_match_subquery("space_id", Some("is_public = TRUE"), true),
                );

                sqlx::query_as::<_, Space>(&sql)
                    .bind(&exact_pattern)
                    .bind(&prefix_pattern)
                    .bind(&contains_pattern)
                    .bind(normalized)
                    .bind(limit)
                    .fetch_all(&*self.pool)
                    .await
            }
        }
    }

    /// See [`is_space_member`].
    pub async fn is_space_member(&self, space_id: &str, user_id: &str) -> Result<bool, sqlx::Error> {
        let count: i64 = sqlx::query_scalar!(
            r#"SELECT COUNT(*) AS "count!" FROM space_members WHERE space_id = $1 AND user_id = $2 AND membership = 'join'"#,
            space_id,
            user_id,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(count > 0)
    }

    /// See [`get_space_statistics`].
    pub async fn get_space_statistics(&self, limit: i64) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        sqlx::query!(
            r#"SELECT space_id, name, is_public, child_room_count AS "child_room_count!", member_count AS "member_count!", created_ts, updated_ts FROM space_statistics ORDER BY space_statistics.member_count DESC LIMIT $1"#,
            limit,
        )
        .fetch_all(&*self.pool)
        .await
        .map(
            |rows| {
                rows.into_iter()
                    .map(|row| {
                        serde_json::json!({
                            "space_id": row.space_id,
                            "name": row.name,
                            "is_public": row.is_public,
                            "child_room_count": row.child_room_count,
                            "member_count": row.member_count,
                            "created_ts": row.created_ts,
                            "updated_ts": row.updated_ts,
                        })
                    })
                    .collect()
            },
        )
    }

    /// See [`get_recursive_hierarchy`].
    pub async fn get_recursive_hierarchy(
        &self,
        space_id: &str,
        max_depth: i32,
        suggested_only: bool,
    ) -> Result<Vec<SpaceChildInfo>, sqlx::Error> {
        let mut all_children = Vec::new();
        let mut visited = std::collections::HashSet::new();
        self.collect_hierarchy_recursive(space_id, 0, max_depth, suggested_only, &mut all_children, &mut visited)
            .await?;
        Ok(all_children)
    }

    async fn collect_hierarchy_recursive(
        &self,
        space_id: &str,
        current_depth: i32,
        max_depth: i32,
        suggested_only: bool,
        all_children: &mut Vec<SpaceChildInfo>,
        visited: &mut std::collections::HashSet<String>,
    ) -> Result<(), sqlx::Error> {
        if current_depth >= max_depth || visited.contains(space_id) {
            return Ok(());
        }
        visited.insert(space_id.to_string());

        let children = if suggested_only {
            // D-09: `via_servers` is JSONB, so decoding it straight into `Vec<String>` fails
            // with `ColumnDecode` as soon as a row actually comes back (the old fixture had
            // `is_suggested = TRUE` on zero rows, which is why it never fired). Every other
            // projection in this file already expands the array with
            // `ARRAY(SELECT jsonb_array_elements_text(via_servers))`.
            sqlx::query_as!(
                SpaceChild,
                r#"
                SELECT
                    id,
                    space_id,
                    room_id,
                    sender,
                    is_suggested AS "is_suggested!",
                    ARRAY(SELECT jsonb_array_elements_text(via_servers)) AS "via_servers!: Vec<String>",
                    added_ts,
                    NULL::TEXT as "order",
                    NULL::BOOLEAN as suggested,
                    NULL::TEXT as added_by,
                    NULL::BIGINT as removed_ts
                FROM space_children
                WHERE space_id = $1 AND is_suggested = TRUE
                ORDER BY added_ts
                "#,
                space_id,
            )
            .fetch_all(&*self.pool)
            .await?
        } else {
            self.get_space_children(space_id).await?
        };

        let child_room_ids: Vec<String> = children.iter().map(|c| c.room_id.clone()).collect();
        let spaces_map = self.get_spaces_by_rooms_batch(&child_room_ids).await?;

        for child in children {
            let child_space = spaces_map.get(&child.room_id);
            let is_space = child_space.is_some();

            all_children.push(SpaceChildInfo {
                space_id: child.space_id.clone(),
                room_id: child.room_id.clone(),
                via_servers: child.via_servers.clone(),
                is_suggested: child.is_suggested,
                is_space,
                depth: current_depth,
            });

            if is_space {
                if let Some(child_space) = child_space {
                    Box::pin(self.collect_hierarchy_recursive(
                        &child_space.space_id.clone(),
                        current_depth + 1,
                        max_depth,
                        suggested_only,
                        all_children,
                        visited,
                    ))
                    .await?;
                }
            }
        }

        Ok(())
    }

    /// Which of `room_ids` is `user_id` allowed to see?
    ///
    /// MSC2946/space hierarchy must not leak rooms the caller cannot see. A room
    /// is visible when any of these holds:
    ///
    /// * the user is joined/invited (`room_memberships`), or
    /// * the room is public (`rooms.is_public`), or
    /// * its history is `world_readable`, or
    /// * for child spaces, the space is public or the user is a joined member.
    ///
    /// `user_id == None` (anonymous caller) only matches the public/world-readable
    /// branches. Unknown room IDs stay invisible (fail-closed).
    pub async fn filter_visible_rooms(
        &self,
        room_ids: &[String],
        user_id: Option<&str>,
    ) -> Result<std::collections::HashSet<String>, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(std::collections::HashSet::new());
        }

        let rows = sqlx::query_as::<_, (String,)>(
            r#"
            SELECT c.room_id
            FROM unnest($1::text[]) AS c(room_id)
            WHERE
                EXISTS (
                    SELECT 1 FROM spaces s
                    WHERE (s.space_id = c.room_id OR s.room_id = c.room_id)
                      AND (
                          COALESCE(s.is_public, FALSE)
                          OR EXISTS (
                              SELECT 1 FROM space_members sm
                              WHERE sm.space_id = s.space_id
                                AND sm.user_id = $2
                                AND sm.membership = 'join'
                          )
                      )
                )
                OR EXISTS (
                    SELECT 1 FROM rooms r
                    WHERE r.room_id = c.room_id
                      AND (
                          COALESCE(r.is_public, FALSE)
                          OR r.history_visibility = 'world_readable'
                          OR EXISTS (
                              SELECT 1 FROM room_memberships rm
                              WHERE rm.room_id = r.room_id
                                AND rm.user_id = $2
                                AND rm.membership IN ('join', 'invite')
                          )
                      )
                )
            "#,
        )
        .bind(room_ids)
        .bind(user_id)
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(|(room_id,)| room_id).collect())
    }

    /// See [`get_space_hierarchy_paginated`].
    pub async fn get_space_hierarchy_paginated(
        &self,
        space_id: &str,
        max_depth: i32,
        suggested_only: bool,
        limit: Option<i32>,
        from: Option<&str>,
        viewer: Option<&str>,
    ) -> Result<SpaceHierarchyResponse, sqlx::Error> {
        let limit = limit.unwrap_or(100);
        let mut all_children = self.get_recursive_hierarchy(space_id, max_depth, suggested_only).await?;

        // Filter before pagination: filtering a page after the fact would return
        // short/empty pages and a `next_batch` that points into hidden rooms.
        let room_ids: Vec<String> = all_children.iter().map(|c| c.room_id.clone()).collect();
        let visible = self.filter_visible_rooms(&room_ids, viewer).await?;
        all_children.retain(|child| visible.contains(&child.room_id));

        let start_index = if let Some(from_token) = from {
            all_children.iter().position(|c| c.room_id == from_token).unwrap_or(0)
        } else {
            0
        };

        let end_index = std::cmp::min(start_index + limit as usize, all_children.len());
        let paginated_children: Vec<SpaceChildInfo> = all_children[start_index..end_index].to_vec();

        let mut rooms = Vec::new();
        for child in paginated_children {
            if let Some(room) = self.build_hierarchy_room(&child).await? {
                rooms.push(room);
            }
        }

        let next_batch =
            if end_index < all_children.len() { all_children.get(end_index).map(|c| c.room_id.clone()) } else { None };

        Ok(SpaceHierarchyResponse { rooms, next_batch })
    }

    async fn build_hierarchy_room(&self, child: &SpaceChildInfo) -> Result<Option<SpaceHierarchyRoom>, sqlx::Error> {
        let children_state = self.get_children_state_events(&child.room_id).await?;

        let room = if child.is_space {
            if let Some(space) = self.get_space_by_room(&child.room_id).await? {
                let join_rule = space.join_rule.clone();
                let visibility = space.visibility.clone();
                let guest_can_join = join_rule == "public";
                Some(SpaceHierarchyRoom {
                    room_id: child.room_id.clone(),
                    name: space.name,
                    topic: space.topic,
                    avatar_url: space.avatar_url,
                    join_rule,
                    world_readable: visibility.as_deref() == Some("public"),
                    guest_can_join,
                    num_joined_members: self.get_space_member_count(&space.space_id).await?,
                    room_type: Some("m.space".to_string()),
                    children_state,
                })
            } else {
                None
            }
        } else {
            Some(SpaceHierarchyRoom {
                room_id: child.room_id.clone(),
                name: None,
                topic: None,
                avatar_url: None,
                join_rule: "invite".to_string(),
                world_readable: false,
                guest_can_join: false,
                num_joined_members: 0,
                room_type: None,
                children_state,
            })
        };

        Ok(room)
    }

    async fn get_children_state_events(&self, room_id: &str) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        let children = if let Some(space) = self.get_space_by_room(room_id).await? {
            self.get_space_children(&space.space_id).await?
        } else {
            Vec::new()
        };

        Ok(children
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
            .collect())
    }

    async fn get_space_member_count(&self, space_id: &str) -> Result<i64, sqlx::Error> {
        let count: i64 = sqlx::query_scalar!(
            r#"SELECT COUNT(*) AS "count!" FROM space_members WHERE space_id = $1 AND membership = 'join'"#,
            space_id,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(count)
    }

    /// See [`check_user_can_see_space`].
    pub async fn check_user_can_see_space(&self, space_id: &str, user_id: &str) -> Result<bool, sqlx::Error> {
        let space = self.get_space(space_id).await?;

        match space {
            Some(space) if space.is_public => Ok(true),
            Some(space) => {
                let is_member = self.is_space_member(&space.space_id, user_id).await?;
                Ok(is_member)
            }
            None => Ok(false),
        }
    }

    /// See [`get_space_visibility_batch`].
    ///
    /// Batch variant of [`check_user_can_see_space`]: one query resolves the
    /// public flag and the caller's membership for many spaces at once. Spaces
    /// that no longer exist are absent from the map, so callers that need the
    /// existence check get it for free.
    pub async fn get_space_visibility_batch(
        &self,
        space_ids: &[String],
        user_id: Option<&str>,
    ) -> Result<HashMap<String, bool>, sqlx::Error> {
        if space_ids.is_empty() {
            return Ok(HashMap::new());
        }

        let rows: Vec<(String, bool, bool)> = sqlx::query_as(
            r#"
            SELECT
                s.space_id,
                s.is_public,
                EXISTS (
                    SELECT 1 FROM space_members sm
                    WHERE sm.space_id = s.space_id AND sm.user_id = $2 AND sm.membership = 'join'
                ) AS is_member
            FROM spaces s
            WHERE s.space_id = ANY($1)
            "#,
        )
        .bind(space_ids)
        .bind(user_id)
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(|(space_id, is_public, is_member)| (space_id, is_public || is_member)).collect())
    }

    /// See [`get_parent_spaces`].
    pub async fn get_parent_spaces(&self, room_id: &str) -> Result<Vec<Space>, sqlx::Error> {
        // Each `space_children` row links the *parent* space (`space_id`) to the
        // queried room (`room_id`), so the parent is looked up by `space_id` —
        // matching on `room_id` returns the child, never the parent.
        let children = self.get_child_spaces(room_id).await?;

        let mut parent_spaces = Vec::new();
        for child in children {
            if let Some(space) = self.get_space(&child.space_id).await? {
                parent_spaces.push(space);
            }
        }

        Ok(parent_spaces)
    }

    /// See [`get_space_tree_path`].
    pub async fn get_space_tree_path(&self, space_id: &str) -> Result<Vec<Space>, sqlx::Error> {
        let mut path = Vec::new();
        let mut current_id = Some(space_id.to_string());

        while let Some(id) = current_id {
            if let Some(space) = self.get_space(&id).await? {
                current_id = space.parent_space_id.clone();
                path.push(space);
            } else {
                break;
            }
        }

        path.reverse();
        Ok(path)
    }

    /// See [`resolve_space_id`].
    pub async fn resolve_space_id(&self, identifier: &str) -> Result<Option<String>, sqlx::Error> {
        let result: Option<String> = sqlx::query_scalar!(
            r"SELECT space_id FROM spaces WHERE space_id = $1 OR room_id = $1 ORDER BY CASE WHEN space_id = $1 THEN 0 ELSE 1 END LIMIT 1",
            identifier,
        )
        .fetch_optional(&*self.pool)
        .await?;
        Ok(result)
    }

    /// See [`get_all_spaces_for_admin`].
    ///
    /// Keyset pagination on `(created_ts, space_id)`; `limit + 1` rows are fetched so
    /// `next_batch` is only returned when another page provably exists.
    pub async fn get_all_spaces_for_admin(
        &self,
        limit: i64,
        cursor: Option<(i64, String)>,
    ) -> Result<(Vec<Space>, Option<String>), sqlx::Error> {
        let cursor_ts = cursor.as_ref().map(|(ts, _)| *ts);
        let cursor_space_id = cursor.as_ref().map(|(_, space_id)| space_id.as_str());

        let mut rows = sqlx::query_as::<_, Space>(
            r#"SELECT space_id, room_id, name, topic, avatar_url, creator, join_rule, visibility, created_ts, updated_ts, is_public, parent_space_id, room_type FROM spaces WHERE ($1::BIGINT IS NULL OR created_ts < $1 OR (created_ts = $1 AND space_id < $2)) ORDER BY created_ts DESC, space_id DESC LIMIT $3"#,
        )
        .bind(cursor_ts)
        .bind(cursor_space_id)
        .bind(limit + 1)
        .fetch_all(&*self.pool)
        .await?;

        let has_more = rows.len() as i64 > limit;
        if has_more {
            rows.pop();
        }
        let next_batch =
            if has_more { rows.last().map(|space| format!("{}|{}", space.created_ts, space.space_id)) } else { None };

        Ok((rows, next_batch))
    }

    /// See [`get_space_by_identifier`].
    pub async fn get_space_by_identifier(&self, identifier: &str) -> Result<Option<Space>, sqlx::Error> {
        sqlx::query_as!(
            Space,
            r#"SELECT space_id, room_id AS "room_id!", name, topic, avatar_url, creator, join_rule AS "join_rule!", visibility, created_ts, updated_ts, is_public AS "is_public!", parent_space_id, room_type FROM spaces WHERE space_id = $1 OR room_id = $1 ORDER BY CASE WHEN space_id = $1 THEN 0 ELSE 1 END LIMIT 1"#,
            identifier,
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`get_space_user_ids`].
    ///
    /// Keyset pagination on `user_id`; `limit + 1` rows are fetched to prove a next page.
    pub async fn get_space_user_ids(
        &self,
        space_id: &str,
        limit: i64,
        after_user_id: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), sqlx::Error> {
        let mut rows: Vec<String> = sqlx::query_scalar(
            r"SELECT user_id FROM space_members WHERE space_id = $1 AND membership = 'join' AND ($2::TEXT IS NULL OR user_id > $2) ORDER BY user_id ASC LIMIT $3",
        )
        .bind(space_id)
        .bind(after_user_id)
        .bind(limit + 1)
        .fetch_all(&*self.pool)
        .await?;

        let has_more = rows.len() as i64 > limit;
        if has_more {
            rows.pop();
        }
        let next_batch = if has_more { rows.last().cloned() } else { None };

        Ok((rows, next_batch))
    }

    /// See [`get_space_room_ids`].
    ///
    /// Keyset pagination on `room_id`; `limit + 1` rows are fetched to prove a next page.
    pub async fn get_space_room_ids(
        &self,
        space_id: &str,
        limit: i64,
        after_room_id: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), sqlx::Error> {
        let mut rows: Vec<String> = sqlx::query_scalar(
            r"SELECT room_id FROM space_children WHERE space_id = $1 AND ($2::TEXT IS NULL OR room_id > $2) ORDER BY room_id ASC LIMIT $3",
        )
        .bind(space_id)
        .bind(after_room_id)
        .bind(limit + 1)
        .fetch_all(&*self.pool)
        .await?;

        let has_more = rows.len() as i64 > limit;
        if has_more {
            rows.pop();
        }
        let next_batch = if has_more { rows.last().cloned() } else { None };

        Ok((rows, next_batch))
    }

    /// See [`get_space_member_and_child_count`].
    pub async fn get_space_member_and_child_count(&self, space_id: &str) -> Result<(i64, i64), sqlx::Error> {
        let member_count: i64 = sqlx::query_scalar!(
            r#"SELECT COUNT(*) AS "count!" FROM space_members WHERE space_id = $1 AND membership = 'join'"#,
            space_id,
        )
        .fetch_one(&*self.pool)
        .await?;

        let child_count: i64 =
            sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!" FROM space_children WHERE space_id = $1"#, space_id,)
                .fetch_one(&*self.pool)
                .await?;

        Ok((member_count, child_count))
    }

    /// See [`delete_space_returning_count`].
    pub async fn delete_space_returning_count(&self, space_id: &str) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(r"DELETE FROM spaces WHERE space_id = $1", space_id).execute(&*self.pool).await?;
        Ok(result.rows_affected())
    }

    /// See [`get_space_children_paginated`].
    pub async fn get_space_children_paginated(
        &self,
        space_id: &str,
        limit: i64,
        from_added_ts: Option<i64>,
        from_id: Option<i64>,
    ) -> Result<Vec<SpaceChild>, sqlx::Error> {
        if let (Some(ts), Some(id)) = (from_added_ts, from_id) {
            sqlx::query_as!(
                SpaceChild,
                r#"
                SELECT
                    id,
                    space_id,
                    room_id,
                    sender,
                    is_suggested AS "is_suggested!",
                    COALESCE(ARRAY(SELECT jsonb_array_elements_text(via_servers)), '{}') AS "via_servers!",
                    added_ts,
                    NULL::TEXT AS "order",
                    NULL::BOOLEAN AS suggested,
                    NULL::TEXT AS added_by,
                    NULL::BIGINT AS removed_ts
                FROM space_children
                WHERE space_id = $1 AND (added_ts > $2 OR (added_ts = $2 AND id > $3))
                ORDER BY added_ts ASC, id ASC
                LIMIT $4
                "#,
                space_id,
                ts,
                id,
                limit,
            )
            .fetch_all(&*self.pool)
            .await
        } else {
            sqlx::query_as!(
                SpaceChild,
                r#"
                SELECT
                    id,
                    space_id,
                    room_id,
                    sender,
                    is_suggested AS "is_suggested!",
                    COALESCE(ARRAY(SELECT jsonb_array_elements_text(via_servers)), '{}') AS "via_servers!",
                    added_ts,
                    NULL::TEXT AS "order",
                    NULL::BOOLEAN AS suggested,
                    NULL::TEXT AS added_by,
                    NULL::BIGINT AS removed_ts
                FROM space_children
                WHERE space_id = $1
                ORDER BY added_ts ASC, id ASC
                LIMIT $2
                "#,
                space_id,
                limit,
            )
            .fetch_all(&*self.pool)
            .await
        }
    }

    /// See [`get_space_members_paginated`].
    pub async fn get_space_members_paginated(
        &self,
        space_id: &str,
        limit: i64,
        from_joined_ts: Option<i64>,
        from_user_id: Option<&str>,
    ) -> Result<Vec<SpaceMember>, sqlx::Error> {
        if let (Some(ts), Some(user_id)) = (from_joined_ts, from_user_id) {
            sqlx::query_as!(
                SpaceMember,
                r#"
                SELECT space_id, user_id, membership, joined_ts, updated_ts, left_ts, inviter
                FROM space_members
                WHERE space_id = $1 AND membership = 'join' AND (joined_ts > $2 OR (joined_ts = $2 AND user_id > $3))
                ORDER BY joined_ts ASC, user_id ASC
                LIMIT $4
                "#,
                space_id,
                ts,
                user_id,
                limit,
            )
            .fetch_all(&*self.pool)
            .await
        } else {
            sqlx::query_as!(
                SpaceMember,
                r#"
                SELECT space_id, user_id, membership, joined_ts, updated_ts, left_ts, inviter
                FROM space_members
                WHERE space_id = $1 AND membership = 'join'
                ORDER BY joined_ts ASC, user_id ASC
                LIMIT $2
                "#,
                space_id,
                limit,
            )
            .fetch_all(&*self.pool)
            .await
        }
    }
}
