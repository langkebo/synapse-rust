//! Room info queries and basic metadata helpers.

use crate::room::state::error::RoomStateError;
use serde_json::json;
use synapse_common::current_timestamp_millis;
use synapse_common::error::{ApiError, ApiResult};
use synapse_storage::{Room, RoomSearchCursor, RoomSearchOrder};

use super::service::RoomStateService;

/// 把 web 层的两半 `filter.room_types` 组装成 storage 的值对象（**唯一**一处转换）。
fn room_type_filter(room_types: Option<&[String]>, include_normal: bool) -> synapse_storage::room::RoomTypeFilter {
    synapse_storage::room::RoomTypeFilter { types: room_types.map(<[String]>::to_vec), include_normal }
}

impl RoomStateService {
    /// See [`get_room_encryption_status`].
    pub async fn get_room_encryption_status(
        &self,
        room_id: &str,
    ) -> ApiResult<synapse_storage::room::RoomEncryptionStatus> {
        let room = self
            .room_storage
            .get_room(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room", e))?
            .ok_or_else(|| ApiError::not_found("Room not found".to_string()))?;

        let encryption_events = self
            .event_reader
            .get_state_events_by_type(room_id, "m.room.encryption")
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get encryption event content", e))?;
        let encryption_content = encryption_events.first().map(|event| event.content.clone());
        let is_encrypted = encryption_content.is_some();

        Ok(synapse_storage::room::RoomEncryptionStatus::from_encryption_event(
            is_encrypted,
            if is_encrypted {
                encryption_content
                    .as_ref()
                    .and_then(|content| content.get("algorithm").and_then(|v| v.as_str()).map(|s| s.to_string()))
                    .or_else(|| room.encryption.clone())
            } else {
                None
            },
            encryption_content.as_ref().and_then(|content| content.get("rotation_period_ms").and_then(|v| v.as_i64())),
            encryption_content
                .as_ref()
                .and_then(|content| content.get("rotation_period_msgs").and_then(|v| v.as_i64())),
        ))
    }

    /// See [`delete_room`].
    pub async fn delete_room(&self, room_id: &str, requester_id: &str) -> ApiResult<()> {
        let room = self
            .room_storage
            .get_room(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room", e))?
            .ok_or_else(|| ApiError::not_found("Room not found".to_string()))?;

        let requester = self
            .user_storage
            .get_user_by_id(requester_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get user", e))?
            // The token validated, so the credential exists but its subject does not:
            // that is M_UNKNOWN_TOKEN rather than the non-spec M_UNAUTHORIZED.
            .ok_or_else(|| ApiError::unknown_token("Requester not found"))?;

        let is_creator = room.creator_user_id.as_deref() == Some(requester_id);
        let is_admin = requester.is_admin;

        if !is_creator && !is_admin {
            return Err(ApiError::forbidden("Only the room creator or a server admin can delete a room".to_string()));
        }

        // BUS-11: a server-admin delete used to be a silent physical delete: the
        // room vanished from sync with no tombstone, so remote servers and
        // clients kept it in their room lists as a dead, unjoinable room. Write
        // the spec's "room deleted" tombstone first (best-effort: the room is
        // being erased, so a failure here must not block the delete).
        let tombstone_event_id = synapse_common::generate_event_id(&self.server_name);
        match self
            .event_writer
            .create_event(
                synapse_storage::CreateEventParams {
                    event_id: tombstone_event_id.clone(),
                    room_id: room_id.to_string(),
                    user_id: requester_id.to_string(),
                    event_type: "m.room.tombstone".to_string(),
                    content: json!({
                        "body": "This room has been deleted by a server administrator.",
                    }),
                    state_key: Some(String::new()),
                    origin_server_ts: current_timestamp_millis(),
                    redacts: None,
                },
                None,
            )
            .await
        {
            Ok(_) => {
                tracing::info!(room_id = %room_id, tombstone_event_id = %tombstone_event_id, "Admin room delete: tombstone written");
            }
            Err(error) => {
                tracing::warn!(room_id = %room_id, %error, "Admin room delete: failed to write tombstone, proceeding with delete");
            }
        }

        self.room_storage
            .delete_room(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete room", e))?;

        tracing::info!(
            room_id = %room_id,
            requester_id = %requester_id,
            is_admin,
            is_creator,
            "Room deleted via info service (batched event cleanup)"
        );

        Ok(())
    }

    /// See [`get_user_room_list`].
    pub async fn get_user_room_list(&self, user_id: &str) -> ApiResult<Vec<serde_json::Value>> {
        let rooms = self
            .room_storage
            .get_user_room_list_summary(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get user rooms", e))?;

        Ok(rooms
            .into_iter()
            .map(|(room_id, membership, name, avatar_url)| {
                json!({
                    "room_id": room_id,
                    "membership": membership,
                    "name": name,
                    "avatar_url": avatar_url
                })
            })
            .collect())
    }

    /// See [`cleanup_abnormal_data`].
    pub async fn cleanup_abnormal_data(&self, min_age_ms: Option<i64>) -> ApiResult<serde_json::Value> {
        self.room_storage
            .cleanup_abnormal_data(min_age_ms)
            .await
            .map_err(|e| ApiError::internal_with_cause("Cleanup failed", e))
    }

    /// See [`room_exists`].
    pub async fn room_exists(&self, room_id: &str) -> Result<bool, RoomStateError> {
        let exists = self.room_storage.room_exists(room_id).await.map_err(RoomStateError::Database)?;
        Ok(exists)
    }

    /// See [`block_room`].
    pub async fn block_room(&self, room_id: &str, blocked_by: &str, reason: Option<&str>) -> ApiResult<()> {
        let now = current_timestamp_millis();
        self.room_storage
            .block_room(room_id, now, blocked_by, reason)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to block room", e))
    }

    /// See [`get_room_block_status`].
    pub async fn get_room_block_status(&self, room_id: &str) -> ApiResult<Option<i64>> {
        self.room_storage
            .get_room_block_status(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room block status", e))
    }

    /// See [`unblock_room`].
    pub async fn unblock_room(&self, room_id: &str) -> ApiResult<()> {
        self.room_storage
            .unblock_room(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to unblock room", e))
    }

    /// See [`get_public_rooms_paginated`].
    /// `room_types` / `include_room_type_null` 是 `filter.room_types` 的两半（D-109）：
    /// `None` = 不做类型过滤；`Some(types)` = 只保留这些类型；`include_room_type_null` =
    /// 请求里含 `null`（⇒ 也包含普通房间）。**用普通参数而不是 storage 的值对象**：web 层不必
    /// 依赖 `synapse-storage`（分层：route → service → storage）。
    pub async fn get_public_rooms_paginated(
        &self,
        limit: i64,
        since_ts: Option<i64>,
        since_room_id: Option<&str>,
        room_types: Option<&[String]>,
        include_room_type_null: bool,
    ) -> ApiResult<Vec<synapse_storage::Room>> {
        self.room_storage
            .get_public_rooms_paginated(
                limit,
                since_ts,
                since_room_id,
                &room_type_filter(room_types, include_room_type_null),
            )
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get public rooms", e))
    }

    /// See [`count_public_rooms`].
    pub async fn count_public_rooms(
        &self,
        room_types: Option<&[String]>,
        include_room_type_null: bool,
    ) -> ApiResult<i64> {
        self.room_storage
            .count_public_rooms(&room_type_filter(room_types, include_room_type_null))
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to count public rooms", e))
    }

    /// 房间目录搜索（`POST /publicRooms` 的 `filter.generic_search_term`）。
    ///
    /// See [`search_public_rooms`].
    pub async fn search_public_rooms(
        &self,
        search_term: &str,
        limit: i64,
        room_types: Option<&[String]>,
        include_room_type_null: bool,
    ) -> ApiResult<(Vec<synapse_storage::Room>, i64)> {
        self.room_storage
            .search_public_rooms(search_term, limit, &room_type_filter(room_types, include_room_type_null))
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to search public rooms", e))
    }

    /// See [`get_room_stats_overview`].
    pub async fn get_room_stats_overview(&self) -> ApiResult<serde_json::Value> {
        self.room_storage
            .get_room_stats_overview()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room statistics overview", e))
    }

    /// See [`get_single_room_stats`].
    pub async fn get_single_room_stats(&self, room_id: &str) -> ApiResult<Option<serde_json::Value>> {
        self.room_storage
            .get_single_room_stats(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room statistics", e))
    }

    /// See [`get_all_rooms_with_members`].
    pub async fn get_all_rooms_with_members(
        &self,
        limit: i64,
        from: Option<RoomSearchCursor>,
        order_by: RoomSearchOrder,
    ) -> Result<(Vec<(Room, i64)>, Option<String>), RoomStateError> {
        self.room_storage.get_all_rooms_with_members(limit, from, order_by).await.map_err(RoomStateError::Database)
    }

    /// See [`get_room_count`].
    pub async fn get_room_count(&self) -> Result<i64, RoomStateError> {
        self.room_storage.get_room_count().await.map_err(RoomStateError::Database)
    }

    /// See [`get_max_stream_ordering`].
    ///
    /// Returns the current position of the main events stream — the maximum
    /// `stream_ordering` present in `events` (0 when the table is empty).
    /// Feeds `synapse_storage_stream_current_position{stream="events"}` through the
    /// 30s metrics loop in `src/server/mod.rs`.
    pub async fn get_max_stream_ordering(&self) -> Result<i64, RoomStateError> {
        self.event_reader.get_max_stream_ordering().await.map_err(RoomStateError::Database)
    }

    /// See [`get_room_record`].
    pub async fn get_room_record(&self, room_id: &str) -> Result<Option<Room>, RoomStateError> {
        self.room_storage.get_room(room_id).await.map_err(RoomStateError::Database)
    }

    /// See [`get_room_listings_status`].
    pub async fn get_room_listings_status(&self, room_id: &str) -> ApiResult<Option<(bool, bool)>> {
        self.room_storage
            .get_room_listings_status(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room listing status", e))
    }

    /// See [`set_room_public_with_directory`].
    pub async fn set_room_public_with_directory(&self, room_id: &str) -> ApiResult<bool> {
        self.room_storage
            .set_room_public_with_directory(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to set room public", e))
    }

    /// See [`set_room_private_with_directory`].
    pub async fn set_room_private_with_directory(&self, room_id: &str) -> ApiResult<bool> {
        self.room_storage
            .set_room_private_with_directory(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to set room private", e))
    }

    /// See [`shutdown_room_and_remove_members`].
    pub async fn shutdown_room_and_remove_members(&self, room_id: &str) -> ApiResult<()> {
        self.room_storage
            .shutdown_room(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to shutdown room", e))?;
        self.member_storage.remove_all_members(room_id).await.map_err(RoomStateError::Database)?;
        Ok(())
    }

    /// See [`grant_room_admin`].
    ///
    /// 与上游 `make_room_admin` 一致：**合并**进房间当前的 `m.room.power_levels`，
    /// 而不是整份覆盖。旧实现每次写一份全新 payload（只剩目标用户 100），后果是
    /// 房间创建者与其它管理员被静默降级、`state_default`/`ban`/`kick`/`redact`
    /// 等阈值被重置 —— 一次"授予管理员"实际剥夺了其它所有人的管理权。
    pub async fn grant_room_admin(&self, room_id: &str, user_id: &str) -> ApiResult<()> {
        let current = self
            .event_reader
            .get_state_events_by_type(room_id, "m.room.power_levels")
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read current power levels", e))?
            .into_iter()
            .next()
            .map(|event| event.content);

        let mut power_levels = match current {
            Some(content) if content.is_object() => content,
            // 房间还没有 power_levels（极少见）：给一份上游默认值兜底。
            _ => json!({
                "users": {},
                "users_default": 0,
                "events_default": 0,
                "state_default": 50,
                "ban": 50,
                "kick": 50,
                "redact": 50,
                "invite": 0,
            }),
        };

        // `users` 缺失/类型不对时补成对象，否则下面的下标赋值会 panic。
        if !power_levels["users"].is_object() {
            power_levels["users"] = json!({});
        }
        // 已经高于 100 的等级不降级（幂等：重复调用不改变既有值和阈值）。
        let already = power_levels["users"][user_id].as_i64().unwrap_or(0);
        if already < 100 {
            power_levels["users"][user_id] = json!(100);
        }

        let event_id = synapse_common::generate_event_id(&self.server_name);
        // 与上游一致：以服务端"支持用户"名义下发这次权限变更。
        let sender = format!("@admin:{}", self.server_name);
        let now = current_timestamp_millis();

        // 必须按**正常状态写**落库：带上 `prev_events` / `depth` / `auth_events`。
        // 旧实现用 `upsert_power_levels_event`（一条 `INSERT ... NULL` 图列的裸写），
        // 结果是这条事件在 DAG 里没有父也没有子 —— 它既是新的 forward extremity
        // （污染 extremities），又不在任何一条从 extremity 回溯出来的状态里，
        // 于是"提权返回 200，但房间当前状态永远是旧内容"。
        let room_version = self
            .room_storage
            .get_room_version_only(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read room version", e))?
            .unwrap_or_else(|| "10".to_string());
        let state_events = self
            .event_reader
            .get_state_events(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read room state", e))?;
        let auth_state = super::auth_events::AuthStateSnapshot::from_state_events(&state_events);
        let auth_events = super::auth_events::select_auth_events(
            &room_version,
            &auth_state,
            "m.room.power_levels",
            Some(""),
            &sender,
            &power_levels,
        );
        let prev_events = self
            .event_reader
            .get_forward_extremities_in_room(room_id, 10)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read forward extremities", e))?;
        let depth = self
            .event_reader
            .calculate_event_depth(room_id, &prev_events)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to calculate event depth", e))?;

        self.event_writer
            .create_event_with_graph(
                synapse_storage::CreateEventParams {
                    event_id: event_id.clone(),
                    room_id: room_id.to_string(),
                    user_id: sender.clone(),
                    event_type: "m.room.power_levels".to_string(),
                    content: power_levels,
                    state_key: Some(String::new()),
                    origin_server_ts: now,
                    redacts: None,
                },
                &prev_events,
                &auth_events,
                depth,
                None,
            )
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to grant room admin", e))?;

        // 与 `MessagingService` 的状态写接缝对齐：这条路径不经过它，所以要自己维护
        // 房间的 resolved-state 记录，否则当前状态读（优先取最新的 `state_groups`）
        // 看到的仍是旧内容。
        let state_groups = synapse_storage::state_groups::StateGroupStorage::new(self.event_writer.pool());
        let resolution_cache = crate::room::state_record::ResolutionCache::default();
        let record = crate::room::state_record::StateRecord {
            event_reader: self.event_reader.as_ref(),
            room_storage: self.room_storage.as_ref(),
            state_groups: &state_groups,
            resolution_cache: &resolution_cache,
        };
        if let Err(error) = record.after_state_event(room_id, &event_id, "m.room.power_levels", "").await {
            ::tracing::warn!(
                room_id = %room_id,
                event_id = %event_id,
                error = %error,
                "Failed to record the room's new power levels in the resolved-state record"
            );
        }
        Ok(())
    }

    /// See [`purge_history_before`].
    pub async fn purge_history_before(&self, room_id: &str, timestamp: i64, dry_run: bool) -> ApiResult<u64> {
        self.event_writer
            .delete_remote_events_before(room_id, timestamp, dry_run)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to purge history", e))
    }

    /// Resolve the `origin_server_ts` of `event_id` **when it belongs to `room_id`**.
    ///
    /// Supports the upstream-compatible `purge_up_to_event_id` request field: the
    /// purge primitive takes a millisecond timestamp, while upstream Synapse lets
    /// callers name an event as the boundary.
    pub async fn event_origin_server_ts_in_room(&self, room_id: &str, event_id: &str) -> ApiResult<Option<i64>> {
        let event = self
            .event_reader
            .get_event(event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to look up purge boundary event", e))?;
        Ok(event.filter(|event| event.room_id == room_id).map(|event| event.origin_server_ts))
    }

    /// See [`get_room_version`].
    pub async fn get_room_version(&self, room_id: &str) -> Result<Option<String>, RoomStateError> {
        self.room_storage.get_room_version_only(room_id).await.map_err(RoomStateError::Database)
    }

    /// See [`search_all_rooms_admin`].
    pub async fn search_all_rooms_admin(
        &self,
        search_term: Option<&str>,
        limit: i64,
        order_by: RoomSearchOrder,
        cursor: Option<RoomSearchCursor>,
        is_public: Option<bool>,
        is_encrypted: Option<bool>,
    ) -> ApiResult<(Vec<serde_json::Value>, i64, Option<String>)> {
        self.room_storage
            .search_all_rooms_admin(search_term, limit, order_by, cursor, is_public, is_encrypted)
            .await
            .map_err(|e| ApiError::internal_with_cause("Search failed", e))
    }

    /// See [`is_room_creator`].
    pub async fn is_room_creator(&self, room_id: &str, user_id: &str) -> ApiResult<bool> {
        let room = self
            .room_storage
            .get_room(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room", e))?;

        match room {
            Some(r) => Ok(r.creator_user_id.as_deref() == Some(user_id)),
            None => Ok(false),
        }
    }

    /// See [`check_room_has_encryption`].
    pub async fn check_room_has_encryption(&self, room_id: &str) -> ApiResult<bool> {
        self.event_reader
            .check_room_has_encryption(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check room encryption status", e))
    }
}

#[cfg(test)]
mod tests;
