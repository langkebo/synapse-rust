//! Space service — core CRUD, state, and query operations.
//!
//! Domain-specific operations live in sibling modules:
//! - [`membership`] — invite, join, leave, member listing
//! - [`children`] — child management, hierarchy, summary-with-children

/// The `children` module.
pub mod children;
/// The `membership` module.
pub mod membership;

use serde_json::json;
use std::sync::Arc;
use synapse_common::ApiError;
use synapse_storage::space::*;
pub use synapse_storage::space::{
    AddChildRequest, CreateSpaceRequest, Space, SpaceChild, SpaceHierarchyRoom, SpaceMember, UpdateSpaceRequest,
};
use synapse_storage::RoomStoreApi;
use tracing::{error, info, instrument, warn};

/// The `SpaceService` struct.
pub struct SpaceService {
    pub(crate) space_storage: Arc<synapse_storage::space::SpaceStorage>,
    pub(crate) room_storage: Arc<dyn RoomStoreApi>,
    pub(crate) messaging: Arc<crate::room::MessagingService>,
    pub(crate) server_name: String,
}

impl SpaceService {
    /// See [`new`].
    pub fn new(
        space_storage: Arc<synapse_storage::space::SpaceStorage>,
        room_storage: Arc<dyn RoomStoreApi>,
        messaging: Arc<crate::room::MessagingService>,
        server_name: String,
    ) -> Self {
        Self { space_storage, room_storage, messaging, server_name }
    }

    // ── Core CRUD ──

    /// See [`create_space`].
    #[instrument(skip(self, request), fields(room_id = %request.room_id, creator = %request.creator))]
    pub async fn create_space(&self, mut request: CreateSpaceRequest) -> Result<Space, ApiError> {
        info!("Creating space");

        self.ensure_room_creator_access(&request.room_id, &request.creator).await?;

        // Matrix 房间的实际 m.room.join_rules 为权威来源：vendor spaces.join_rule 只是镜像，
        // 自动登记路径（createRoom 带 creation_content.type=m.space）不会传 join_rule，
        // 若沿用默认 invite，会出现 vendor=invite / 房间 state=public 的分裂。
        if let Some(room_join_rule) = self.resolve_room_join_rule(&request.room_id).await {
            request.join_rule = Some(room_join_rule);
        }

        let space = self.space_storage.create_space(request).await.map_err(|e| {
            error!(error = %e, "Failed to persist space to storage");
            ApiError::internal("Failed to create space")
        })?;

        let event_id = format!("${}:{}", uuid::Uuid::new_v4(), self.server_name);
        let content = json!({
            "type": "m.space",
            "room_id": space.space_id,
        });

        if let Err(e) = self
            .space_storage
            .add_space_event(&event_id, &space.space_id, "m.space.creation", &space.creator, content, None)
            .await
        {
            error!(error = %e, space_id = %space.space_id, "Failed to add space creation event");
            return Err(ApiError::internal("Failed to add space event"));
        }

        if let Err(e) = self.space_storage.update_space_summary(&space.space_id).await {
            warn!(error = %e, space_id = %space.space_id, "Failed to update space summary");
        }

        info!(space_id = %space.space_id, "Space created successfully");
        Ok(space)
    }

    /// See [`get_space`].
    #[instrument(skip(self), fields(space_id = %space_id))]
    pub async fn get_space(&self, space_id: &str) -> Result<Option<Space>, ApiError> {
        self.space_storage.get_space(space_id).await.map_err(|e| {
            error!(error = %e, "Failed to load space from storage");
            ApiError::internal("Failed to get space")
        })
    }

    /// See [`get_space_by_room`].
    #[instrument(skip(self), fields(room_id = %room_id))]
    pub async fn get_space_by_room(&self, room_id: &str) -> Result<Option<Space>, ApiError> {
        self.space_storage.get_space_by_room(room_id).await.map_err(|e| {
            error!(error = %e, "Failed to load space by room from storage");
            ApiError::internal("Failed to get space by room")
        })
    }

