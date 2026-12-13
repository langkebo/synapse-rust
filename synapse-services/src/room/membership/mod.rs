//! Room membership queries and shared utilities.
//!
//! Action methods live in [`actions`].
//! Federation membership lives in [`federation`].
//! Moderation methods live in [`moderation`].

/// The `actions` module.
pub mod actions;
/// Domain error types for room membership.
pub mod error;
/// The `federation` module.
pub mod federation;
/// Inbound federation invite bookkeeping.
pub mod federation_invite;
/// Friend-DM mirroring hook for ban / kick / unban.
#[cfg(feature = "friends")]
pub mod friend_dm_sync;
/// MSC4195 cross-server `get_token` host-membership check (extracted from `service.rs`).
pub mod host_joined;
/// `m.room.member` 投影到 resolved-state record（从 `service.rs` 抽出）。
pub mod member_state;
/// The `moderation` module.
pub mod moderation;
/// MSC3083 restricted-join authorization (extracted from `service.rs`).
pub mod restricted_join;
/// The `service` module.
pub mod service;
/// MSC4195 §5.2.9 —— 成员离开时从 SFU 摘除（从 `service.rs` 抽出）。
pub mod sfu_cleanup;
pub use error::MembershipError;

use crate::room::state::auth_events::{select_auth_events, AuthStateSnapshot};
use serde_json::json;
use synapse_common::error::{ApiError, ApiResult};
use synapse_storage::membership::RoomMember;

use moderation::{ModerationAction, ModerationTransition};
use service::MembershipService;
use synapse_common::generate_event_id;

/// STO-06: translate the storage-layer "too many members" signal into an
/// explicit client error (400 + pagination hint) instead of a masked 500.
///
/// The cap is a property of the request shape, not a database failure: the
/// unpaginated readers are bounded so a single response cannot materialise an
/// arbitrarily large room, and callers must switch to the paginated endpoint.
fn member_read_api_error(context: &str, err: sqlx::Error) -> ApiError {
    if synapse_storage::membership::is_unpaginated_members_cap_error(&err) {
        return ApiError::validation(format!(
            "This room has more than {} members; use the paginated members endpoint",
            synapse_storage::membership::MAX_UNPAGINATED_MEMBERS
        ));
    }
    ApiError::internal_with_cause(context, err)
}

