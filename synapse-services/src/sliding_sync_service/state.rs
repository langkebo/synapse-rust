use serde_json::Value;
use synapse_common::error::ApiError;
use synapse_storage::sliding_sync::{AdminRoomTokenSyncEntry, RoomTokenSyncCursor};
use synapse_storage::StateEvent;

use super::SlidingSyncService;
use crate::sync_helpers;

impl SlidingSyncService {
    /// See [`build_required_state_events`].
    pub(super) async fn build_required_state_events(
        &self,
        room_id: &str,
        required_state: Option<&Vec<Vec<String>>>,
    ) -> Result<Vec<Value>, sqlx::Error> {
        let Some(required_state) = required_state else {
            return Ok(Vec::new());
        };

        // S10/N2: 该键的失效由 room service 的状态变更路径负责
        // （room/lifecycle/create.rs、messaging/events.rs、membership/*.rs 等
        // 在状态事件写入后删除 `room_state:{room_id}`）。此前此处另有一套
        // `sliding_sync:room:{user}:{device}:{conn}:{room}` 键的删除逻辑，
        // 但该键全仓无人写入，属永落空空操作，已随其无调用方的宿主方法一并删除。
        //
        // 与第三方规则准入门（`ModuleService::room_state_for_rules`）共用**同一份**
        // 实现与**同一条目** —— key / TTL / 失效契约的唯一登记处是
        // `crate::room_state_cache`（铁律 2：该职责只允许一份实现）。
        let state_events: Vec<StateEvent> =
            crate::room_state_cache::cached_room_state(&self.cache, self.event_reader.as_ref(), room_id).await?;
        Ok(Self::required_state_events_from_state(state_events, required_state))
    }

    /// PERF-12: filters an already-prefetched room state into the
    /// `required_state` JSON payload.
    ///
    /// The batch list path prefetches every room's full state through
    /// [`crate::room_state_cache::cached_room_states_batch`] and calls this
    /// per room, so a cold cache costs two queries for the whole sync instead
    /// of two per room. Output must stay identical to
    /// [`Self::build_required_state_events`].
    pub(super) fn required_state_events_from_state(
        state_events: Vec<StateEvent>,
        required_state: &[Vec<String>],
    ) -> Vec<Value> {
        state_events
            .into_iter()
            .filter(|event| Self::required_state_matches(required_state, event))
            .map(|event| sync_helpers::state_event_to_json(&event))
            .collect()
    }

    /// See [`required_state_matches`].
    pub(crate) fn required_state_matches(required_state: &[Vec<String>], event: &StateEvent) -> bool {
        let event_type = event.event_type.as_deref().unwrap_or_default();
        let state_key = event.state_key.as_deref().unwrap_or_default();
        required_state.iter().any(|entry| {
            let event_type_match = entry.first().is_some_and(|value| value == "*" || value == event_type);
            let state_key_match = entry.get(1).is_some_and(|value| value == "*" || value == state_key);
            event_type_match && state_key_match
        })
    }

    /// See [`cleanup_expired_tokens`].
    pub async fn cleanup_expired_tokens(&self) -> Result<u64, ApiError> {
        let count = self
            .storage
            .cleanup_expired_tokens()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to cleanup tokens", e))?;

        Ok(count)
    }

    /// See [`get_room_token_sync`].
    pub async fn get_room_token_sync(
        &self,
        room_id: &str,
        limit: i64,
        from: Option<RoomTokenSyncCursor>,
    ) -> Result<(Vec<AdminRoomTokenSyncEntry>, i64), ApiError> {
        let entries = self
            .storage
            .list_room_token_sync(room_id, limit, from.as_ref())
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to list room token sync", e))?;

        let total = self
            .storage
            .count_room_token_sync(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to count room token sync", e))?;

        Ok((entries, total))
    }
}
