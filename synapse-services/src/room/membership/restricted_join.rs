//! MSC3083 restricted-join authorization.
//!
//! Extracted from `service.rs` so the allow-list state validation can grow
//! without breaching the file-size ratchet (`service.rs` is pinned at its
//! baseline).

use super::service::MembershipService;
use crate::common::error::{ApiError, ApiResult};
use crate::room::join_rules::extract_allowed_join_rooms;
use std::str::FromStr;
use synapse_common::JoinRule;
use tracing::warn;

impl MembershipService {
    /// Spec-compliant authorization for restricted / knock_restricted rooms.
    ///
    /// Per MSC3083 a user may join a restricted room iff they hold `join`
    /// membership in at least one of the rooms listed in the event's `allow`
    /// array (typical case: a Space). Returns `true` when authorized, `false`
    /// for non-restricted rooms or when the condition is not met.
    ///
    /// A denormalised `room_memberships` row is not proof on its own: the
    /// allow-listed space must be locally replicated before its state can be
    /// trusted, and the membership row is re-read as the authoritative check.
    /// A stale row for a space we no longer hold fails closed (client joins);
    /// the federation inbound path handles replication gaps separately.
    pub(crate) async fn is_restricted_join_authorized(&self, room_id: &str, user_id: &str) -> ApiResult<bool> {
        let (rule, allowed_rooms) = self.resolve_join_rule_and_allow(room_id).await?;
        if !matches!(rule, JoinRule::Restricted | JoinRule::KnockRestricted) || allowed_rooms.is_empty() {
            return Ok(false);
        }

        // One query for the user's joined rooms, then an in-memory intersection
        // with the (typically small) `allow` list — replaces one membership
        // lookup per allowed room.
        let joined_rooms: std::collections::HashSet<String> = self
            .member_storage
            .get_joined_rooms(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check space member", e))?
            .into_iter()
            .collect();

        for space_id in allowed_rooms.iter().filter(|space_id| joined_rooms.contains(*space_id)) {
            let space = self
                .room_storage
                .get_room(space_id)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to load allow-list space", e))?;
            if space.is_none() {
                warn!(
                    space_id = %space_id,
                    user_id = %user_id,
                    "restricted join allow-list space is not locally replicated; ignoring"
                );
                continue;
            }

            // Re-read the membership row instead of trusting the batched
            // snapshot from `get_joined_rooms`.
            let member = self
                .member_storage
                .get_room_member(space_id, user_id)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to check space membership", e))?;
            if member.is_some_and(|member| member.membership == "join") {
                return Ok(true);
            }
        }

        Ok(false)
    }

    /// Resolve the effective join rule for a room as the typed [`JoinRule`]:
    /// the `m.room.join_rules` state event wins, then the room record's
    /// `join_rule`, then a `public`/`invite` default from `is_public`. Unknown
    /// rule strings resolve to [`JoinRule::Invite`] (fail-closed).
    pub(crate) async fn resolve_join_rule(&self, room_id: &str) -> ApiResult<JoinRule> {
        Ok(self.resolve_join_rule_and_allow(room_id).await?.0)
    }

    /// Resolve both the effective [`JoinRule`] and the rooms permitted by the
    /// rule's `allow` array (MSC3083). For `restricted` / `knock_restricted`
    /// rooms the `m.room.join_rules` content carries
    /// `allow: [{ "room_id": "!space:server", "type": "m.room_membership" }, ...]`
    /// — a joiner is authorized iff they hold `join` membership in one of the
    /// listed rooms (typically a Space). For any other rule the list is empty
    /// (it is unused).
    pub(crate) async fn resolve_join_rule_and_allow(&self, room_id: &str) -> ApiResult<(JoinRule, Vec<String>)> {
        let join_rules_content = if let Some(event) = self
            .event_reader
            .get_state_events_by_type(room_id, "m.room.join_rules")
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to load room join rules", e))?
            .into_iter()
            .find(|event| event.state_key.as_deref().unwrap_or_default().is_empty())
        {
            event.content.clone()
        } else {
            serde_json::Value::Null
        };

        let effective = join_rules_content.get("join_rule").and_then(|value| value.as_str()).map(str::to_string);

        // The `allow` array is meaningful only for restricted rules; for other
        // rules the stored `join_rule` column can't carry an allow list, so an
        // empty vector is correct there.
        let allowed_rooms = extract_allowed_join_rooms(&join_rules_content);

        let room = self
            .room_storage
            .get_room(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to load room", e))?;

        let raw = effective
            .or_else(|| room.as_ref().and_then(|r| (!r.join_rule.is_empty()).then(|| r.join_rule.clone())))
            .unwrap_or_else(|| {
                if room.as_ref().is_some_and(|r| r.is_public) {
                    "public".to_string()
                } else {
                    "invite".to_string()
                }
            });

        Ok((JoinRule::from_str(&raw).unwrap_or(JoinRule::Invite), allowed_rooms))
    }
}
