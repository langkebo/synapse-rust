//! Space children and hierarchy operations.

use serde_json::json;
use synapse_common::ApiError;
use synapse_storage::space::*;
use tracing::{info, instrument, warn};

use super::SpaceService;

mod repoint;

impl SpaceService {
    /// See [`add_child`].
    #[instrument(skip(self, request))]
    pub async fn add_child(&self, mut request: AddChildRequest) -> Result<SpaceChild, ApiError> {
        info!(
            space_id = %request.space_id,
            room_id = %request.room_id,
            sender = %request.sender,
            "Adding child to space"
        );

        // Matrix requires a non-empty `via` for a child link; fall back to this
        // server so the state event is never written as a removal marker.
        let via_servers: Vec<String> =
            request.via_servers.into_iter().filter(|server| !server.trim().is_empty()).collect();
        request.via_servers = if via_servers.is_empty() { vec![self.server_name.clone()] } else { via_servers };

        let space = self.ensure_space_creator_access(&request.space_id, &request.sender).await?;

        let _room = self
            .room_storage
            .get_room(&request.room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room", e))?
            .ok_or_else(|| ApiError::not_found("Room not found"))?;

        let mut tx = self
            .space_storage
            .begin()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to start space child transaction", e))?;

        let child = self
            .space_storage
            .add_child_tx(&mut tx, request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to add child", e))?;

        self.space_storage.update_space_summary_tx(&mut tx, &child.space_id).await.map_err(|e| {
            warn!(error = %e, space_id = %child.space_id, room_id = %child.room_id, "Failed to update space summary");
            ApiError::internal_with_cause("Failed to update space summary", e)
        })?;

        // K-44: the authoritative child link is an `m.space.child` state event
        // in the space's real room; the `space_children` row is only an index.
        let state_content = json!({
            "via": child.via_servers,
            "suggested": child.is_suggested,
        });
        let state_event = self
            .write_space_child_state_event(&space.room_id, &child.room_id, &child.sender, state_content, &mut tx)
            .await?;
        self.project_space_child_state_event(&mut tx, &space.room_id, &child.room_id, &state_event).await?;

        let event_id = format!("${}:{}", uuid::Uuid::new_v4(), self.server_name);
        let content = json!({
            "room_id": child.room_id,
            "via": child.via_servers,
            "suggested": child.is_suggested,
        });
        self.space_storage
            .add_space_event_tx(
                &mut tx,
                &event_id,
                &child.space_id,
                "m.space.child",
                &child.sender,
                content,
                Some(&child.room_id),
            )
            .await
            .map_err(|e| {
                warn!(
                    error = %e,
                    space_id = %child.space_id,
                    room_id = %child.room_id,
                    sender = %child.sender,
                    event_id = %event_id,
                    "Failed to add space child event"
                );
                ApiError::internal_with_cause("Failed to add space event", e)
            })?;

        tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit space child transaction", e))?;
        self.messaging
            .run_post_create_side_effects(&space.room_id, "m.space.child", Some(&child.room_id), &state_event, true)
            .await;

        info!(
            space_id = %child.space_id,
            room_id = %child.room_id,
            sender = %child.sender,
            "Added child to space"
        );
        Ok(child)
    }

    /// See [`remove_child`].
    #[instrument(skip(self))]
    pub async fn remove_child(&self, space_id: &str, room_id: &str, user_id: &str) -> Result<(), ApiError> {
        info!(space_id = %space_id, room_id = %room_id, user_id = %user_id, "Removing child from space");

        let space = self.ensure_space_creator_access(space_id, user_id).await?;
        let mut tx = self
            .space_storage
            .begin()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to start space child transaction", e))?;

        self.space_storage
            .remove_child_tx(&mut tx, space_id, room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to remove child", e))?;

        self.space_storage.update_space_summary_tx(&mut tx, space_id).await.map_err(|e| {
            warn!(error = %e, space_id = %space_id, room_id = %room_id, user_id = %user_id, "Failed to update space summary");
            ApiError::internal_with_cause("Failed to update space summary", e)
        })?;

        // K-44: per the spec a child is removed by sending empty content under
        // the child's state key in the space's real room.
        let state_event =
            self.write_space_child_state_event(&space.room_id, room_id, user_id, json!({}), &mut tx).await?;
        self.project_space_child_state_event(&mut tx, &space.room_id, room_id, &state_event).await?;

        let event_id = format!("${}:{}", uuid::Uuid::new_v4(), self.server_name);
        let content = json!({
            "room_id": room_id,
        });
        self.space_storage
            .add_space_event_tx(&mut tx, &event_id, space_id, "m.space.child", user_id, content, Some(room_id))
            .await
            .map_err(|e| {
                warn!(
                    error = %e,
                    space_id = %space_id,
                    room_id = %room_id,
                    user_id = %user_id,
                    event_id = %event_id,
                    "Failed to add space child removal event"
                );
                ApiError::internal_with_cause("Failed to add space event", e)
            })?;

        tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit space child transaction", e))?;
        self.messaging
            .run_post_create_side_effects(&space.room_id, "m.space.child", Some(room_id), &state_event, true)
            .await;

        info!(space_id = %space_id, room_id = %room_id, user_id = %user_id, "Removed child from space");
        Ok(())
    }

    /// Write an `m.space.child` state event into the space's real room inside
    /// `tx`.
    ///
    /// `state_key` is the child room ID; adding a child sends `{"via": [...],
    /// "suggested": bool}` and removing it sends `{}` (Matrix spec I-1).
    async fn write_space_child_state_event(
        &self,
        space_room_id: &str,
        child_room_id: &str,
        sender: &str,
        content: serde_json::Value,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<synapse_storage::RoomEvent, ApiError> {
        let params = synapse_storage::CreateEventParams {
            event_id: synapse_common::crypto::generate_event_id(&self.server_name),
            room_id: space_room_id.to_string(),
            user_id: sender.to_string(),
            event_type: "m.space.child".to_string(),
            content,
            state_key: Some(child_room_id.to_string()),
            origin_server_ts: synapse_common::current_timestamp_millis(),
            redacts: None,
        };
        self.messaging
            .create_event(params, Some(tx))
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to write m.space.child state event", e))
    }

    async fn project_space_child_state_event(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        space_room_id: &str,
        child_room_id: &str,
        event: &synapse_storage::RoomEvent,
    ) -> Result<(), ApiError> {
        self.space_storage
            .project_space_child_event_tx(
                tx,
                space_room_id,
                child_room_id,
                &event.user_id,
                &event.content,
                event.origin_server_ts,
            )
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to project space child state event", e))
    }

    /// See [`get_space_children`].
    #[instrument(skip(self))]
    pub async fn get_space_children(&self, space_id: &str) -> Result<Vec<SpaceChild>, ApiError> {
        self.space_storage
            .get_space_children(space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space children", e))
    }

    /// See [`get_space_children_paginated`].
    #[instrument(skip(self))]
    pub async fn get_space_children_paginated(
        &self,
        space_id: &str,
        limit: i64,
        from_added_ts: Option<i64>,
        from_id: Option<i64>,
    ) -> Result<Vec<SpaceChild>, ApiError> {
        self.space_storage
            .get_space_children_paginated(space_id, limit, from_added_ts, from_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get paginated space children", e))
    }

    // ── Hierarchy ──

    /// See [`get_space_hierarchy`].
    #[instrument(skip(self))]
    pub async fn get_space_hierarchy(
        &self,
        space_id: &str,
        max_depth: i32,
        limit: i64,
    ) -> Result<SpaceHierarchy, ApiError> {
        self.space_storage.get_space_hierarchy(space_id, max_depth, limit).await.map_err(|e| {
            if matches!(e, sqlx::Error::RowNotFound) {
                ApiError::not_found("Space not found".to_string())
            } else {
                ApiError::internal_with_cause("Failed to get space hierarchy", e)
            }
        })
    }

    /// See [`build_hierarchy_rooms`].
    ///
    /// Two batch queries cover the whole child list: one for the child space
    /// rows and one for joined-member counts. Failures are propagated instead
    /// of silently degrading each child to an `m.room` placeholder.
    pub async fn build_hierarchy_rooms(
        &self,
        children: &[SpaceChild],
    ) -> Result<Vec<synapse_storage::space::SpaceHierarchyRoom>, ApiError> {
        use synapse_storage::space::SpaceHierarchyRoom;

        let room_ids: Vec<String> = children.iter().map(|child| child.room_id.clone()).collect();
        let spaces = self
            .space_storage
            .get_spaces_by_rooms_batch(&room_ids)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to batch-load space children", e))?;
        let joined_members = self
            .space_storage
            .get_joined_member_counts_batch(&room_ids)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to batch-count joined members", e))?;

        Ok(children
            .iter()
            .map(|child| {
                let num_joined_members = joined_members.get(&child.room_id).copied().unwrap_or(0);

                let (name, topic, avatar_url, join_rule, world_readable, guest_can_join, room_type) =
                    if let Some(space) = spaces.get(&child.room_id) {
                        let world_readable = space.visibility.as_deref() == Some("public");
                        let guest_can_join = space.join_rule == "public";
                        (
                            space.name.clone(),
                            space.topic.clone(),
                            space.avatar_url.clone(),
                            space.join_rule.clone(),
                            world_readable,
                            guest_can_join,
                            Some("m.space".to_string()),
                        )
                    } else {
                        (None, None, None, "invite".to_string(), false, false, Some("m.room".to_string()))
                    };

                SpaceHierarchyRoom {
                    room_id: child.room_id.clone(),
                    name,
                    topic,
                    avatar_url,
                    join_rule,
                    world_readable,
                    guest_can_join,
                    num_joined_members,
                    room_type,
                    children_state: vec![serde_json::json!({
                        "type": "m.space.child",
                        "state_key": &child.room_id,
                        "content": {
                            "via": &child.via_servers,
                            "suggested": child.is_suggested,
                        },
                        "sender": &child.sender,
                    })],
                }
            })
            .collect())
    }

    /// Filter space children down to the rooms `user_id` is allowed to see.
    ///
    /// The legacy hierarchy response used to echo every child row, so a
    /// non-member could enumerate private child rooms (IDs, order, suggested
    /// flags). Visibility is the same predicate the paginated v1 path applies.
    pub async fn filter_visible_children(
        &self,
        children: &[SpaceChild],
        user_id: Option<&str>,
    ) -> Result<Vec<SpaceChild>, ApiError> {
        let room_ids: Vec<String> = children.iter().map(|child| child.room_id.clone()).collect();
        let visible = self
            .space_storage
            .filter_visible_rooms(&room_ids, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to filter visible space children", e))?;

        Ok(children.iter().filter(|child| visible.contains(&child.room_id)).cloned().collect())
    }

    /// See [`get_space_hierarchy_v1`].
    #[instrument(skip(self))]
    pub async fn get_space_hierarchy_v1(
        &self,
        space_id: &str,
        max_depth: i32,
        suggested_only: bool,
        limit: Option<i32>,
        from: Option<&str>,
        user_id: Option<&str>,
    ) -> Result<synapse_storage::space::SpaceHierarchyResponse, ApiError> {
        info!(
            space_id = %space_id,
            max_depth,
            suggested_only,
            "Getting space hierarchy v1"
        );

        if let Some(uid) = user_id {
            let can_see = self
                .space_storage
                .check_user_can_see_space(space_id, uid)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to check space visibility", e))?;

            if !can_see {
                return Err(ApiError::forbidden("User cannot access this space"));
            }
        }

        self.space_storage
            .get_space_hierarchy_paginated(space_id, max_depth, suggested_only, limit, from, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space hierarchy", e))
    }

    /// See [`get_recursive_hierarchy`].
    #[instrument(skip(self))]
    pub async fn get_recursive_hierarchy(
        &self,
        space_id: &str,
        max_depth: i32,
        suggested_only: bool,
    ) -> Result<Vec<synapse_storage::space::SpaceChildInfo>, ApiError> {
        info!(
            space_id = %space_id,
            max_depth,
            suggested_only,
            "Getting recursive hierarchy"
        );

        self.space_storage
            .get_recursive_hierarchy(space_id, max_depth, suggested_only)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get recursive hierarchy", e))
    }

    /// See [`get_space_summary_with_children`].
    #[instrument(skip(self))]
    pub async fn get_space_summary_with_children(
        &self,
        space_id: &str,
        user_id: Option<&str>,
    ) -> Result<serde_json::Value, ApiError> {
        info!(space_id = %space_id, user_authenticated = user_id.is_some(), "Getting space summary with children");

        let space = self
            .space_storage
            .get_space(space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space", e))?
            .ok_or_else(|| ApiError::not_found("Space not found"))?;

        if let Some(uid) = user_id {
            let can_see = self
                .space_storage
                .check_user_can_see_space(space_id, uid)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to check space visibility", e))?;

            if !can_see {
                return Err(ApiError::forbidden("User cannot access this space"));
            }
        }

        let children = self
            .space_storage
            .get_space_children(space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space children", e))?;

        let members = self
            .space_storage
            .get_space_members(space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space members", e))?;

        let child_rooms = futures::future::join_all(children.iter().map(|child| async {
            if let Some(child_space) = self.space_storage.get_space_by_room(&child.room_id).await.ok().flatten() {
                Some(serde_json::json!({
                    "room_id": child.room_id,
                    "name": child_space.name,
                    "topic": child_space.topic,
                    "avatar_url": child_space.avatar_url,
                    "join_rule": child_space.join_rule,
                    "room_type": "m.space",
                    "via_servers": child.via_servers,
                    "suggested": child.is_suggested,
                }))
            } else {
                Some(serde_json::json!({
                    "room_id": child.room_id,
                    "room_type": "m.room",
                    "via_servers": child.via_servers,
                    "suggested": child.is_suggested,
                }))
            }
        }))
        .await;

        Ok(serde_json::json!({
            "room_id": space.space_id,
            "name": space.name,
            "topic": space.topic,
            "avatar_url": space.avatar_url,
            "join_rule": &space.join_rule,
            "world_readable": space.visibility.as_deref() == Some("public"),
            "guest_can_join": space.join_rule == "public",
            "room_type": "m.space",
            "num_joined_members": members.len(),
            "children": child_rooms.into_iter().flatten().collect::<Vec<_>>(),
            "children_state": children.iter().map(|child| {
                serde_json::json!({
                    "type": "m.space.child",
                    "state_key": &child.room_id,
                    "content": {
                        "via": &child.via_servers,
                        "suggested": child.is_suggested,
                    },
                    "sender": &child.sender,
                })
            }).collect::<Vec<_>>(),
        }))
    }
}
