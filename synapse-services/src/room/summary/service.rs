//! Room summary service — core CRUD operations.
//!
//! State and sync operations live in [`summary_state`].
//! Stats and queue operations live in [`summary_stats`].

use std::sync::Arc;
use synapse_common::{ApiError, ApiResult};
use synapse_storage::room_summary::*;
pub use synapse_storage::room_summary::{
    CreateRoomSummaryRequest, CreateSummaryMemberRequest, RoomSummaryMember, RoomSummaryResponse, RoomSummaryState,
    RoomSummaryStats, UpdateRoomSummaryRequest, UpdateSummaryMemberRequest,
};
use synapse_storage::MemberStoreApi;
use tracing::{debug, info, instrument};

/// The `RoomSummaryService` struct.
pub struct RoomSummaryService {
    pub(crate) storage: Arc<dyn RoomSummaryStoreApi>,
    pub(crate) event_reader: Arc<dyn synapse_storage::event::EventReader>,
    pub(crate) member_storage: Option<Arc<dyn MemberStoreApi>>,
}

impl RoomSummaryService {
    /// See [`new`].
    pub fn new(
        storage: Arc<dyn RoomSummaryStoreApi>,
        event_reader: Arc<dyn synapse_storage::event::EventReader>,
        member_storage: Option<Arc<dyn MemberStoreApi>>,
    ) -> Self {
        Self { storage, event_reader, member_storage }
    }

    /// See [`get_summary`].
    #[instrument(skip(self))]
    pub async fn get_summary(&self, room_id: &str) -> Result<Option<RoomSummaryResponse>, ApiError> {
        let summary_res = self.storage.get_summary(room_id).await;

        let summary = match summary_res {
            Ok(s) => s,
            Err(e) => return Err(ApiError::internal_with_cause("Failed to get room summary", e)),
        };

        if let Some(summary) = summary {
            let heroes = self.get_heroes(room_id).await?;
            let allowed_room_ids = self.resolve_allowed_room_ids(room_id).await?;
            Ok(Some(summary.to_response_with_allowed_room_ids(heroes, allowed_room_ids)))
        } else {
            Ok(None)
        }
    }

    /// See [`get_summaries_for_user`].
    #[instrument(skip(self))]
    pub async fn get_summaries_for_user(&self, user_id: &str) -> Result<Vec<RoomSummaryResponse>, ApiError> {
        let summaries_res = self.storage.get_summaries_for_user(user_id).await;

        let summaries = match summaries_res {
            Ok(s) => s,
            Err(e) => return Err(ApiError::internal_with_cause("Failed to get user room summaries", e)),
        };

        if summaries.is_empty() {
            return Ok(Vec::new());
        }

        let room_ids: Vec<String> = summaries.iter().map(|s| s.room_id.clone()).collect();
        let heroes_map = self.get_heroes_batch(&room_ids).await?;
        // BUS-18: list responses must expose `allowed_room_ids` just like the
        // single-room path; resolve them in one batch state query.
        let allowed_room_ids_map = self.resolve_allowed_room_ids_batch(&room_ids).await?;

        let responses = summaries
            .into_iter()
            .map(|summary| {
                let heroes = heroes_map.get(&summary.room_id).cloned().unwrap_or_default();
                let allowed_room_ids = allowed_room_ids_map.get(&summary.room_id).cloned();
                summary.to_response_with_allowed_room_ids(heroes, allowed_room_ids)
            })
            .collect();

        Ok(responses)
    }

    /// See [`get_heroes`].
    pub(crate) async fn get_heroes(&self, room_id: &str) -> Result<Vec<RoomSummaryHero>, ApiError> {
        let members_res = self.storage.get_heroes(room_id, super::ROOM_SUMMARY_HERO_LIMIT).await;

        let members = match members_res {
            Ok(m) => m,
            Err(e) => return Err(ApiError::internal_with_cause("Failed to get heroes", e)),
        };

        Ok(members.into_iter().map(RoomSummaryHero::from).collect())
    }

