//! Space children and hierarchy operations.

use serde_json::json;
use synapse_common::ApiError;
use synapse_storage::space::*;
use tracing::{info, instrument, warn};

use super::SpaceService;

impl SpaceService {
    /// See [`add_child`].
    #[instrument(skip(self, request))]
    pub async fn add_child(&self, request: AddChildRequest) -> Result<SpaceChild, ApiError> {
        info!(
            space_id = %request.space_id,
            room_id = %request.room_id,
            sender = %request.sender,
            "Adding child to space"
        );

        let space = self.ensure_space_creator_access(&request.space_id, &request.sender).await?;

        let _room = self
            .room_storage
            .get_room(&request.room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room", e))?
            .ok_or_else(|| ApiError::not_found("Room not found"))?;

        let child = self
            .space_storage
            .add_child(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to add child", e))?;

        self.space_storage.update_space_summary(&child.space_id).await.map_err(|e| {
            warn!(error = %e, space_id = %child.space_id, room_id = %child.room_id, "Failed to update space summary");
            ApiError::internal_with_cause("Failed to update space summary", e)
        })?;

        // K-44: the authoritative child link is an `m.space.child` state event
        // in the space's real room; the `space_children` row is only an index.
        let state_content = json!({
            "via": child.via_servers,
            "suggested": child.is_suggested,
        });
        self.write_space_child_state_event(&space.room_id, &child.room_id, &child.sender, state_content).await?;

        let event_id = format!("${}:{}", uuid::Uuid::new_v4(), self.server_name);
        let content = json!({
            "room_id": child.room_id,
            "via": child.via_servers,
            "suggested": child.is_suggested,
        });

        self.space_storage
            .add_space_event(&event_id, &child.space_id, "m.space.child", &child.sender, content, Some(&child.room_id))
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

        self.space_storage
            .remove_child(space_id, room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to remove child", e))?;

        self.space_storage.update_space_summary(space_id).await.map_err(|e| {
            warn!(error = %e, space_id = %space_id, room_id = %room_id, user_id = %user_id, "Failed to update space summary");
            ApiError::internal_with_cause("Failed to update space summary", e)
        })?;

        // K-44: per the spec a child is removed by sending empty content under
        // the child's state key in the space's real room.
        self.write_space_child_state_event(&space.room_id, room_id, user_id, json!({})).await?;

        let event_id = format!("${}:{}", uuid::Uuid::new_v4(), self.server_name);
        let content = json!({
            "room_id": room_id,
        });

        self.space_storage
            .add_space_event(&event_id, space_id, "m.space.child", user_id, content, Some(room_id))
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

        info!(space_id = %space_id, room_id = %room_id, user_id = %user_id, "Removed child from space");
        Ok(())
    }

    /// Write an `m.space.child` state event into the space's real room.
    ///
    /// `state_key` is the child room ID; adding a child sends `{"via": [...],
    /// "suggested": bool}` and removing it sends `{}` (Matrix spec I-1).
    async fn write_space_child_state_event(
        &self,
        space_room_id: &str,
        child_room_id: &str,
        sender: &str,
        content: serde_json::Value,
    ) -> Result<(), ApiError> {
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
            .create_event(params, None)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to write m.space.child state event", e))?;
        Ok(())
    }

    /// See [`get_space_children`].
    #[instrument(skip(self))]
    pub async fn get_space_children(&self, space_id: &str) -> Result<Vec<SpaceChild>, ApiError> {
        self.space_storage
            .get_space_children(space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space children", e))
    }

    /// BUS-10: after a room upgrade, re-point every parent space's
    /// `m.space.child` entry from the tombstoned room to its replacement.
    ///
    /// Parent spaces are discovered through their child rows, so a space that
    /// listed the old room gets the new room in the same slot. Best-effort per
    /// parent: the upgrade has already succeeded, so a parent the caller cannot
    /// write to (or a storage failure) is logged and skipped rather than
    /// failing the request. Returns the number of parents re-pointed.
    pub async fn repoint_child_references(&self, old_room_id: &str, new_room_id: &str, user_id: &str) -> usize {
        let parents = match self.space_storage.get_child_spaces(old_room_id).await {
            Ok(parents) => parents,
            Err(error) => {
                warn!(%old_room_id, %error, "Failed to list spaces containing the upgraded room");
                return 0;
            }
        };

        let mut repointed = 0;
        for parent in parents {
            let space = match self.ensure_space_creator_access(&parent.space_id, user_id).await {
                Ok(space) => space,
                Err(error) => {
                    warn!(
                        space_id = %parent.space_id,
                        %old_room_id,
                        %error,
                        "Skipping space child re-point: no write access to the parent space"
                    );
                    continue;
                }
            };

            // The replacement room lives on this server, so route through the
            // new room's own server rather than reusing the old `via` list
            // (which may only name servers that can reach the tombstoned room).
            let new_server =
                new_room_id.rsplit_once(':').map_or(self.server_name.as_str(), |(_, server)| server).to_string();

            let request = AddChildRequest {
                space_id: parent.space_id.clone(),
                room_id: new_room_id.to_string(),
                sender: user_id.to_string(),
                is_suggested: parent.is_suggested,
                via_servers: vec![new_server.clone()],
            };
            if let Err(error) = self.space_storage.add_child(request).await {
                warn!(
                    space_id = %parent.space_id,
                    %old_room_id,
                    %new_room_id,
                    %error,
                    "Failed to bind the replacement room as a space child"
                );
                continue;
            }
            if let Err(error) = self.space_storage.remove_child(&parent.space_id, old_room_id).await {
                warn!(
                    space_id = %parent.space_id,
                    %old_room_id,
                    %error,
                    "Failed to drop the stale space child row for the tombstoned room"
                );
            }
            if let Err(error) = self.space_storage.update_space_summary(&parent.space_id).await {
                warn!(space_id = %parent.space_id, %error, "Failed to update space summary after re-point");
            }

            let add_event_id = format!("${}:{}", uuid::Uuid::new_v4(), self.server_name);
            let add_content = json!({
                "room_id": new_room_id,
                "via": [new_server],
                "suggested": parent.is_suggested,
            });
            if let Err(error) = self
                .space_storage
                .add_space_event(
                    &add_event_id,
                    &parent.space_id,
                    "m.space.child",
                    user_id,
                    add_content,
                    Some(new_room_id),
                )
                .await
            {
                warn!(space_id = %parent.space_id, %new_room_id, %error, "Failed to add replacement space child event");
            }

            // K-44: mirror the re-point into the real room's state events so the
            // `/state`, `/sync`, and hierarchy views agree with the index.
            let state_add_content = json!({
                "via": [new_server],
                "suggested": parent.is_suggested,
            });
            if let Err(error) =
                self.write_space_child_state_event(&space.room_id, new_room_id, user_id, state_add_content).await
            {
                warn!(space_id = %space.room_id, %new_room_id, %error, "Failed to write replacement m.space.child state event");
            }

            // Per the spec a child is removed by sending empty content under the
            // old room's state key.
            let remove_event_id = format!("${}:{}", uuid::Uuid::new_v4(), self.server_name);
            if let Err(error) = self
                .space_storage
                .add_space_event(
                    &remove_event_id,
                    &parent.space_id,
                    "m.space.child",
                    user_id,
                    json!({}),
                    Some(old_room_id),
                )
                .await
            {
                warn!(space_id = %parent.space_id, %old_room_id, %error, "Failed to remove old space child event");
            }
            if let Err(error) =
                self.write_space_child_state_event(&space.room_id, old_room_id, user_id, json!({})).await
            {
                warn!(space_id = %space.room_id, %old_room_id, %error, "Failed to write old m.space.child removal state event");
            }

            repointed += 1;
        }

        repointed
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