impl MembershipService {
    /// See [`get_room_members`].
    pub async fn get_room_members(&self, room_id: &str, user_id: &str) -> ApiResult<serde_json::Value> {
        if !self
            .room_storage
            .room_exists(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check room existence", e))?
        {
            return Err(ApiError::not_found("Room not found".to_string()));
        }

        if !self
            .member_storage
            .is_member(room_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check membership", e))?
        {
            return Err(ApiError::forbidden("You are not a member of this room".to_string()));
        }

        let members_with_profiles = self
            .member_storage
            .get_room_members_with_profiles(room_id, "join")
            .await
            .map_err(|e| member_read_api_error("Failed to get members", e))?;

        let chunk: Vec<serde_json::Value> = members_with_profiles
            .iter()
            .map(|(m, user_displayname, user_avatar_url)| {
                let mut content = serde_json::Map::new();
                content.insert("membership".to_string(), json!(m.membership));
                let effective_displayname = m.display_name.as_deref().or(user_displayname.as_deref());
                if let Some(dn) = effective_displayname {
                    content.insert("displayname".to_string(), json!(dn));
                }
                let effective_avatar_url = m.avatar_url.as_deref().or(user_avatar_url.as_deref());
                if let Some(au) = effective_avatar_url {
                    content.insert("avatar_url".to_string(), json!(au));
                }
                if let Some(reason) = &m.reason {
                    content.insert("reason".to_string(), json!(reason));
                }
                json!({
                    "type": "m.room.member",
                    "state_key": m.user_id,
                    "content": content,
                    "event_id": m.event_id,
                    "origin_server_ts": m.joined_ts.unwrap_or(m.updated_ts.unwrap_or(0)),
                    "room_id": m.room_id,
                    "sender": m.sender.as_deref().unwrap_or(&m.user_id),
                })
            })
            .collect();

        Ok(json!({ "chunk": chunk }))
    }

    /// See [`get_joined_rooms`].
    pub async fn get_joined_rooms(&self, user_id: &str) -> ApiResult<Vec<String>> {
        self.member_storage
            .get_joined_rooms(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get joined rooms", e))
    }

    /// Rooms `user_id` has a **pending** membership in — `invite` or `knock`,
    /// but not `join`.
    ///
    /// Used by account deactivation, which must reject outstanding invites and
    /// retract knocks; a self-`leave` from either state is the rejection
    /// ([`synapse_common::membership_transition`]). Disjoint from
    /// [`Self::get_joined_rooms`], so the two lists can be concatenated safely.
    pub async fn get_pending_rooms(&self, user_id: &str) -> ApiResult<Vec<String>> {
        let memberships = self
            .member_storage
            .get_all_sync_rooms(user_id, false)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get pending rooms", e))?;
        Ok(memberships.into_iter().filter(|m| m.membership != "join").map(|m| m.room_id).collect())
    }

    /// See [`get_shared_room_users`].
    pub async fn get_shared_room_users(&self, user_id: &str) -> ApiResult<Vec<String>> {
        self.member_storage
            .get_shared_room_users(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get shared room users", e))
    }

    /// See [`share_common_room`].
    pub async fn share_common_room(&self, user_id: &str, other_user_id: &str) -> ApiResult<bool> {
        self.member_storage
            .share_common_room(user_id, other_user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check shared room membership", e))
    }

    /// See [`share_common_rooms_batch`].
    pub async fn share_common_rooms_batch(&self, user_id: &str, other_user_ids: &[String]) -> ApiResult<Vec<String>> {
        self.member_storage
            .share_common_rooms_batch(user_id, other_user_ids)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check shared room membership batch", e))
    }

    /// See [`get_joined_members_with_profiles`].
    pub async fn get_joined_members_with_profiles(&self, room_id: &str) -> ApiResult<Vec<RoomMember>> {
        self.member_storage
            .get_joined_members(room_id)
            .await
            .map_err(|e| member_read_api_error("Failed to get joined members", e))
    }

    /// See [`get_membership_history`].
    pub async fn get_membership_history(&self, room_id: &str, limit: i64) -> ApiResult<Vec<RoomMember>> {
        self.member_storage
            .get_membership_history(room_id, limit)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get membership history", e))
    }

    /// See [`get_room_members_by_membership`].
    pub async fn get_room_members_by_membership(&self, room_id: &str, membership: &str) -> ApiResult<Vec<RoomMember>> {
        self.member_storage
            .get_room_members(room_id, membership)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room members", e))
    }

    /// See [`get_members_batch`]：一次查询覆盖多个房间，供列表类调用方替代
    /// 「逐房间 `get_room_members_by_membership`」的 N+1。
    pub async fn get_members_batch(
        &self,
        room_ids: &[String],
        membership: &str,
    ) -> ApiResult<std::collections::HashMap<String, Vec<RoomMember>>> {
        self.member_storage
            .get_members_batch(room_ids, membership)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room members batch", e))
    }

    /// See [`has_any_non_banned_member_from_server`].
    pub async fn has_any_non_banned_member_from_server(&self, room_id: &str, server_name: &str) -> ApiResult<bool> {
        self.member_storage
            .has_any_non_banned_member_from_server(room_id, server_name)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check server room membership", e))
    }

    /// Check whether a user shares any joined room with a member from the
    /// given server domain. Single-query replacement for the previous
    /// `get_joined_rooms` + per-room `get_room_members` N+1 pattern used in
    /// federation origin validation.
    pub async fn user_shares_room_with_server(&self, user_id: &str, server_name: &str) -> ApiResult<bool> {
        self.member_storage
            .user_shares_room_with_server(user_id, server_name)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check user shares room with server", e))
    }

    /// Batch version of `user_shares_room_with_server`: returns the subset of
    /// `user_ids` that share at least one joined room with a member from the
    /// given server domain. Used by federation `keys_claim` / `keys_query` to
    /// validate multiple users in a single query instead of M × (1 + N).
    pub async fn filter_users_sharing_room_with_server(
        &self,
        user_ids: &[String],
        server_name: &str,
    ) -> ApiResult<std::collections::HashSet<String>> {
        self.member_storage
            .filter_users_sharing_room_with_server(user_ids, server_name)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to batch check users sharing room with server", e))
    }

    /// See [`get_room_membership`].
    pub async fn get_room_membership(&self, room_id: &str, user_id: &str) -> ApiResult<Option<String>> {
        self.member_storage
            .get_membership_state(room_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check room membership", e))
    }

    /// See [`get_room_member_record`].
    pub async fn get_room_member_record(&self, room_id: &str, user_id: &str) -> ApiResult<Option<RoomMember>> {
        self.member_storage
            .get_room_member(room_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to load room member", e))
    }

    /// See [`remove_member_record`].
    pub async fn remove_member_record(&self, room_id: &str, user_id: &str) -> ApiResult<()> {
        self.member_storage
            .remove_member(room_id, user_id, None)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to remove room member", e))
    }

    /// See [`get_room_members_paginated_admin`].
    pub async fn get_room_members_paginated_admin(
        &self,
        room_id: &str,
        membership: &str,
        limit: i64,
        from: Option<&str>,
    ) -> Result<Vec<RoomMember>, MembershipError> {
        self.member_storage
            .get_room_members_paginated(room_id, membership, limit, from)
            .await
            .map_err(MembershipError::Database)
    }

    /// See [`get_room_member_count_admin`].
    pub async fn get_room_member_count_admin(&self, room_id: &str) -> Result<i64, MembershipError> {
        self.member_storage.get_room_member_count(room_id).await.map_err(MembershipError::Database)
    }

    /// See [`admin_ban_user_membership`].
    ///
    /// Bypasses `ban_user`'s gate but keeps every side effect, event included.
    pub async fn admin_ban_user_membership(
        &self,
        room_id: &str,
        user_id: &str,
        banned_by: &str,
        reason: Option<&str>,
    ) -> ApiResult<()> {
        let event_id = generate_event_id(&self.server_name);
        let content = json!({ "membership": "ban", "reason": reason.unwrap_or("") });
        self.apply_moderation_transition(
            room_id,
            ModerationAction {
                target: user_id,
                actor: banned_by,
                transition: ModerationTransition::Ban,
                reason,
                content,
                event_id,
            },
        )
        .await
    }

    /// See [`admin_unban_user_membership`].
    pub async fn admin_unban_user_membership(&self, room_id: &str, user_id: &str, unbanned_by: &str) -> ApiResult<()> {
        let event_id = generate_event_id(&self.server_name);
        let content = json!({ "membership": "leave", "reason": "" });
        self.apply_moderation_transition(
            room_id,
            ModerationAction {
                target: user_id,
                actor: unbanned_by,
                transition: ModerationTransition::Unban,
                reason: None,
                content,
                event_id,
            },
        )
        .await
    }

    /// See [`admin_kick_user_membership`].
    ///
    /// Used to delegate to `leave_room`, which emitted the event with the
    /// **target** as sender (a voluntary leave) and dropped the reason.
    pub async fn admin_kick_user_membership(
        &self,
        room_id: &str,
        user_id: &str,
        kicked_by: &str,
        reason: Option<&str>,
    ) -> ApiResult<()> {
        let event_id = generate_event_id(&self.server_name);
        let content = json!({ "membership": "leave", "reason": reason.unwrap_or("") });
        self.apply_moderation_transition(
            room_id,
            ModerationAction {
                target: user_id,
                actor: kicked_by,
                transition: ModerationTransition::Kick,
                reason,
                content,
                event_id,
            },
        )
        .await
    }

    /// See [`set_ban_reason`].
    ///
    /// `None` clears a previously recorded reason.
    pub async fn set_ban_reason(&self, room_id: &str, user_id: &str, reason: Option<&str>) -> ApiResult<()> {
        self.member_storage
            .set_ban_reason(room_id, user_id, reason)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to set ban reason", e))
    }

    /// See [`force_leave_membership`].
    pub async fn force_leave_membership(&self, room_id: &str, user_id: &str, now: i64) -> ApiResult<()> {
        self.member_storage
            .force_leave_membership(room_id, user_id, now)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to force leave membership", e))
    }

    /// See [`decrement_member_count`].
    pub async fn decrement_member_count(&self, room_id: &str) -> ApiResult<()> {
        self.room_storage
            .decrement_member_count(room_id, None)
            .await
            .map(|_| ())
            .map_err(|e| ApiError::internal_with_cause("Failed to update member count", e))
    }

    /// See [`get_invited_members_count`].
    pub async fn get_invited_members_count(&self, room_id: &str) -> ApiResult<i64> {
        let summary = self.room_summary_service.get_summary(room_id).await?;
        Ok(summary.map_or(0, |summary| summary.invited_member_count))
    }

    /// See [`add_member`].
    pub async fn add_member(
        &self,
        room_id: &str,
        user_id: &str,
        membership: &str,
        display_name: Option<&str>,
        join_reason: Option<&str>,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> ApiResult<RoomMember> {
        // P0-2 / DB-06: when the caller does not supply a transaction, we
        // open one ourselves so that the room_memberships write (member_storage)
        // and the room_summary_members write (room_summary_service) commit or
        // roll back together. Pre-fix, these were two independent auto-commits,
        // and a failure in the summary write left a room_memberships row with
        // no corresponding summary entry — a silent data drift.
        let caller_supplied_tx = tx.is_some();
        let mut own_tx = if caller_supplied_tx {
            None
        } else {
            // db_pool is always Some in production wiring (see wiring/rooms.rs).
            // If it is None, fall back to the previous best-effort behavior
            // rather than crashing, so legacy test setups keep working.
            match self.db_pool.as_ref() {
                Some(pool) => Some(
                    pool.begin()
                        .await
                        .map_err(|e| ApiError::internal_with_cause("Failed to begin add_member transaction", e))?,
                ),
                None => None,
            }
        };
        let effective_tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>> =
            if caller_supplied_tx { tx } else { own_tx.as_mut() };

        let member = self
            .member_storage
            .add_member(room_id, user_id, membership, display_name, join_reason, None, effective_tx)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to add member", e))?;

        if let Some(ref mut t) = own_tx {
            // We own this transaction. Write the summary in the same tx so a
            // failure rolls back the room_memberships insert too. This is the
            // DB-06 / P0-2 fix.
            let request = synapse_storage::room_summary::CreateSummaryMemberRequest {
                room_id: room_id.to_string(),
                user_id: user_id.to_string(),
                display_name: display_name.map(|value| value.to_string()),
                avatar_url: None,
                membership: membership.to_string(),
                is_hero: None,
                last_active_ts: member.joined_ts.or(member.updated_ts),
            };

            if let Err(error) = self.room_summary_service.add_member_in_tx(request, t).await {
                ::tracing::error!(
                    error = %error,
                    room_id = %room_id,
                    user_id = %user_id,
                    membership = %membership,
                    "Failed to add summary member in shared transaction; rolling back"
                );
                return Err(ApiError::internal_with_context("Failed to add member (summary)", &error));
            }
        } else if !caller_supplied_tx {
            // db_pool was None: legacy fallback to the previous best-effort
            // behavior. This path only happens in test setups that bypass
            // wiring. The summary write failure is logged but does not fail
            // the call.
            let request = synapse_storage::room_summary::CreateSummaryMemberRequest {
                room_id: room_id.to_string(),
                user_id: user_id.to_string(),
                display_name: display_name.map(|value| value.to_string()),
                avatar_url: None,
                membership: membership.to_string(),
                is_hero: None,
                last_active_ts: member.joined_ts.or(member.updated_ts),
            };
            if let Err(error) = self.room_summary_service.add_member(request).await {
                ::tracing::warn!(
                    error = %error,
                    room_id = %room_id,
                    user_id = %user_id,
                    membership = %membership,
                    "Failed to update room summary member (no shared tx — best effort)"
                );
            }
        }
        // When the caller supplied a tx, the caller is responsible for
        // also updating the summary (see callers in actions.rs / create.rs
        // that already do this outside this method).

        // The transaction we opened must be committed *before* anything else
        // touches `room_summaries`. Dropping it at the end of the function would
        // silently roll the membership row and its summary row back, and leaving
        // it open while `recalculate_heroes` updates that same `room_summaries`
        // row over a separate pooled connection makes the two wait on each other
        // forever — observed as a `/send_join` hang (the open transaction holds
        // the row lock, the heroes update blocks on it, and this task awaits the
        // update).
        if let Some(own_tx) = own_tx.take() {
            own_tx
                .commit()
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to commit member transaction", e))?;
        }

        // Heroes recalc: always best-effort. This is a derived statistic
        // that does not need atomicity with the membership writes — it can
        // be recomputed from the summary_members table at any time.
        if !caller_supplied_tx {
            if let Err(error) = self.room_summary_service.recalculate_heroes(room_id).await {
                ::tracing::warn!(error = %error, room_id = %room_id, "Failed to recalculate room summary heroes");
            }
        }

        Ok(member)
    }

    /// Persist the authoritative `m.room.member` event for a membership
    /// transition, supplying the DAG graph fields when the caller owns the write
    /// transaction.
    ///
    /// Membership writes are BUS-03 transactions: the member projection, the
    /// summary row and this event commit together. The `GraphMetadataWriter`
    /// refuses a v3+ write inside a caller transaction because it cannot derive
    /// the reference-hash id without the graph fields, so the caller must supply
    /// them through `EventWriter::create_event_with_pdu`. They are resolved from
    /// committed room state: the `EventReader` reads the pool, not the caller's
    /// transaction, so the graph position reflects exactly the state that
    /// authorises the new event. With no transaction (pool-less test setups) the
    /// pre-existing auto-commit path is kept, where the decorator resolves the
    /// fields itself.
    pub(crate) async fn create_membership_event(
        &self,
        params: synapse_storage::CreateEventParams,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> ApiResult<synapse_storage::RoomEvent> {
        let Some(tx) = tx else {
            return self
                .event_writer
                .create_event(params, None)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to record membership event", e));
        };

        let graph = self.resolve_membership_graph_fields(&params).await?;
        self.event_writer
            .create_event_with_pdu(params, graph, Some(tx))
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to record membership event with graph metadata", e))
    }

    /// Resolve `depth` / `prev_events` / `auth_events` for a membership event
    /// from committed room state.
    async fn resolve_membership_graph_fields(
        &self,
        params: &synapse_storage::CreateEventParams,
    ) -> ApiResult<synapse_storage::event::PduGraphFields> {
        let room_version = self
            .room_storage
            .get_room_version_only(&params.room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read room version", e))?
            .ok_or_else(|| ApiError::not_found("Room not found".to_string()))?;

        let prev_events = self
            .event_reader
            .get_forward_extremities_in_room(&params.room_id, crate::graph_metadata::FORWARD_EXTREMITY_LIMIT)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get forward extremities", e))?;

        let depth = self
            .event_reader
            .calculate_event_depth(&params.room_id, &prev_events)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to calculate event depth", e))?;

        let state_events = self
            .event_reader
            .get_state_events(&params.room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room state", e))?;
        let auth_state = AuthStateSnapshot::from_state_events(&state_events);
        let auth_events = select_auth_events(
            &room_version,
            &auth_state,
            &params.event_type,
            params.state_key.as_deref(),
            &params.user_id,
            &params.content,
        );

        Ok(synapse_storage::event::PduGraphFields {
            depth: Some(depth),
            prev_events: Some(prev_events),
            auth_events: Some(auth_events),
        })
    }
}

// =============================================================================
// B.3 batch 3/6 — coverage tests for MembershipService query/admin methods.
//
// Target: synapse-services/src/room/membership/mod.rs (was 0% covered).
// Focus areas:
//   - `get_room_members` JSON building (effective displayname/avatar_url,
//     reason, origin_server_ts fallback chain, sender fallback)
//   - `add_member` room-summary update path (no-tx branch)
//   - `get_invited_members_count` room_summary_service delegation
//   - `admin_ban_user_membership` storage delegation
//
// All tests use in-memory mocks (no DB required) so they run in `cargo test
// --lib` and CI without PostgreSQL/Redis.
// =============================================================================

#[cfg(test)]
mod coverage_tests;