    /// Resolve `allowed_room_ids` for a room by querying the current
    /// `m.room.join_rules` state event. Returns `None` for non-restricted
    /// join rules (per Matrix v1.15 `/summary` spec). Fails closed: on
    /// storage errors, returns `None` rather than blocking the summary
    /// response, since `allowed_room_ids` is informational metadata.
    pub async fn resolve_allowed_room_ids(&self, room_id: &str) -> Result<Option<Vec<String>>, ApiError> {
        let events_res = self.event_reader.get_state_events_by_type(room_id, "m.room.join_rules").await;

        let content = match events_res {
            Ok(events) => events
                .into_iter()
                .find(|event| event.state_key.as_deref().unwrap_or_default().is_empty())
                .map(|event| event.content),
            Err(e) => {
                tracing::warn!(
                    room_id = %room_id,
                    error = %e,
                    "Failed to load m.room.join_rules for allowed_room_ids; returning None"
                );
                return Ok(None);
            }
        };

        Ok(content.as_ref().and_then(extract_allowed_room_ids))
    }

    /// Batch variant of [`resolve_allowed_room_ids`] that resolves the
    /// restricted join-rule parents for many rooms with a single state query.
    /// Rooms with no `allowed_room_ids` (non-restricted join rule, or a storage
    /// error surfaced as fail-closed) are simply absent from the map.
    pub async fn resolve_allowed_room_ids_batch(
        &self,
        room_ids: &[String],
    ) -> Result<std::collections::HashMap<String, Vec<String>>, ApiError> {
        if room_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        let events_res = self.event_reader.get_state_events_by_type_batch(room_ids, "m.room.join_rules").await;

        let events_map = match events_res {
            Ok(events) => events,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "Failed to load m.room.join_rules batch for allowed_room_ids; returning empty map"
                );
                return Ok(std::collections::HashMap::new());
            }
        };

        Ok(events_map
            .into_iter()
            .filter_map(|(room_id, events)| {
                events
                    .into_iter()
                    .find(|event| event.state_key.as_deref().unwrap_or_default().is_empty())
                    .map(|event| event.content)
                    .and_then(|content| extract_allowed_room_ids(&content))
                    .map(|allowed| (room_id, allowed))
            })
            .collect())
    }

    /// Batch variant of [`get_heroes`] that fetches heroes for multiple rooms
    /// in a single query, returning heroes keyed by `room_id`.
    pub(crate) async fn get_heroes_batch(
        &self,
        room_ids: &[String],
    ) -> Result<std::collections::HashMap<String, Vec<RoomSummaryHero>>, ApiError> {
        if room_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        let members_res = self.storage.get_heroes_batch(room_ids, super::ROOM_SUMMARY_HERO_LIMIT).await;

        let members_map = match members_res {
            Ok(m) => m,
            Err(e) => return Err(ApiError::internal_with_cause("Failed to get heroes batch", e)),
        };

        Ok(members_map
            .into_iter()
            .map(|(room_id, members)| (room_id, members.into_iter().map(RoomSummaryHero::from).collect()))
            .collect())
    }

    /// See [`create_summary`].
    pub async fn create_summary(&self, request: CreateRoomSummaryRequest) -> ApiResult<RoomSummaryResponse> {
        info!(room_id = %request.room_id, "Creating room summary");

        let room_id = request.room_id.clone();

        let summary_exists_res = self.storage.get_summary(&room_id).await;

        let exists = match summary_exists_res {
            Ok(s) => s.is_some(),
            Err(e) => return Err(ApiError::internal_with_cause("Failed to check room summary", e)),
        };

        if exists {
            let update_res =
                self.storage.update_summary(&room_id, Self::create_request_to_update_request(&request)).await;
            if let Err(e) = update_res {
                return Err(ApiError::internal_with_cause("Failed to update room summary", e));
            }
        } else {
            let create_res = self.storage.create_summary(request).await;
            if let Err(e) = create_res {
                return Err(ApiError::internal_with_cause("Failed to create room summary", e));
            }
        }

        self.synchronize_room_snapshot(&room_id).await?;

        let final_summary: Option<RoomSummaryResponse> = match self.get_summary(&room_id).await {
            Ok(s) => s,
            Err(e) => return Err(ApiError::internal_with_cause("Failed to get summary after sync", e)),
        };
        final_summary.ok_or_else(|| ApiError::not_found("Room summary not found after sync"))
    }

    /// See [`create_request_to_update_request`].
    pub(crate) fn create_request_to_update_request(request: &CreateRoomSummaryRequest) -> UpdateRoomSummaryRequest {
        UpdateRoomSummaryRequest {
            name: request.name.clone(),
            topic: request.topic.clone(),
            avatar_url: request.avatar_url.clone(),
            canonical_alias: request.canonical_alias.clone(),
            join_rule: request.join_rule.clone(),
            history_visibility: request.history_visibility.clone(),
            guest_access: request.guest_access.clone(),
            is_direct: request.is_direct,
            is_space: request.is_space,
            ..Default::default()
        }
    }

    /// See [`update_summary`].
    #[instrument(skip(self))]
    pub async fn update_summary(
        &self,
        room_id: &str,
        request: UpdateRoomSummaryRequest,
    ) -> Result<RoomSummaryResponse, ApiError> {
        let summary = self
            .storage
            .update_summary(room_id, request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update room summary", e))?;

        let heroes = self.get_heroes(room_id).await?;
        Ok(summary.to_response(heroes))
    }

    /// See [`delete_summary`].
    #[instrument(skip(self))]
    pub async fn delete_summary(&self, room_id: &str) -> Result<(), ApiError> {
        info!(room_id = %room_id, "Deleting room summary");

        self.storage
            .delete_summary(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete room summary", e))?;

        Ok(())
    }

    /// See [`add_member`].
    #[instrument(skip(self))]
    pub async fn add_member(&self, request: CreateSummaryMemberRequest) -> Result<RoomSummaryMember, ApiError> {
        debug!("Adding member {} to room {}", request.user_id, request.room_id);

        let member = self
            .storage
            .add_member(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to add member", e))?;

        Ok(member)
    }

    /// DB-06 / P0-2: transactional variant of `add_member`. The caller is
    /// responsible for beginning and committing the transaction. This variant
    /// exists so that `MembershipService::add_member` can write both
    /// `room_memberships` and `room_summary_members` inside a single
    /// transaction, eliminating the data-drift window that existed when the
    /// two writes were independent auto-committed calls.
    #[instrument(skip(self))]
    pub async fn add_member_in_tx(
        &self,
        request: CreateSummaryMemberRequest,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<RoomSummaryMember, ApiError> {
        debug!(room_id = %request.room_id, user_id = %request.user_id, "Adding member to room summary (in tx)");

        let member = self
            .storage
            .add_member_in_tx(request, tx)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to add member in tx", e))?;

        Ok(member)
    }

    /// See [`update_member`].
    #[instrument(skip(self))]
    pub async fn update_member(
        &self,
        room_id: &str,
        user_id: &str,
        request: UpdateSummaryMemberRequest,
    ) -> Result<RoomSummaryMember, ApiError> {
        let member = self
            .storage
            .update_member(room_id, user_id, request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update member", e))?;

        Ok(member)
    }

    /// See [`remove_member`].
    #[instrument(skip(self))]
    pub async fn remove_member(&self, room_id: &str, user_id: &str) -> Result<(), ApiError> {
        debug!("Removing member {} from room {}", user_id, room_id);

        self.storage
            .remove_member(room_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to remove member", e))?;

        Ok(())
    }

    /// I-01: transactional variant of `remove_member`. The caller owns the
    /// transaction so the membership row change and the summary projection
    /// disappearance are committed atomically.
    #[instrument(skip(self))]
    pub async fn remove_member_in_tx(
        &self,
        room_id: &str,
        user_id: &str,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), ApiError> {
        debug!(room_id = %room_id, user_id = %user_id, "Removing member from room summary (in tx)");

        self.storage
            .remove_member_in_tx(room_id, user_id, tx)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to remove member in tx", e))?;

        Ok(())
    }

    /// See [`get_members`].
    #[instrument(skip(self))]
    pub async fn get_members(&self, room_id: &str) -> Result<Vec<RoomSummaryMember>, ApiError> {
        let members = self
            .storage
            .get_members(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get members", e))?;

        Ok(members)
    }

    /// See [`get_summaries_by_ids`].
    #[instrument(skip(self))]
    pub async fn get_summaries_by_ids(&self, room_ids: &[String]) -> Result<Vec<RoomSummaryResponse>, ApiError> {
        if room_ids.is_empty() {
            return Ok(Vec::new());
        }

        let summaries_res = self.storage.get_summaries_by_ids(room_ids).await;

        let summaries = match summaries_res {
            Ok(s) => s,
            Err(e) => return Err(ApiError::internal_with_cause("Failed to get room summaries", e)),
        };

        if summaries.is_empty() {
            return Ok(Vec::new());
        }

        let fetched_room_ids: Vec<String> = summaries.iter().map(|s| s.room_id.clone()).collect();
        let heroes_map = self.get_heroes_batch(&fetched_room_ids).await?;
        // BUS-18: batch list path keeps `allowed_room_ids` parity with `get_summary`.
        let allowed_room_ids_map = self.resolve_allowed_room_ids_batch(&fetched_room_ids).await?;

        let responses = summaries
            .into_iter()
            .map(|summary| {
                let heroes = heroes_map.get(&summary.room_id).cloned().unwrap_or_default();
                let allowed_room_ids = allowed_room_ids_map.get(&summary.room_id).cloned();
                summary.to_response_with_allowed_room_ids(heroes, allowed_room_ids)
            })
            .collect();

        Ok(responses)
    }
}

// MSC3083 `allow`-array parsing now lives in the single canonical
// `room::join_rules` module so this `/summary` projection and the membership
// authorization gate cannot drift apart again (see its module docs, and
// `docs/archive/audit/AUDIT_SUMMARY_2026-09-12.md` §3). Re-exported here to keep the
// existing call site and test imports unchanged.
pub(crate) use crate::room::join_rules::extract_allowed_room_ids;

#[cfg(test)]
mod tests {
    use super::{extract_allowed_room_ids, RoomSummaryService};
    use synapse_storage::room_summary::CreateRoomSummaryRequest;

    #[test]
    fn create_request_to_update_request_copies_all_fields() {
        let create = CreateRoomSummaryRequest {
            room_id: "!r:ex.com".to_string(),
            room_type: Some("m.space".to_string()),
            name: Some("Test Room".to_string()),
            topic: Some("A test".to_string()),
            avatar_url: Some("mxc://ex.com/av".to_string()),
            canonical_alias: Some("#test:ex.com".to_string()),
            join_rule: Some("invite".to_string()),
            history_visibility: Some("shared".to_string()),
            guest_access: Some("forbidden".to_string()),
            is_direct: Some(true),
            is_space: Some(true),
        };
        let update = RoomSummaryService::create_request_to_update_request(&create);
        assert_eq!(update.name, create.name);
        assert_eq!(update.topic, create.topic);
        assert_eq!(update.avatar_url, create.avatar_url);
        assert_eq!(update.canonical_alias, create.canonical_alias);
        assert_eq!(update.join_rule, create.join_rule);
        assert_eq!(update.history_visibility, create.history_visibility);
        assert_eq!(update.guest_access, create.guest_access);
        assert_eq!(update.is_direct, create.is_direct);
        assert_eq!(update.is_space, create.is_space);
    }

    #[test]
    fn create_request_to_update_request_defaults_unset_fields() {
        let create = CreateRoomSummaryRequest {
            room_id: "!r:ex.com".to_string(),
            room_type: None,
            name: None,
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        };
        let update = RoomSummaryService::create_request_to_update_request(&create);
        assert!(update.name.is_none());
        assert!(update.is_direct.is_none());
        // Fields not in CreateRequest should remain at their Default values
        assert!(update.is_encrypted.is_none());
        assert!(update.last_event_id.is_none());
    }

    #[test]
    fn create_request_to_update_request_preserves_room_type() {
        let create = CreateRoomSummaryRequest {
            room_id: "!r:ex.com".to_string(),
            room_type: Some("m.space".to_string()),
            name: Some("Space".to_string()),
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: Some(true),
        };
        let update = RoomSummaryService::create_request_to_update_request(&create);
        assert_eq!(update.name, Some("Space".to_string()));
        assert_eq!(update.is_space, Some(true));
        assert!(update.topic.is_none());
    }

    #[test]
    fn create_request_to_update_request_empty_strings_preserved() {
        let create = CreateRoomSummaryRequest {
            room_id: "!r:ex.com".to_string(),
            room_type: None,
            name: Some("".to_string()),
            topic: Some("".to_string()),
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        };
        let update = RoomSummaryService::create_request_to_update_request(&create);
        assert_eq!(update.name, Some("".to_string()));
        assert_eq!(update.topic, Some("".to_string()));
    }

    // ---------- P0-1: allowed_room_ids in /summary (Matrix v1.15) ----------

    #[test]
    fn extract_allowed_room_ids_returns_none_for_public_join_rule() {
        let content = serde_json::json!({"join_rule": "public"});
        assert_eq!(extract_allowed_room_ids(&content), None);
    }

    #[test]
    fn extract_allowed_room_ids_returns_none_for_invite_join_rule() {
        let content = serde_json::json!({"join_rule": "invite"});
        assert_eq!(extract_allowed_room_ids(&content), None);
    }

    #[test]
    fn extract_allowed_room_ids_returns_some_for_restricted_with_allow() {
        let content = serde_json::json!({
            "join_rule": "restricted",
            "allow": [
                {"room_id": "!parent:example.org", "type": "m.room_membership"},
                {"room_id": "!other:example.org", "type": "m.room_membership"}
            ]
        });
        // Converged with the MSC3083 parser (`room::join_rules`): the projection
        // inherits its fail-closed filtering AND its sorted output, so the wire
        // order is deterministic instead of declaration-dependent.
        assert_eq!(
            extract_allowed_room_ids(&content),
            Some(vec!["!other:example.org".to_string(), "!parent:example.org".to_string()])
        );
    }

    #[test]
    fn extract_allowed_room_ids_filters_non_membership_types() {
        // Converged semantics: only MSC3083 `m.room_membership` entries grant
        // join rights, so only they are reported as allowed parents.
        let content = serde_json::json!({
            "join_rule": "restricted",
            "allow": [
                {"room_id": "!keep:example.org", "type": "m.room_membership"},
                {"room_id": "!drop:example.org", "type": "org.example.custom"},
                {"room_id": "!role:example.org", "type": "m.room_role"}
            ]
        });
        assert_eq!(extract_allowed_room_ids(&content), Some(vec!["!keep:example.org".to_string()]));
    }

    #[test]
    fn extract_allowed_room_ids_drops_malformed_room_ids_fail_closed() {
        let content = serde_json::json!({
            "join_rule": "restricted",
            "allow": [
                {"room_id": "no-sigil:example.org", "type": "m.room_membership"},
                {"room_id": "!nohost", "type": "m.room_membership"},
                {"room_id": "!good:example.org", "type": "m.room_membership"}
            ]
        });
        assert_eq!(extract_allowed_room_ids(&content), Some(vec!["!good:example.org".to_string()]));
    }

    #[test]
    fn extract_allowed_room_ids_dedupes_entries() {
        let content = serde_json::json!({
            "join_rule": "restricted",
            "allow": [
                {"room_id": "!dup:example.org", "type": "m.room_membership"},
                {"room_id": "!dup:example.org", "type": "m.room_membership"}
            ]
        });
        assert_eq!(extract_allowed_room_ids(&content), Some(vec!["!dup:example.org".to_string()]));
    }

    #[test]
    fn extract_allowed_room_ids_returns_some_for_knock_restricted() {
        let content = serde_json::json!({
            "join_rule": "knock_restricted",
            "allow": [{"room_id": "!parent:example.org", "type": "m.room_membership"}]
        });
        assert_eq!(extract_allowed_room_ids(&content), Some(vec!["!parent:example.org".to_string()]));
    }

    #[test]
    fn extract_allowed_room_ids_returns_empty_vec_when_allow_missing() {
        // Restricted join rule without `allow` array — return empty vec (not None)
        // so callers can distinguish "restricted but no parents" from "not restricted".
        let content = serde_json::json!({"join_rule": "restricted"});
        assert_eq!(extract_allowed_room_ids(&content), Some(vec![]));
    }

    #[test]
    fn extract_allowed_room_ids_skips_entries_without_room_id() {
        let content = serde_json::json!({
            "join_rule": "restricted",
            "allow": [
                {"room_id": "!valid:example.org", "type": "m.room_membership"},
                {"type": "m.room_membership"},
                {"room_id": 42}
            ]
        });
        assert_eq!(extract_allowed_room_ids(&content), Some(vec!["!valid:example.org".to_string()]));
    }

    #[test]
    fn extract_allowed_room_ids_returns_none_for_unknown_join_rule_string() {
        let content = serde_json::json!({"join_rule": "custom_rule"});
        assert_eq!(extract_allowed_room_ids(&content), None);
    }

    #[test]
    fn extract_allowed_room_ids_returns_none_when_join_rule_missing() {
        let content = serde_json::json!({"allow": []});
        assert_eq!(extract_allowed_room_ids(&content), None);
    }
}