    /// See [`update_space`].
    #[instrument(skip(self, request), fields(space_id = %space_id, user_id = %user_id))]
    pub async fn update_space(
        &self,
        space_id: &str,
        request: &UpdateSpaceRequest,
        user_id: &str,
    ) -> Result<Space, ApiError> {
        info!("Updating space");

        let space = self.ensure_space_creator_access(space_id, user_id).await?;
        let mut request = request.clone();

        // join_rule 变更同步写入房间 m.room.join_rules 状态事件，保证 vendor 记录与
        // Matrix 房间状态一致（否则目录加入会被按旧 join_rule 错误拒绝）。
        // 未显式传 join_rule 时，用房间当前状态回填 vendor 镜像，修复历史记录漂移。
        let explicit_join_rule = request.join_rule.is_some();
        if !explicit_join_rule {
            request.join_rule = self.resolve_room_join_rule(&space.room_id).await;
        }
        if explicit_join_rule {
            if let Some(join_rule) = request.join_rule.as_deref() {
                let params = synapse_storage::CreateEventParams {
                    event_id: synapse_common::crypto::generate_event_id(&self.server_name),
                    room_id: space.room_id.clone(),
                    user_id: user_id.to_string(),
                    event_type: "m.room.join_rules".to_string(),
                    content: json!({ "join_rule": join_rule }),
                    state_key: Some(String::new()),
                    origin_server_ts: synapse_common::current_timestamp_millis(),
                    redacts: None,
                };
                let event =
                    self.messaging.create_event(params, None).await.map_err(|e| {
                        ApiError::internal_with_cause("Failed to write m.room.join_rules state event", e)
                    })?;
                self.messaging
                    .run_post_create_side_effects(&space.room_id, "m.room.join_rules", Some(""), &event, true)
                    .await;
            }
        }

        self.space_storage.update_space(space_id, &request).await.map_err(|e| {
            error!(error = %e, "Failed to update space in storage");
            ApiError::internal("Failed to update space")
        })
    }

    /// See [`delete_space`].
    #[instrument(skip(self))]
    pub async fn delete_space(&self, space_id: &str, user_id: &str) -> Result<(), ApiError> {
        info!(space_id = %space_id, user_id = %user_id, "Deleting space");

        let space = self
            .space_storage
            .get_space(space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space", e))?
            .ok_or_else(|| ApiError::not_found("Space not found"))?;

        if space.creator != user_id {
            return Err(ApiError::forbidden("Only the space creator can delete it"));
        }

        self.space_storage
            .delete_space(space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete space", e))?;

        info!(space_id = %space_id, user_id = %user_id, "Deleted space");
        Ok(())
    }

    // ── State ──

    /// See [`get_space_state`].
    #[instrument(skip(self))]
    pub async fn get_space_state(
        &self,
        space_id: &str,
        user_id: Option<&str>,
    ) -> Result<Vec<serde_json::Value>, ApiError> {
        let space = self
            .space_storage
            .get_space(space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space", e))?
            .ok_or_else(|| ApiError::not_found("Space not found"))?;

        if !space.is_public {
            // `None` means the client sent no access token at all — that is M_MISSING_TOKEN,
            // never the non-spec 401 code (BE-2).
            let user_id = user_id.ok_or_else(|| ApiError::missing_token("Authentication required"))?;
            let can_see = self
                .space_storage
                .check_user_can_see_space(space_id, user_id)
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
        let join_rule = self.effective_join_rule(&space).await;

        let mut state = vec![json!({
            "type": "m.room.create",
            "state_key": "",
            "content": {
                "creator": space.creator,
                "room_type": "m.space",
            }
        })];

        if let Some(name) = space.name {
            state.push(json!({
                "type": "m.room.name",
                "state_key": "",
                "content": { "name": name }
            }));
        }

        if let Some(topic) = space.topic {
            state.push(json!({
                "type": "m.room.topic",
                "state_key": "",
                "content": { "topic": topic }
            }));
        }

        if let Some(avatar_url) = space.avatar_url {
            state.push(json!({
                "type": "m.room.avatar",
                "state_key": "",
                "content": { "url": avatar_url }
            }));
        }

        state.push(json!({
            "type": "m.room.join_rules",
            "state_key": "",
            "content": { "join_rule": join_rule }
        }));

        for child in children {
            state.push(json!({
                "type": "m.space.child",
                "state_key": child.room_id,
                "content": {
                    "via": child.via_servers,
                    "suggested": child.is_suggested,
                },
                "sender": child.sender,
            }));
        }

        for member in members {
            state.push(json!({
                "type": "m.space.member",
                "state_key": member.user_id,
                "content": {
                    "membership": member.membership,
                },
                "sender": member.inviter.unwrap_or_default(),
            }));
        }

        Ok(state)
    }

    // ── Queries ──

    /// See [`get_user_spaces`].
    #[instrument(skip(self))]
    pub async fn get_user_spaces(&self, user_id: &str) -> Result<Vec<Space>, ApiError> {
        self.space_storage
            .get_user_spaces(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get user spaces", e))
    }

    /// See [`get_public_spaces`].
    #[instrument(skip(self))]
    pub async fn get_public_spaces(
        &self,
        limit: i64,
        cursor_created_ts: Option<i64>,
        cursor_space_id: Option<&str>,
    ) -> Result<Vec<Space>, ApiError> {
        self.space_storage
            .get_public_spaces(limit, cursor_created_ts, cursor_space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get public spaces", e))
    }

    /// See [`resolve_space_id`].
    #[instrument(skip(self))]
    pub async fn resolve_space_id(&self, identifier: &str) -> Result<Option<String>, ApiError> {
        self.space_storage
            .resolve_space_id(identifier)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to resolve space", e))
    }

    /// See [`get_all_spaces_for_admin`].
    #[instrument(skip(self))]
    pub async fn get_all_spaces_for_admin(
        &self,
        limit: i64,
        cursor: Option<(i64, String)>,
    ) -> Result<(Vec<Space>, Option<String>), ApiError> {
        self.space_storage
            .get_all_spaces_for_admin(limit, cursor)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get spaces", e))
    }

    /// See [`get_space_by_identifier`].
    #[instrument(skip(self))]
    pub async fn get_space_by_identifier(&self, identifier: &str) -> Result<Option<Space>, ApiError> {
        self.space_storage
            .get_space_by_identifier(identifier)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space", e))
    }

    /// See [`delete_space_returning_count`].
    #[instrument(skip(self))]
    pub async fn delete_space_returning_count(&self, space_id: &str) -> Result<u64, ApiError> {
        self.space_storage
            .delete_space_returning_count(space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete space", e))
    }

    /// See [`get_space_user_ids`].
    #[instrument(skip(self))]
    pub async fn get_space_user_ids(
        &self,
        space_id: &str,
        limit: i64,
        after_user_id: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), ApiError> {
        self.space_storage
            .get_space_user_ids(space_id, limit, after_user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space users", e))
    }

    /// See [`get_space_room_ids`].
    #[instrument(skip(self))]
    pub async fn get_space_room_ids(
        &self,
        space_id: &str,
        limit: i64,
        after_room_id: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), ApiError> {
        self.space_storage
            .get_space_room_ids(space_id, limit, after_room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space rooms", e))
    }

    /// See [`get_space_member_and_child_count`].
    #[instrument(skip(self))]
    pub async fn get_space_member_and_child_count(&self, space_id: &str) -> Result<(i64, i64), ApiError> {
        self.space_storage
            .get_space_member_and_child_count(space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space statistics", e))
    }

    /// See [`get_space_summary`].
    #[instrument(skip(self))]
    pub async fn get_space_summary(&self, space_id: &str) -> Result<Option<SpaceSummary>, ApiError> {
        self.space_storage
            .get_space_summary(space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space summary", e))
    }

    /// See [`search_spaces`].
    #[instrument(skip(self))]
    pub async fn search_spaces(&self, query: &str, limit: i64, user_id: Option<&str>) -> Result<Vec<Space>, ApiError> {
        self.space_storage
            .search_spaces(query, limit, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to search spaces", e))
    }

    /// See [`get_space_statistics`].
    #[instrument(skip(self))]
    pub async fn get_space_statistics(&self, limit: i64) -> Result<Vec<serde_json::Value>, ApiError> {
        self.space_storage
            .get_space_statistics(limit)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space statistics", e))
    }

    /// See [`get_parent_spaces`].
    #[instrument(skip(self))]
    pub async fn get_parent_spaces(&self, room_id: &str) -> Result<Vec<Space>, ApiError> {
        info!(room_id = %room_id, "Getting parent spaces for room");

        self.space_storage
            .get_parent_spaces(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get parent spaces", e))
    }

    /// See [`get_space_tree_path`].
    #[instrument(skip(self))]
    pub async fn get_space_tree_path(&self, space_id: &str) -> Result<Vec<Space>, ApiError> {
        info!(space_id = %space_id, "Getting space tree path");

        self.space_storage
            .get_space_tree_path(space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space tree path", e))
    }

    /// See [`check_user_can_see_space`].
    #[instrument(skip(self))]
    pub async fn check_user_can_see_space(&self, space_id: &str, user_id: &str) -> Result<bool, ApiError> {
        self.space_storage
            .check_user_can_see_space(space_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check space visibility", e))
    }

    /// See [`get_space_visibility_batch`].
    #[instrument(skip(self))]
    pub async fn get_space_visibility_batch(
        &self,
        space_ids: &[String],
        user_id: Option<&str>,
    ) -> Result<std::collections::HashMap<String, bool>, ApiError> {
        self.space_storage
            .get_space_visibility_batch(space_ids, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check space visibility batch", e))
    }

    // ── Access helpers ──

    /// See [`ensure_room_creator_access`].
    pub(crate) async fn ensure_room_creator_access(&self, room_id: &str, user_id: &str) -> Result<(), ApiError> {
        let room = self
            .room_storage
            .get_room(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room", e))?
            .ok_or_else(|| ApiError::not_found("Room not found"))?;

        if room.creator_user_id.as_deref() != Some(user_id) {
            return Err(ApiError::forbidden("Only the room creator can create a space for this room"));
        }

        Ok(())
    }

    /// 读取房间当前 m.room.join_rules 的 join_rule 值（无状态事件/读取失败返回 None）。
    pub(crate) async fn resolve_room_join_rule(&self, room_id: &str) -> Option<String> {
        let events = match self.messaging.get_state_events_by_type(room_id, "m.room.join_rules").await {
            Ok(events) => events,
            Err(error) => {
                tracing::warn!(error = %error, room_id, "Failed to load m.room.join_rules state");
                return None;
            }
        };
        events.iter().find_map(|event| {
            let state_key = event.get("state_key").and_then(|value| value.as_str()).unwrap_or("");
            if !state_key.is_empty() {
                return None;
            }
            event
                .get("content")
                .and_then(|content| content.get("join_rule"))
                .and_then(|value| value.as_str())
                .map(ToString::to_string)
        })
    }

    /// 空间的生效加入规则：优先 Matrix 房间状态，回退到 vendor 记录。
    pub(crate) async fn effective_join_rule(&self, space: &Space) -> String {
        self.resolve_room_join_rule(&space.room_id).await.unwrap_or_else(|| space.join_rule.clone())
    }

    /// See [`ensure_space_creator_access`].
    /// 空间邀请的前置授权：只允许空间创建者邀请成员。
    pub async fn authorize_space_invite(&self, space_id: &str, user_id: &str) -> Result<(), ApiError> {
        self.ensure_space_creator_access(space_id, user_id).await.map(|_| ())
    }

    /// 当 `room_id` 是已登记空间的底层房间时，只允许空间创建者发起邀请。
    ///
    /// 所有标准邀请入口（`POST /rooms/{roomId}/invite`、`m.room.member` 状态写入、
    /// 联邦入站 invite）都必须经过这里，避免绕过 vendor 空间邀请的创建者校验。
    pub async fn authorize_space_room_invite(&self, room_id: &str, user_id: &str) -> Result<(), ApiError> {
        Self::enforce_space_room_invite(&self.space_storage, room_id, user_id).await
    }

    /// 服务层入口（如 `MembershipService::invite_user`）可能尚未持有 `SpaceService`，
    /// 直接基于连接池执行同一空间创建者校验，避免绕过路由层守卫。
    pub async fn authorize_space_room_invite_from_pool(
        pool: &sqlx::PgPool,
        room_id: &str,
        user_id: &str,
    ) -> Result<(), ApiError> {
        let pool = Arc::new(pool.clone());
        let space_storage = synapse_storage::space::SpaceStorage::new(&pool, "");
        Self::enforce_space_room_invite(&space_storage, room_id, user_id).await
    }

    async fn enforce_space_room_invite(
        space_storage: &synapse_storage::space::SpaceStorage,
        room_id: &str,
        user_id: &str,
    ) -> Result<(), ApiError> {
        let Some(space) = space_storage
            .get_space_by_room(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space", e))?
        else {
            return Ok(());
        };
        if space.creator != user_id {
            return Err(ApiError::forbidden("Only the space creator can modify this space"));
        }
        Ok(())
    }

    pub(crate) async fn ensure_space_creator_access(&self, space_id: &str, user_id: &str) -> Result<Space, ApiError> {
        let space = self
            .space_storage
            .get_space(space_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get space", e))?
            .ok_or_else(|| ApiError::not_found("Space not found"))?;

        if space.creator != user_id {
            return Err(ApiError::forbidden("Only the space creator can modify this space"));
        }

        Ok(space)
    }
}
